//! Bounded MADT-derived I/O APIC routing for M1D.

use crate::arch::x86_64::{outb, rdtsc_serialized};
use crate::println;
use core::arch::asm;
use malrynth_kernel::acpi::{MAX_MADT_IO_APICS, MadtTopology, Polarity, TriggerMode};
use malrynth_kernel::interrupts::IOAPIC_ROUTED_VECTOR;

const IOAPIC_REG_VERSION: u32 = 0x01;
const IOAPIC_REDIR_BASE: u32 = 0x10;
const IOAPIC_REDIR_MASK: u32 = 1 << 16;
const IOAPIC_REDIR_POLARITY_LOW: u32 = 1 << 13;
const IOAPIC_REDIR_TRIGGER_LEVEL: u32 = 1 << 15;
const PIT_MODE_CMD: u16 = 0x43;
const PIT_CH0_DATA: u16 = 0x40;
const PIT_RELOAD_100HZ: u16 = 11_932;
const ROUTED_IRQ_SOURCE: u8 = 0;
const MAX_ROUTED_IRQ_TICKS: u64 = 3;
const MAX_WAIT_TSC_CYCLES: u64 = 1_500_000_000;

/// A bounded inclusive GSI range served by one I/O APIC.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GsiRange {
    /// First GSI.
    pub start: u32,
    /// Last GSI, inclusive.
    pub end: u32,
}

/// Errors raised while validating or programming I/O APIC routing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IoApicError {
    /// A topology entry has no pre-CR3 MMIO mapping.
    MissingMmioMapping,
    /// The I/O APIC version reports no usable redirection entries.
    InvalidRedirectionCapacity,
    /// Two discovered I/O APIC GSI ranges overlap.
    OverlappingGsiRanges,
    /// A source override targets no discovered I/O APIC range.
    OverrideOutsideGsiRanges,
    /// An unsupported non-ISA source override was encountered.
    UnsupportedSourceOverride,
    /// A register readback did not preserve the masked route contract.
    ReadbackMismatch,
    /// The bounded routed interrupt did not arrive before timeout.
    RoutedInterruptTimeout,
    /// A routed interrupt remained in the Local APIC ISR after acknowledgement.
    RoutedInterruptInService,
}

impl core::fmt::Display for IoApicError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{self:?}")
    }
}

/// Validates that inclusive GSI ranges are non-empty, non-overlapping, and overflow-safe.
pub fn validate_gsi_ranges(ranges: &[GsiRange]) -> Result<(), IoApicError> {
    for (index, range) in ranges.iter().enumerate() {
        if range.end < range.start {
            return Err(IoApicError::OverlappingGsiRanges);
        }
        for other in &ranges[..index] {
            if range.start <= other.end && other.start <= range.end {
                return Err(IoApicError::OverlappingGsiRanges);
            }
        }
    }
    Ok(())
}

#[inline]
unsafe fn ioapic_read(base: u64, register: u32) -> u32 {
    // SAFETY: base is a pre-CR3 validated uncached 4 KiB MMIO mapping and register is aligned.
    unsafe {
        (base as *mut u32).write_volatile(register);
        ((base + 0x10) as *const u32).read_volatile()
    }
}

#[inline]
unsafe fn ioapic_write(base: u64, register: u32, value: u32) {
    // SAFETY: base is a pre-CR3 validated uncached 4 KiB MMIO mapping and register is aligned.
    unsafe {
        (base as *mut u32).write_volatile(register);
        ((base + 0x10) as *mut u32).write_volatile(value);
    }
}

fn source_flags(polarity: Polarity, trigger: TriggerMode) -> (u32, u32) {
    let polarity_bits = matches!(polarity, Polarity::ActiveLow)
        .then_some(IOAPIC_REDIR_POLARITY_LOW)
        .unwrap_or(0);
    let trigger_bits = matches!(trigger, TriggerMode::Level)
        .then_some(IOAPIC_REDIR_TRIGGER_LEVEL)
        .unwrap_or(0);
    (polarity_bits, trigger_bits)
}

fn route_for_source(
    topology: &MadtTopology,
    ranges: &[GsiRange],
    source_irq: u8,
) -> Result<(usize, u32, Polarity, TriggerMode), IoApicError> {
    for override_entry in topology.source_overrides() {
        if override_entry.bus != 0 {
            return Err(IoApicError::UnsupportedSourceOverride);
        }
        if override_entry.source_irq == source_irq {
            for (index, range) in ranges.iter().enumerate() {
                if override_entry.gsi >= range.start && override_entry.gsi <= range.end {
                    return Ok((
                        index,
                        override_entry.gsi,
                        override_entry.polarity,
                        override_entry.trigger_mode,
                    ));
                }
            }
            return Err(IoApicError::OverrideOutsideGsiRanges);
        }
    }
    let gsi = u32::from(source_irq);
    for (index, range) in ranges.iter().enumerate() {
        if gsi >= range.start && gsi <= range.end {
            return Ok((index, gsi, Polarity::BusDefault, TriggerMode::BusDefault));
        }
    }
    Err(IoApicError::OverrideOutsideGsiRanges)
}

