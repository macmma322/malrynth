//! Bounded MADT-derived I/O APIC routing for M1D.
//!
//! Strictly confined to `core/kernel/src/arch/x86_64/` per [`docs/security/UNSAFE-RUST-POLICY.md`];
//! all pure version, GSI-range, destination-APIC, and source-override validation logic lives in
//! host-tested [`malrynth_kernel::interrupts`].

use crate::arch::x86_64::{apic, disable_interrupts, outb};
use crate::println;
use malrynth_kernel::acpi::{MAX_MADT_IO_APICS, MadtTopology};
use malrynth_kernel::interrupts::{
    GsiRange, IOAPIC_REDIR_BASE, IOAPIC_REDIR_MASK, IOAPIC_ROUTED_VECTOR, IoApicIdMismatch,
    IoApicValidationError, decode_ioapic_version, encode_ioapic_masked_unused,
    encode_ioapic_redirection_entry, ioapic_route_matches, resolve_isa_irq_route,
    validate_gsi_ranges, validate_ioapic_destination, validate_ioapic_identity,
};
use malrynth_kernel::time::BootIrqPollBudget;

const IOAPIC_REG_ID: u32 = 0x00;
const IOAPIC_REG_VERSION: u32 = 0x01;
const PIT_MODE_CMD: u16 = 0x43;
const PIT_CH0_DATA: u16 = 0x40;
const PIT_RELOAD_100HZ: u16 = 11_932;
const ROUTED_IRQ_SOURCE: u8 = 0;
const MAX_ROUTED_IRQ_TICKS: u64 = 3;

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
        ioapic_write(
            base,
            IOAPIC_REDIR_BASE + entry * 2,
            low_unmasked | IOAPIC_REDIR_MASK,
        );
        outb(PIT_MODE_CMD, 0x30);
    }
}

/// Validated controllers whose redirection entries are all masked, indexed like
/// [`MadtTopology::io_apics`].
pub struct MaskedIoApics {
    ranges: [GsiRange; MAX_MADT_IO_APICS],
    id_mismatches: [Option<IoApicIdMismatch>; MAX_MADT_IO_APICS],
}

