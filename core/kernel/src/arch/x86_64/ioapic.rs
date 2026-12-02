//! Bounded MADT-derived I/O APIC routing for M1D.
//!
//! Strictly confined to `core/kernel/src/arch/x86_64/` per [`docs/security/UNSAFE-RUST-POLICY.md`];
//! all pure version, GSI-range, destination-APIC, and source-override validation logic lives in
//! host-tested [`malrynth_kernel::interrupts`].

use crate::arch::x86_64::{disable_interrupts, outb, rdtsc_serialized};
use crate::println;
use core::arch::asm;
use malrynth_kernel::acpi::{MAX_MADT_IO_APICS, MadtTopology};
use malrynth_kernel::interrupts::{
    GsiRange, IOAPIC_REDIR_BASE, IOAPIC_REDIR_MASK, IOAPIC_ROUTED_VECTOR, IoApicValidationError,
    decode_ioapic_version, encode_ioapic_masked_unused, encode_ioapic_redirection_entry,
    resolve_isa_irq_route, validate_gsi_ranges, validate_ioapic_destination,
};

const IOAPIC_REG_VERSION: u32 = 0x01;
const PIT_MODE_CMD: u16 = 0x43;
const PIT_CH0_DATA: u16 = 0x40;
const PIT_RELOAD_100HZ: u16 = 11_932;
const ROUTED_IRQ_SOURCE: u8 = 0;
const MAX_ROUTED_IRQ_TICKS: u64 = 3;
/// Calibrated monotonic timeout ceiling (`500 ms` against expected `~30 ms` for 3 ticks at 100 Hz).
const MAX_WAIT_NANOS: u64 = 500_000_000;
/// Raw TSC-cycle fallback ceiling if calibrated nanoseconds are unavailable (`~0.3–0.8 s`).
const MAX_WAIT_TSC_CYCLES: u64 = 1_500_000_000;

/// Errors raised while validating or programming MADT-derived I/O APIC routing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IoApicError {
    /// MADT contains no I/O APIC controller entries.
    NoIoApicControllers,
    /// A topology entry has no pre-CR3 uncached MMIO mapping.
    MissingMmioMapping,
    /// Pure version, GSI-range, destination-ID, or source-override validation failed.
    Validation(IoApicValidationError),
    /// A register readback did not preserve the expected unmasked route contract.
    ReadbackMismatch,
    /// The bounded routed interrupt did not arrive before timeout.
    RoutedInterruptTimeout,
    /// A routed interrupt remained in the Local APIC ISR or triggered an APIC error.
    RoutedInterruptInServiceOrError,
}

impl From<IoApicValidationError> for IoApicError {
    fn from(err: IoApicValidationError) -> Self {
        Self::Validation(err)
    }
}

impl core::fmt::Display for IoApicError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{self:?}")
    }
}

#[inline]
unsafe fn ioapic_read(base: u64, register: u32) -> u32 {
    debug_assert!(register <= 0xFF);
    // SAFETY: `base` is a pre-CR3 validated uncached 4 KiB MMIO mapping (`IOREGSEL` at `+0x00`,
    // `IOWIN` at `+0x10`) and `register <= 0xFF` fits in the 8-bit selector field without touching
    // reserved bits `[31:8]`.
    unsafe {
        (base as *mut u32).write_volatile(register);
        ((base + 0x10) as *const u32).read_volatile()
    }
}

#[inline]
unsafe fn ioapic_write(base: u64, register: u32, value: u32) {
    debug_assert!(register <= 0xFF);
    // SAFETY: `base` is a pre-CR3 validated uncached 4 KiB MMIO mapping (`IOREGSEL` at `+0x00`,
    // `IOWIN` at `+0x10`) and `register <= 0xFF` fits in the 8-bit selector field; dummy readback
    // of `IOREGSEL` flushes posted chipset writes cleanly.
    unsafe {
        (base as *mut u32).write_volatile(register);
        ((base + 0x10) as *mut u32).write_volatile(value);
        let _ = (base as *const u32).read_volatile();
    }
}