/// Initializes every discovered I/O APIC masked, then routes ISA IRQ0 through its MADT GSI.
///
/// # Safety
///
/// Each `mmio_virt` entry must point to a distinct uncached 4 KiB mapping created before CR3.
/// The caller must have installed the IDT and Local APIC before invoking this function.
pub unsafe fn initialize_and_verify(
    topology: &MadtTopology,
    mmio_virt: [Option<u64>; MAX_MADT_IO_APICS],
    destination_apic_id: u32,
) -> Result<(), IoApicError> {
    let mut ranges = [GsiRange { start: 0, end: 0 }; MAX_MADT_IO_APICS];
    let mut capacities = [0u32; MAX_MADT_IO_APICS];
    for (index, io_apic) in topology.io_apics().iter().enumerate() {
        let base = mmio_virt[index].ok_or(IoApicError::MissingMmioMapping)?;
        // SAFETY: caller provides validated MMIO mappings.
        let version = unsafe { ioapic_read(base, IOAPIC_REG_VERSION) };
        let max_entry = (version >> 16) & 0xFF;
        if max_entry == 0 {
            return Err(IoApicError::InvalidRedirectionCapacity);
        }
        let end = io_apic
            .gsi_base
            .checked_add(max_entry)
            .ok_or(IoApicError::OverlappingGsiRanges)?;
        ranges[index] = GsiRange {
            start: io_apic.gsi_base,
            end,
        };
        capacities[index] = max_entry + 1;
    }
    validate_gsi_ranges(&ranges[..topology.io_apics().len()])?;

    for (index, _) in topology.io_apics().iter().enumerate() {
        let base = mmio_virt[index].unwrap();
        let count = capacities[index];
        // SAFETY: every redirection register lies in the IOAPIC's mapped page.
        for entry in 0..count {
            unsafe {
                ioapic_write(base, IOAPIC_REDIR_BASE + entry * 2, IOAPIC_REDIR_MASK);
                ioapic_write(base, IOAPIC_REDIR_BASE + entry * 2 + 1, 0);
            }
        }
    }

    let (controller_index, gsi, polarity, trigger) = route_for_source(
        topology,
        &ranges[..topology.io_apics().len()],
        ROUTED_IRQ_SOURCE,
    )?;
    let range = ranges[controller_index];
    if gsi < range.start || gsi > range.end {
        return Err(IoApicError::OverrideOutsideGsiRanges);
    }
    let entry = gsi - range.start;
    let (polarity_bits, trigger_bits) = source_flags(polarity, trigger);
    let low = u32::from(IOAPIC_ROUTED_VECTOR) | polarity_bits | trigger_bits;
    let high = (destination_apic_id & 0xFF) << 24;
    let base = mmio_virt[controller_index].unwrap();
    // SAFETY: the selected entry is in the discovered redirection table and all other entries
    // remain masked.
    unsafe {
        ioapic_write(base, IOAPIC_REDIR_BASE + entry * 2 + 1, high);
        ioapic_write(base, IOAPIC_REDIR_BASE + entry * 2, low);
        let readback = ioapic_read(base, IOAPIC_REDIR_BASE + entry * 2);
        if readback & IOAPIC_REDIR_MASK != 0 || readback & 0xFF != u32::from(IOAPIC_ROUTED_VECTOR) {
            return Err(IoApicError::ReadbackMismatch);
        }
    }

    crate::arch::x86_64::apic::reset_ioapic_irq_count();
    // Program PIT channel 0 at 100 Hz and enable maskable interrupts for the bounded live route.
    // SAFETY: ports are the architectural PIT channel-0 command/data ports.
    unsafe {
        outb(PIT_MODE_CMD, 0x34);
        outb(PIT_CH0_DATA, (PIT_RELOAD_100HZ & 0xFF) as u8);
        outb(PIT_CH0_DATA, (PIT_RELOAD_100HZ >> 8) as u8);
        asm!("sti", options(nomem, nostack, preserves_flags));
    }
    let start = unsafe { rdtsc_serialized() };
    while crate::arch::x86_64::apic::ioapic_irq_count() < MAX_ROUTED_IRQ_TICKS {
        let now = unsafe { rdtsc_serialized() };
        if now.saturating_sub(start) > MAX_WAIT_TSC_CYCLES {
            unsafe {
                asm!("cli", options(nomem, nostack, preserves_flags));
            }
            return Err(IoApicError::RoutedInterruptTimeout);
        }
        // SAFETY: the IDT and route are active. HLT yields until PIT IRQ0 arrives.
        unsafe {
            asm!("hlt", options(nomem, nostack, preserves_flags));
        }
    }
    // SAFETY: stop PIT and mask the routed redirection before inspecting ISR state.
    unsafe {
        asm!("cli", options(nomem, nostack, preserves_flags));
        outb(PIT_MODE_CMD, 0x30);
        ioapic_write(base, IOAPIC_REDIR_BASE + entry * 2, low | IOAPIC_REDIR_MASK);
        if crate::arch::x86_64::apic::vector_in_service(IOAPIC_ROUTED_VECTOR) {
            return Err(IoApicError::RoutedInterruptInService);
        }
    }
    println!(
        "  ioapic routing: controllers={} routed_gsi={} vector={:#04x} delivered_irqs={}",
        topology.io_apics().len(),
        gsi,
        IOAPIC_ROUTED_VECTOR,
        crate::arch::x86_64::apic::ioapic_irq_count()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_overlapping_gsi_ranges() {
        assert_eq!(
            validate_gsi_ranges(&[
                GsiRange { start: 0, end: 23 },
                GsiRange { start: 23, end: 47 },
            ]),
            Err(IoApicError::OverlappingGsiRanges)
        );
    }

    #[test]
    fn accepts_adjacent_gsi_ranges() {
        assert_eq!(
            validate_gsi_ranges(&[
                GsiRange { start: 0, end: 23 },
                GsiRange { start: 24, end: 47 },
            ]),
            Ok(())
        );
    }
}