/// Validates every discovered I/O APIC, then masks all of its redirection entries.
///
/// Runs before the first `sti` so no entry left by firmware can fire, and again before routing.
/// A topology without I/O APICs has nothing to mask; [`initialize_and_verify`] refuses it.
///
/// # Safety
///
/// Each `mmio_virt` entry corresponding to `topology.io_apics()` must point to a distinct uncached
/// 4 KiB mapping in the active page tables. The caller must own the I/O APICs on a single CPU with
/// `RFLAGS.IF == 0`, and no route may be in use, because every entry is overwritten.
pub unsafe fn mask_all_entries(
    topology: &MadtTopology,
    mmio_virt: [Option<u64>; MAX_MADT_IO_APICS],
) -> Result<MaskedIoApics, IoApicError> {
    let io_apics = topology.io_apics();
    let mut ranges = [GsiRange { start: 0, end: 0 }; MAX_MADT_IO_APICS];
    let mut id_mismatches = [None; MAX_MADT_IO_APICS];
    let mut capacities = [0u32; MAX_MADT_IO_APICS];
    for (index, io_apic) in io_apics.iter().enumerate() {
        let base = mmio_virt[index].ok_or(IoApicError::MissingMmioMapping)?;
        // SAFETY: `base` is mapped `MmioUncached` (`4 KiB`) in the Explicit MMIO Window.
        let raw_version = unsafe { ioapic_read(base, IOAPIC_REG_VERSION) };
        let (_ver, max_entry) = decode_ioapic_version(raw_version)?;
        // SAFETY: this is a validated I/O APIC mapping and ID is an indirect register.
        let raw_id = unsafe { ioapic_read(base, IOAPIC_REG_ID) };
        id_mismatches[index] = validate_ioapic_identity(raw_id, io_apic.io_apic_id)?;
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
    validate_gsi_ranges(&ranges[..io_apics.len()])?;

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

    Ok(MaskedIoApics {
        ranges,
        id_mismatches,
    })
}

/// Masks every discovered I/O APIC entry, then routes ISA IRQ0 through its MADT GSI.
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

    // SAFETY: the caller guarantees the mappings and `IF == 0`, and no route is live yet.
    let masked = unsafe { mask_all_entries(topology, mmio_virt)? };
    for (index, mismatch) in masked.id_mismatches.iter().enumerate() {
        if let Some(mismatch) = mismatch {
            println!(
                "M1D warn: I/O APIC {index} ID register {:#04x} differs from MADT ID {:#04x}",
                mismatch.register_id, mismatch.madt_id
            );
        }
    }
    let active_ranges = &masked.ranges[..io_apics.len()];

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

    let low_reg = IOAPIC_REDIR_BASE + entry * 2;
    let low_masked = low_unmasked | IOAPIC_REDIR_MASK;
    // SAFETY: index fits the validated controller; leave the route masked through setup.
    unsafe {
        ioapic_write(base, low_reg, low_masked);
        ioapic_write(base, low_reg + 1, high);
        let observed = (ioapic_read(base, low_reg), ioapic_read(base, low_reg + 1));
        if !ioapic_route_matches((low_masked, high), observed) {
            quiesce_routed_pit_and_entry(base, entry, low_unmasked);
            return Err(IoApicError::ReadbackMismatch);
        }
        // An IRQ already accepted by the LAPIC is not undone by the I/O APIC mask.
        if apic::vector_outstanding(IOAPIC_ROUTED_VECTOR) {
            quiesce_routed_pit_and_entry(base, entry, low_unmasked);
            return Err(IoApicError::RoutedInterruptInServiceOrError);
        }
    }

    apic::reset_ioapic_irq_count();
    let error_baseline = apic::error_irq_count();
    let Some(start_obs) = apic::monotonic_now() else {
        return Err(IoApicError::RoutedInterruptTimeout);
    };
    let mut budget = BootIrqPollBudget::new(start_obs);

    // Configure the ~100 Hz PIT with IF == 0 and the route masked, then unmask and verify.
    // SAFETY: these are defined 8254 ports and the route index is in the validated table.
    unsafe {
        outb(PIT_MODE_CMD, 0x34);
        outb(PIT_CH0_DATA, (PIT_RELOAD_100HZ & 0xFF) as u8);
        outb(PIT_CH0_DATA, (PIT_RELOAD_100HZ >> 8) as u8);
        ioapic_write(base, low_reg, low_unmasked);
        let observed = (ioapic_read(base, low_reg), ioapic_read(base, low_reg + 1));
        if !ioapic_route_matches((low_unmasked, high), observed) {
            quiesce_routed_pit_and_entry(base, entry, low_unmasked);
            return Err(IoApicError::ReadbackMismatch);
        }
    }

    while apic::ioapic_irq_count() < MAX_ROUTED_IRQ_TICKS {
        if apic::monotonic_now().is_none_or(|now| budget.expired(now)) {
            break;
        }
        // SAFETY: both APICs and guarded interrupt dispatch have been initialized, IF is clear.
        unsafe { apic::poll_boot_irqs() };
    }

    // Snapshot evidence before draining any IRQ accepted before the source was masked.
    let delivered_irqs = apic::ioapic_irq_count();
    // SAFETY: mask the validated route before stopping PIT; dispatch any accepted IRQ normally.
    let (masked, drained) = unsafe {
        quiesce_routed_pit_and_entry(base, entry, low_unmasked);
        let masked = ioapic_read(base, low_reg) & IOAPIC_REDIR_MASK != 0;
        let drained = masked
            && apic::drain_boot_vector(IOAPIC_ROUTED_VECTOR, || {
                // Delivery Status (bit 12) is meaningful for edge; Remote IRR (bit 14) is not.
                (ioapic_read(base, low_reg) & (1 << 12)) != 0
            });
        (masked, drained)
    };
    if !masked {
        return Err(IoApicError::ReadbackMismatch);
    }
    if !drained || apic::error_irq_count() != error_baseline {
        return Err(IoApicError::RoutedInterruptInServiceOrError);
    }
    if delivered_irqs < MAX_ROUTED_IRQ_TICKS {
        return Err(IoApicError::RoutedInterruptTimeout);
    }

    println!(
        "  ioapic routing: controllers={} routed_gsi={} vector={:#04x} dest_apic={} delivered_irqs={}",
        io_apics.len(),
        gsi,
        IOAPIC_ROUTED_VECTOR,
        dest_apic_u8,
        delivered_irqs
    );
    Ok(())
}