#[inline]
unsafe fn quiesce_routed_pit_and_entry(base: u64, entry: u32, low_unmasked: u32) {
    // SAFETY: caller owns single-core interrupt setup; disables `IF`, stops 8254 PIT Channel 0
    // via mode-0 command latch (`0x30`), and re-masks the I/O APIC redirection entry.
    unsafe {
        disable_interrupts();
        outb(PIT_MODE_CMD, 0x30);
        ioapic_write(
            base,
            IOAPIC_REDIR_BASE + entry * 2,
            low_unmasked | IOAPIC_REDIR_MASK,
        );
    }
}

/// Initializes every discovered I/O APIC masked, then routes ISA IRQ0 through its MADT GSI.
///
/// # Safety
///
/// Each `mmio_virt` entry corresponding to `topology.io_apics()` must point to a distinct uncached
/// 4 KiB mapping created before `CR3`. The caller must have installed the 256-entry IDT and
/// initialized the Local APIC with `RFLAGS.IF == 0` before invoking this function.
pub unsafe fn initialize_and_verify(
    topology: &MadtTopology,
    mmio_virt: [Option<u64>; MAX_MADT_IO_APICS],
    destination_apic_id: u32,
) -> Result<(), IoApicError> {
    let io_apics = topology.io_apics();
    if io_apics.is_empty() {
        return Err(IoApicError::NoIoApicControllers);
    }

    // Verify `destination_apic_id` belongs to an enabled MADT processor and fits in physical
    // unicast xAPIC mode (`0..=254`, never truncating 32-bit x2APIC IDs or broadcasting `0xFF`).
    let dest_apic_u8 = validate_ioapic_destination(topology, destination_apic_id)?;

    let mut ranges = [GsiRange { start: 0, end: 0 }; MAX_MADT_IO_APICS];
    let mut capacities = [0u32; MAX_MADT_IO_APICS];
    for (index, io_apic) in io_apics.iter().enumerate() {
        let base = mmio_virt[index].ok_or(IoApicError::MissingMmioMapping)?;
        // SAFETY: `base` is mapped `MmioUncached` (`4 KiB`) in the Explicit MMIO Window.
        let raw_version = unsafe { ioapic_read(base, IOAPIC_REG_VERSION) };
        let (_ver, max_entry) = decode_ioapic_version(raw_version)?;
        let end = io_apic
            .gsi_base
            .checked_add(max_entry)
            .ok_or(IoApicValidationError::OverlappingGsiRanges)?;
        ranges[index] = GsiRange {
            start: io_apic.gsi_base,
            end,
        };
        capacities[index] = max_entry + 1;
    }
    let active_ranges = &ranges[..io_apics.len()];
    validate_gsi_ranges(active_ranges)?;

    // Mask every redirection entry across all controllers BEFORE programming destinations, using
    // a legal `>= 32` vector (`MASK | 0xFF`) rather than illegal vector `0x00`.
    let (masked_low, masked_high) = encode_ioapic_masked_unused();
    for (index, _) in io_apics.iter().enumerate() {
        let base = mmio_virt[index].unwrap();
        let count = capacities[index];
        for entry in 0..count {
            // SAFETY: `decode_ioapic_version` bounded `max_entry <= 119`, so
            // `IOAPIC_REDIR_BASE + entry * 2 + 1 <= 0xFE <= 0xFF`.
            unsafe {
                ioapic_write(base, IOAPIC_REDIR_BASE + entry * 2, masked_low);
                ioapic_write(base, IOAPIC_REDIR_BASE + entry * 2 + 1, masked_high);
            }
        }
    }

    // Resolve ISA IRQ0 (`PIT Ch0`, edge-triggered) through all MADT Interrupt Source Overrides.
    let (controller_index, gsi, polarity, trigger) =
        resolve_isa_irq_route(topology, active_ranges, ROUTED_IRQ_SOURCE, true)?;
    let range = active_ranges[controller_index];
    let entry = gsi - range.start;
    let (low_unmasked, high) = encode_ioapic_redirection_entry(
        IOAPIC_ROUTED_VECTOR,
        polarity,
        trigger,
        dest_apic_u8,
        false,
    )?;
    let base = mmio_virt[controller_index].unwrap();

    // Write order: ensure low dword is masked, program high destination dword, then write unmasked
    // low dword so a half-written redirection entry can never fire to a stale destination.
    // SAFETY: `entry` lies within `0..capacities[controller_index]` and `IF == 0`.
    unsafe {
        ioapic_write(
            base,
            IOAPIC_REDIR_BASE + entry * 2,
            low_unmasked | IOAPIC_REDIR_MASK,
        );
        ioapic_write(base, IOAPIC_REDIR_BASE + entry * 2 + 1, high);
        ioapic_write(base, IOAPIC_REDIR_BASE + entry * 2, low_unmasked);
        let readback_low = ioapic_read(base, IOAPIC_REDIR_BASE + entry * 2);
        let readback_high = ioapic_read(base, IOAPIC_REDIR_BASE + entry * 2 + 1);
        if (readback_low & IOAPIC_REDIR_MASK) != 0
            || (readback_low & 0xFF) != u32::from(IOAPIC_ROUTED_VECTOR)
            || (readback_high >> 24) != u32::from(dest_apic_u8)
        {
            ioapic_write(base, IOAPIC_REDIR_BASE + entry * 2, masked_low);
            return Err(IoApicError::ReadbackMismatch);
        }
    }

    crate::arch::x86_64::apic::reset_ioapic_irq_count();
    let error_baseline = crate::arch::x86_64::apic::error_irq_count();
    let start_obs = crate::arch::x86_64::apic::monotonic_now();
    // SAFETY: `RDTSC` was verified during Local APIC initialization.
    let start_tsc = unsafe { rdtsc_serialized() };

    // Program PIT channel 0 at ~100 Hz (Mode 2 rate generator) while `IF == 0`, then wait via
    // atomic `sti; hlt; cli` wakeups so `IF` is never left open during timeout checks.
    // SAFETY: ports `0x43`/`0x40` are the architectural 8254 Channel 0 registers.
    unsafe {
        outb(PIT_MODE_CMD, 0x34);
        outb(PIT_CH0_DATA, (PIT_RELOAD_100HZ & 0xFF) as u8);
        outb(PIT_CH0_DATA, (PIT_RELOAD_100HZ >> 8) as u8);
    }

    while crate::arch::x86_64::apic::ioapic_irq_count() < MAX_ROUTED_IRQ_TICKS {
        let timed_out = if let (Some(s), Some(cur)) =
            (start_obs, crate::arch::x86_64::apic::monotonic_now())
            && let (Some(ns0), Some(ns1)) = (s.elapsed_nanos, cur.elapsed_nanos)
        {
            ns1.saturating_sub(ns0) > MAX_WAIT_NANOS
        } else {
            // SAFETY: `RDTSC` was verified during Local APIC initialization.
            let now_tsc = unsafe { rdtsc_serialized() };
            now_tsc.saturating_sub(start_tsc) > MAX_WAIT_TSC_CYCLES
        };
        if timed_out {
            // SAFETY: mask entry and stop PIT Ch0 before returning timeout error.
            unsafe { quiesce_routed_pit_and_entry(base, entry, low_unmasked) };
            return Err(IoApicError::RoutedInterruptTimeout);
        }
        // SAFETY: IDT vector `0x31` and Local APIC are active; `sti; hlt; cli` wakes on the next
        // interrupt and immediately re-masks `IF` before inspecting counters.
        unsafe {
            asm!(
                "sti",
                "hlt",
                "cli",
                options(nomem, nostack, preserves_flags)
            );
        }
    }

    // SAFETY: stop PIT Ch0, mask the routed redirection entry, and verify clean `ISR` + `LVT_ERROR`.
    unsafe {
        quiesce_routed_pit_and_entry(base, entry, low_unmasked);
        if crate::arch::x86_64::apic::vector_in_service(IOAPIC_ROUTED_VECTOR)
            || crate::arch::x86_64::apic::error_irq_count() != error_baseline
        {
            return Err(IoApicError::RoutedInterruptInServiceOrError);
        }
    }
    println!(
        "  ioapic routing: controllers={} routed_gsi={} vector={:#04x} dest_apic={} delivered_irqs={}",
        io_apics.len(),
        gsi,
        IOAPIC_ROUTED_VECTOR,
        dest_apic_u8,
        crate::arch::x86_64::apic::ioapic_irq_count()
    );
    Ok(())
}
