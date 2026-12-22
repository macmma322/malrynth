//! Hardware-independent interrupt-vector policy, Local APIC register encodings, and
//! `IA32_APIC_BASE` validation for M1D.
//!
//! Keeps vector ownership, EOI rules, spurious-vector invariants, and APIC MSR decoding in safe,
//! host-tested Rust before `core/kernel/src/arch/x86_64/apic.rs` touches hardware registers.

use crate::acpi::{MadtTopology, Polarity, TriggerMode};
use crate::memory::ARCH_MAX_PHYS_BITS;

/// Exclusive upper bound on architectural CPU exception vectors (`0..32`).
pub const CPU_EXCEPTION_LIMIT: u8 = 32;

/// First IDT vector assigned to the remapped and masked legacy 8259A PIC (`0x20..=0x2F`).
///
/// Even when the 8259A PIC is masked, hardware can still emit spurious `IRQ7` (`0x27`) or `IRQ15`
/// (`0x2F`) if an edge glitches before masking completes. Quarantining `0x20..=0x2F` prevents
/// legacy PIC vectors from ever colliding with architectural exceptions (`0..31`) or APIC vectors.
pub const LEGACY_PIC_VECTOR_BASE: u8 = 0x20;
/// Last IDT vector in the quarantined legacy 8259A PIC range (`0x2F`).
pub const LEGACY_PIC_VECTOR_END: u8 = 0x2F;

/// IDT vector assigned to the Local APIC timer (`0x30` = 48, APIC priority class 3).
pub const LAPIC_TIMER_VECTOR: u8 = 0x30;

/// First bounded I/O APIC routed vector used by the M1D acceptance path.
pub const IOAPIC_ROUTED_VECTOR: u8 = 0x31;

/// IDT vector assigned to the Local APIC internal error LVT (`0xFE` = 254).
pub const LAPIC_ERROR_VECTOR: u8 = 0xFE;

/// IDT vector assigned to the Local APIC Spurious Interrupt Vector Register (`0xFF` = 255).
///
/// Low nibble `0xF` (`1111b`) satisfies older Intel P6/Haswell families where `SVR[3:0]` may be
/// hardwired to ones in hardware.
pub const LAPIC_SPURIOUS_VECTOR: u8 = 0xFF;

/// `IA32_APIC_BASE` MSR address (`0x1B`).
pub const IA32_APIC_BASE_MSR: u32 = 0x0000_001B;
/// `IA32_APIC_BASE` bit 8: processor is the Bootstrap Processor (`BSP`).
pub const APIC_BASE_BSP: u64 = 1 << 8;
/// `IA32_APIC_BASE` bit 10: x2APIC mode enabled (`EXTD`).
pub const APIC_BASE_X2APIC_EXTD: u64 = 1 << 10;
/// `IA32_APIC_BASE` bit 11: Local APIC global enable (`EN`).
pub const APIC_BASE_GLOBAL_ENABLE: u64 = 1 << 11;
/// 4 KiB page frame mask within `IA32_APIC_BASE` (`bits[51:12]`).
pub const APIC_BASE_ADDR_MASK: u64 = 0x000F_FFFF_FFFF_F000;

// Standard xAPIC MMIO byte offsets (Intel SDM Vol. 3A Table 10-1).
/// Local APIC ID Register offset.
pub const LAPIC_REG_ID: u32 = 0x020;
/// Local APIC Version Register offset.
pub const LAPIC_REG_VERSION: u32 = 0x030;
/// Task Priority Register (`TPR`) offset.
pub const LAPIC_REG_TPR: u32 = 0x080;
/// End-Of-Interrupt Register (`EOI`) offset.
pub const LAPIC_REG_EOI: u32 = 0x0B0;
/// Spurious Interrupt Vector Register (`SVR`) offset.
pub const LAPIC_REG_SVR: u32 = 0x0F0;
/// In-Service Register (`ISR`) base offset (`0x100..=0x170`, eight 32-bit words).
pub const LAPIC_REG_ISR_BASE: u32 = 0x100;
/// Interrupt Request Register (`IRR`) base offset (`0x200..=0x270`, eight 32-bit words).
pub const LAPIC_REG_IRR_BASE: u32 = 0x200;
/// Error Status Register (`ESR`) offset.
pub const LAPIC_REG_ESR: u32 = 0x280;
/// LVT Corrected Machine Check Interrupt (`CMCI`) offset.
pub const LAPIC_REG_LVT_CMCI: u32 = 0x2F0;
/// LVT Timer Register offset.
pub const LAPIC_REG_LVT_TIMER: u32 = 0x320;
/// LVT Thermal Sensor Register offset.
pub const LAPIC_REG_LVT_THERMAL: u32 = 0x330;
/// LVT Performance Monitoring Counters Register offset.
pub const LAPIC_REG_LVT_PMC: u32 = 0x340;
/// LVT LINT0 Register offset.
pub const LAPIC_REG_LVT_LINT0: u32 = 0x350;
/// LVT LINT1 Register offset.
pub const LAPIC_REG_LVT_LINT1: u32 = 0x360;
/// LVT Error Register offset.
pub const LAPIC_REG_LVT_ERROR: u32 = 0x370;
/// Timer Initial Count Register offset.
pub const LAPIC_REG_TIMER_INIT_COUNT: u32 = 0x380;
/// Timer Current Count Register offset.
pub const LAPIC_REG_TIMER_CURRENT_COUNT: u32 = 0x390;
/// Timer Divide Configuration Register offset.
pub const LAPIC_REG_TIMER_DIVIDE: u32 = 0x3E0;

/// LVT bit 16: masks interrupt delivery when set.
pub const LVT_MASKED: u32 = 1 << 16;
/// LVT Timer mode bit 17: periodic mode (`01b << 17`; `00b << 17` is one-shot).
pub const LVT_TIMER_PERIODIC: u32 = 1 << 17;
/// `SVR` bit 8: Local APIC software enable.
pub const SVR_SOFTWARE_ENABLE: u32 = 1 << 8;
/// Timer Divide Configuration encoding for divide-by-16 (`0b0011`).
pub const TIMER_DIVIDE_BY_16: u32 = 0b0011;

/// Operating mode selected for the Local APIC from `CPUID` and `IA32_APIC_BASE`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApicOperatingMode {
    /// Memory-mapped xAPIC mode at the 4 KiB physical page reported in `IA32_APIC_BASE`.
    XApicMmio {
        /// Page-aligned physical base address from `IA32_APIC_BASE`.
        phys_base: u64,
    },
    /// MSR-based x2APIC mode (`0x800..`), used only when firmware entered with `EXTD == 1` and
    /// `CPUID.01H:ECX[21]` confirms architectural x2APIC support.
    X2ApicMsr,
}

/// Validated `IA32_APIC_BASE` state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ValidatedApicBase {
    /// Whether this logical processor is the Bootstrap Processor (`BSP`).
    pub is_bsp: bool,
    /// Whether `IA32_APIC_BASE.EN` was already set by firmware (if false, kernel sets `EN=1`).
    pub was_globally_enabled: bool,
    /// Validated access mode (`XApicMmio` vs pre-enabled `X2ApicMsr`).
    pub mode: ApicOperatingMode,
}

/// Errors encountered while validating CPU APIC capabilities or `IA32_APIC_BASE`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApicValidationError {
    /// `CPUID.01H:EDX[9]` reports no on-chip Local APIC.
    CpuLacksLocalApic,
    /// `max_phys_bits` lies outside `[32, 52]`.
    InvalidMaxPhysBits,
    /// Firmware set `EXTD=1` with `EN=0` (architecturally illegal `#GP` state, SDM §10.12.1).
    IllegalExtdWithoutGlobalEnable,
    /// Firmware set `EXTD=1` on a CPU that does not advertise `CPUID.01H:ECX.x2APIC`.
    X2ApicUnsupportedByCpu,
    /// `IA32_APIC_BASE` sets architectural reserved bits (`[7:0]`, bit `9`, or `>= MAXPHYADDR`).
    ReservedBitsSet,
    /// `IA32_APIC_BASE` physical base is zero or exceeds `1 << max_phys_bits`.
    InvalidMmioPhysicalBase,
    /// Local APIC version does not expose the integrated timer, LINT and error LVTs.
    MissingRequiredLocalApicRegisters,
    /// Boot execution is not on the BSP or its ID is not in the enabled MADT set.
    InvalidBootProcessorIdentity,
    /// The MADT xAPIC address disagrees with the architectural MSR.
    MadtLocalApicBaseMismatch,
    /// The firmware left local APIC requests pending or in service at handoff.
    OutstandingFirmwareInterrupts,
}

/// Validates `IA32_APIC_BASE` against CPUID capabilities and `MAXPHYADDR`.
///
/// Policy: Malrynth never blindly transitions xAPIC -> x2APIC in M1D (preserving uniform xAPIC
/// behavior across QEMU `qemu64` and Haswell hardware), while safely handling firmware that
/// already locked x2APIC (`EXTD=1, EN=1`) if `CPUID` confirms support.
pub const fn validate_apic_base_msr(
    raw_msr: u64,
    cpuid_apic: bool,
    cpuid_x2apic: bool,
    max_phys_bits: u8,
) -> Result<ValidatedApicBase, ApicValidationError> {
    if !cpuid_apic {
        return Err(ApicValidationError::CpuLacksLocalApic);
    }
    if max_phys_bits < 32 || max_phys_bits > ARCH_MAX_PHYS_BITS {
        return Err(ApicValidationError::InvalidMaxPhysBits);
    }
    let phys_limit = 1u64 << max_phys_bits;
    let valid_phys_mask = (phys_limit - 1) & !0xFFF;
    let allowed_mask =
        APIC_BASE_BSP | APIC_BASE_X2APIC_EXTD | APIC_BASE_GLOBAL_ENABLE | valid_phys_mask;
    if (raw_msr & !allowed_mask) != 0 {
        return Err(ApicValidationError::ReservedBitsSet);
    }

    let is_bsp = (raw_msr & APIC_BASE_BSP) != 0;
    let extd = (raw_msr & APIC_BASE_X2APIC_EXTD) != 0;
    let en = (raw_msr & APIC_BASE_GLOBAL_ENABLE) != 0;

    if extd && !en {
        return Err(ApicValidationError::IllegalExtdWithoutGlobalEnable);
    }
    if extd {
        if !cpuid_x2apic {
            return Err(ApicValidationError::X2ApicUnsupportedByCpu);
        }
        return Ok(ValidatedApicBase {
            is_bsp,
            was_globally_enabled: true,
            mode: ApicOperatingMode::X2ApicMsr,
        });
    }

    let phys_base = raw_msr & valid_phys_mask;
    if phys_base == 0 {
        return Err(ApicValidationError::InvalidMmioPhysicalBase);
    }
    let Some(phys_end) = phys_base.checked_add(4096) else {
        return Err(ApicValidationError::InvalidMmioPhysicalBase);
    };
    if phys_end > phys_limit {
        return Err(ApicValidationError::InvalidMmioPhysicalBase);
    }

    Ok(ValidatedApicBase {
        is_bsp,
        was_globally_enabled: en,
        mode: ApicOperatingMode::XApicMmio { phys_base },
    })
}

/// Semantic routing disposition of any 8-bit x86-64 IDT vector (`0..=255`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InterruptDisposition {
    /// Synchronous/architectural CPU exception (`0..=31`).
    CpuException(u8),
    /// Quarantined legacy 8259A PIC vector (`0x20..=0x2F`), masked during boot.
    LegacyPicQuarantined {
        /// Raw IDT vector (`32..=47`).
        vector: u8,
        /// 8259A IRQ line (`0..=15`).
        irq_line: u8,
        /// `true` for `IRQ7` (`0x27`) or `IRQ15` (`0x2F`), classic 8259A spurious lines.
        likely_spurious: bool,
    },
    /// Calibrated Local APIC timer interrupt (`0x30`).
    LocalApicTimer,
    /// Controlled I/O APIC routed interrupt (`0x31`).
    IoApicRouted,
    /// Local APIC internal error interrupt (`0xFE`).
    LocalApicError,
    /// Local APIC spurious vector (`0xFF`; a genuine spurious interrupt **never** gets an `EOI`).
    LocalApicSpurious,
    /// Unassigned external interrupt vector (`0x32..=0xFD`).
    UnassignedExternal(u8),
}

impl InterruptDisposition {
    /// Classifies an 8-bit IDT vector according to M1D's explicit vector ownership policy.
    #[must_use]
    pub const fn classify(vector: u8) -> Self {
        if vector < CPU_EXCEPTION_LIMIT {
            Self::CpuException(vector)
        } else if vector >= LEGACY_PIC_VECTOR_BASE && vector <= LEGACY_PIC_VECTOR_END {
            let irq_line = vector - LEGACY_PIC_VECTOR_BASE;
            Self::LegacyPicQuarantined {
                vector,
                irq_line,
                likely_spurious: irq_line == 7 || irq_line == 15,
            }
        } else if vector == LAPIC_TIMER_VECTOR {
            Self::LocalApicTimer
        } else if vector == IOAPIC_ROUTED_VECTOR {
            Self::IoApicRouted
        } else if vector == LAPIC_ERROR_VECTOR {
            Self::LocalApicError
        } else if vector == LAPIC_SPURIOUS_VECTOR {
            Self::LocalApicSpurious
        } else {
            Self::UnassignedExternal(vector)
        }
    }

    /// Returns whether the Local APIC `EOI` register (`0x0B0`) should be written unconditionally
    /// (`true` for known LAPIC-delivered vectors `Timer`, `IoApicRouted`, and `Error`, `false` for
    /// `Spurious`, `CpuException`, and `LegacyPicQuarantined`).
    #[must_use]
    pub const fn requires_unconditional_lapic_eoi(self) -> bool {
        matches!(
            self,
            Self::LocalApicTimer | Self::IoApicRouted | Self::LocalApicError
        )
    }

    /// Returns whether the dispatcher must write `EOI`, given the vector's Local APIC `ISR` bit.
    ///
    /// Spurious, quarantined and unassigned vectors are acknowledged only when in service: a real
    /// Local APIC delivery would otherwise block its priority class, while a genuine spurious or
    /// 8259A interrupt leaves the bit clear and an `EOI` would retire an unrelated interrupt.
    #[must_use]
    pub const fn needs_lapic_eoi(self, in_service: bool) -> bool {
        match self {
            Self::CpuException(_) => false,
            _ => in_service || self.requires_unconditional_lapic_eoi(),
        }
    }

    /// Returns whether this external interrupt counts toward [`UNEXPECTED_IRQ_STORM_LIMIT`].
    #[must_use]
    pub const fn counts_toward_storm(self) -> bool {
        !matches!(
            self,
            Self::CpuException(_) | Self::LocalApicTimer | Self::IoApicRouted
        )
    }
}

/// Unexpected interrupts tolerated in one finite boot IRQ window before the kernel halts.
///
/// The Local APIC holds at most one requested and one in-service interrupt per vector, so sources
/// that do not keep firing can deliver at most `2 * 224` external interrupts in a window.
pub const UNEXPECTED_IRQ_STORM_LIMIT: u32 = 1024;

/// Whether `count` unexpected interrupts in one IRQ window mean a source keeps firing and main
/// context, which owns the boot deadline, may never run again.
#[must_use]
pub const fn is_unexpected_irq_storm(count: u32) -> bool {
    count >= UNEXPECTED_IRQ_STORM_LIMIT
}

/// Computes the xAPIC `ISR` 32-bit register byte offset (`0x100..=0x170`) and bitmask for `vector`.
#[must_use]
pub const fn lapic_isr_offset_and_mask(vector: u8) -> (u32, u32) {
    let word_index = (vector / 32) as u32;
    let bit_index = (vector % 32) as u32;
    (LAPIC_REG_ISR_BASE + word_index * 0x10, 1u32 << bit_index)
}

/// Converts a validated xAPIC MMIO register byte offset (`0x020..=0x3F0`, 16-byte aligned) into
/// its corresponding x2APIC MSR index (`0x800 + (offset >> 4)`).
#[must_use]
pub const fn xapic_offset_to_x2apic_msr(mmio_offset: u32) -> Option<u32> {
    if !mmio_offset.is_multiple_of(0x10) || mmio_offset > 0x3F0 {
        return None;
    }
    Some(0x800 + (mmio_offset >> 4))
}

/// Encodes the Local APIC `SVR` register value, enforcing P6/Haswell `bits[3:0] == 0xF` alignment
/// on the spurious vector.
#[must_use]
pub const fn encode_svr(spurious_vector: u8, software_enable: bool) -> Option<u32> {
    if spurious_vector < 32 || (spurious_vector & 0x0F) != 0x0F {
        return None;
    }
    let mut val = spurious_vector as u32;
    if software_enable {
        val |= SVR_SOFTWARE_ENABLE;
    }
    Some(val)
}

/// Encodes the Local APIC `LVT_TIMER` register value.
#[must_use]
pub const fn encode_lvt_timer(vector: u8, periodic: bool, masked: bool) -> Option<u32> {
    if vector < 32 {
        return None;
    }
    let mut val = vector as u32;
    if periodic {
        val |= LVT_TIMER_PERIODIC;
    }
    if masked {
        val |= LVT_MASKED;
    }
    Some(val)
}

/// Validates the integrated Local APIC version and minimum four required LVT entries.
pub const fn decode_lapic_version(raw_version: u32) -> Result<(u8, u8), ApicValidationError> {
    let version = (raw_version & 0xFF) as u8;
    let max_lvt = ((raw_version >> 16) & 0xFF) as u8;
    if version < 0x10 || version == 0xFF || max_lvt < 3 || max_lvt == 0xFF {
        return Err(ApicValidationError::MissingRequiredLocalApicRegisters);
    }
    Ok((version, max_lvt))
}

/// Checks the BSP identity against the processors enabled for this boot.
pub fn validate_bsp_identity(
    topology: &MadtTopology,
    is_bsp: bool,
    apic_id: u32,
) -> Result<(), ApicValidationError> {
    if !is_bsp
        || !topology
            .local_apics()
            .iter()
            .any(|entry| entry.enabled && entry.apic_id == apic_id)
    {
        return Err(ApicValidationError::InvalidBootProcessorIdentity);
    }
    Ok(())
}

/// First 32-bit redirection register index in an 82093AA-compatible I/O APIC (`IOREDTBL0` low).
pub const IOAPIC_REDIR_BASE: u32 = 0x10;
/// Maximum valid `max_redirection_entry` index in an 8-bit `IOREGSEL` space
/// (`0x10 + 119 * 2 + 1 == 0xFE <= 0xFF`), preventing selector wraparound or reserved-bit writes
/// when floating MMIO returns `0xFFFF_FFFF`.
pub const IOAPIC_MAX_REDIR_ENTRY_INDEX: u32 = 119;
/// I/O APIC redirection-entry bit 13: Active-Low pin polarity (`0` = Active-High).
pub const IOAPIC_REDIR_POLARITY_LOW: u32 = 1 << 13;
/// I/O APIC redirection-entry bit 15: Level-triggered mode (`0` = Edge-triggered).
pub const IOAPIC_REDIR_TRIGGER_LEVEL: u32 = 1 << 15;
/// I/O APIC redirection-entry bit 16: Masks interrupt delivery when set.
pub const IOAPIC_REDIR_MASK: u32 = 1 << 16;

/// Inclusive Global System Interrupt (`GSI`) span owned by one I/O APIC controller.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GsiRange {
    /// First GSI handled by this controller.
    pub start: u32,
    /// Last GSI handled by this controller (inclusive).
    pub end: u32,
}

/// Pure validation errors for MADT-derived I/O APIC controller capacity, GSI ranges, source
/// overrides, and destination APIC IDs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IoApicValidationError {
    /// `IOAPICVER` returned floating MMIO (`0`/`0xFFFFFFFF`) or an invalid redirection count.
    InvalidVersionOrCapacity,
    /// `IOAPICID` returned all-ones, so no controller answers at the mapped address.
    FloatingIdRegister,
    /// Inclusive GSI ranges wrapped `u32`, were inverted, or overlapped across controllers.
    OverlappingGsiRanges,
    /// Destination APIC ID is not present as an enabled processor in `MadtTopology`.
    DestinationNotInMadt,
    /// Destination APIC ID exceeds the 8-bit unicast xAPIC physical destination field (`>= 0xFF`).
    DestinationOutOfPhysicalRange,
    /// A MADT Interrupt Source Override used a non-ISA bus or an out-of-range ISA IRQ (`>= 16`).
    UnsupportedSourceOverride,
    /// A MADT Interrupt Source Override or ISA IRQ mapped outside all discovered I/O APIC GSI spans.
    OverrideOutsideGsiRanges,
    /// An edge-only ISA timer source was overridden to level-triggered delivery without a level EOI handler.
    UnsupportedLevelTriggeredTimerOverride,
    /// Requested interrupt vector lies in the reserved CPU exception range (`< 32`).
    IllegalInterruptVector,
}

/// Validates a raw 32-bit `IOAPICVER` register read, rejecting floating-bus `0xFFFF_FFFF` / `0`
/// reads and bounding `max_redirection_entry` to `1..=119` so `0x10 + index * 2 + 1 <= 0xFF`.
pub const fn decode_ioapic_version(raw_version: u32) -> Result<(u8, u32), IoApicValidationError> {
    if raw_version & 0xFF == 0 || raw_version & 0xFF == 0xFF {
        return Err(IoApicValidationError::InvalidVersionOrCapacity);
    }
    let version = (raw_version & 0xFF) as u8;
    let max_entry = (raw_version >> 16) & 0xFF;
    if max_entry == 0 || max_entry > IOAPIC_MAX_REDIR_ENTRY_INDEX {
        return Err(IoApicValidationError::InvalidVersionOrCapacity);
    }
    Ok((version, max_entry))
}

/// Non-fatal disagreement between an I/O APIC's ID register and its MADT entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IoApicIdMismatch {
    /// ID byte (`IOAPICID[31:24]`) read from hardware.
    pub register_id: u8,
    /// ID declared by the MADT.
    pub madt_id: u8,
}

/// Compares the I/O APIC ID register with MADT, rejecting only a floating-bus (all-ones) read.
///
/// A mismatch is returned for diagnostics, not refused: 82093AA parts implement four ID bits, later
/// parts eight, and firmware may leave the register unprogrammed. The controller is identified by
/// its MADT address, validated version and GSI range.
pub const fn validate_ioapic_identity(
    raw_id: u32,
    madt_id: u8,
) -> Result<Option<IoApicIdMismatch>, IoApicValidationError> {
    if raw_id == u32::MAX {
        return Err(IoApicValidationError::FloatingIdRegister);
    }
    let register_id = (raw_id >> 24) as u8;
    if register_id == madt_id {
        return Ok(None);
    }
    Ok(Some(IoApicIdMismatch {
        register_id,
        madt_id,
    }))
}

/// Verifies programmed routing fields, ignoring dynamic delivery status and edge-mode Remote IRR.
#[must_use]
pub const fn ioapic_route_matches(expected: (u32, u32), observed: (u32, u32)) -> bool {
    const LOW_PROGRAMMED: u32 =
        0x0FFF | IOAPIC_REDIR_POLARITY_LOW | IOAPIC_REDIR_TRIGGER_LEVEL | IOAPIC_REDIR_MASK;
    const DESTINATION: u32 = 0xFF00_0000;
    (expected.0 & LOW_PROGRAMMED) == (observed.0 & LOW_PROGRAMMED)
        && (expected.1 & DESTINATION) == (observed.1 & DESTINATION)
}

/// Validates that all discovered I/O APIC inclusive GSI ranges are non-inverted and pairwise disjoint.
pub fn validate_gsi_ranges(ranges: &[GsiRange]) -> Result<(), IoApicValidationError> {
    for (index, range) in ranges.iter().enumerate() {
        if range.end < range.start {
            return Err(IoApicValidationError::OverlappingGsiRanges);
        }
        for other in &ranges[..index] {
            if range.start <= other.end && other.start <= range.end {
                return Err(IoApicValidationError::OverlappingGsiRanges);
            }
        }
    }
    Ok(())
}

/// Validates that `destination_apic_id` belongs to an enabled processor in `topology` and fits in
/// the 8-bit unicast physical destination field (`0..=254`, excluding `0xFF` broadcast).
pub fn validate_ioapic_destination(
    topology: &MadtTopology,
    destination_apic_id: u32,
) -> Result<u8, IoApicValidationError> {
    if !topology
        .local_apics()
        .iter()
        .any(|cpu| cpu.enabled && cpu.apic_id == destination_apic_id)
    {
        return Err(IoApicValidationError::DestinationNotInMadt);
    }
    if destination_apic_id >= 0xFF {
        return Err(IoApicValidationError::DestinationOutOfPhysicalRange);
    }
    Ok(destination_apic_id as u8)
}

/// Resolves an ISA IRQ (`0..=15`) through MADT Interrupt Source Overrides into
/// `(controller_index, gsi, resolved_polarity, resolved_trigger)`, validating **every** override
/// in `topology` against the discovered controller GSI ranges.
pub fn resolve_isa_irq_route(
    topology: &MadtTopology,
    ranges: &[GsiRange],
    source_irq: u8,
    require_edge_trigger: bool,
) -> Result<(usize, u32, Polarity, TriggerMode), IoApicValidationError> {
    if source_irq >= 16 {
        return Err(IoApicValidationError::UnsupportedSourceOverride);
    }
    if ranges.is_empty() {
        return Err(IoApicValidationError::OverrideOutsideGsiRanges);
    }

    let mut matched: Option<(usize, u32, Polarity, TriggerMode)> = None;
    for ovr in topology.source_overrides() {
        if ovr.bus != 0 || ovr.source_irq >= 16 {
            return Err(IoApicValidationError::UnsupportedSourceOverride);
        }
        let Some(ctrl_idx) = ranges
            .iter()
            .position(|r| ovr.gsi >= r.start && ovr.gsi <= r.end)
        else {
            return Err(IoApicValidationError::OverrideOutsideGsiRanges);
        };
        if ovr.source_irq == source_irq {
            let pol = match ovr.polarity {
                Polarity::BusDefault | Polarity::ActiveHigh => Polarity::ActiveHigh,
                Polarity::ActiveLow => Polarity::ActiveLow,
            };
            let trig = match ovr.trigger_mode {
                TriggerMode::BusDefault | TriggerMode::Edge => TriggerMode::Edge,
                TriggerMode::Level => TriggerMode::Level,
            };
            matched = Some((ctrl_idx, ovr.gsi, pol, trig));
        }
    }

    let (ctrl_idx, gsi, pol, trig) = if let Some(found) = matched {
        found
    } else {
        let gsi = u32::from(source_irq);
        let Some(ctrl_idx) = ranges.iter().position(|r| gsi >= r.start && gsi <= r.end) else {
            return Err(IoApicValidationError::OverrideOutsideGsiRanges);
        };
        (ctrl_idx, gsi, Polarity::ActiveHigh, TriggerMode::Edge)
    };

    if require_edge_trigger && trig == TriggerMode::Level {
        return Err(IoApicValidationError::UnsupportedLevelTriggeredTimerOverride);
    }
    Ok((ctrl_idx, gsi, pol, trig))
}

/// Encodes `(low, high)` 32-bit halves of a 64-bit I/O APIC redirection entry in physical fixed
/// delivery mode, rejecting illegal vectors `< 32`.
pub const fn encode_ioapic_redirection_entry(
    vector: u8,
    polarity: Polarity,
    trigger: TriggerMode,
    destination_apic_id: u8,
    masked: bool,
) -> Result<(u32, u32), IoApicValidationError> {
    if vector < CPU_EXCEPTION_LIMIT || destination_apic_id == 0xFF {
        return Err(IoApicValidationError::IllegalInterruptVector);
    }
    let mut low = vector as u32;
    if matches!(polarity, Polarity::ActiveLow) {
        low |= IOAPIC_REDIR_POLARITY_LOW;
    }
    if matches!(trigger, TriggerMode::Level) {
        low |= IOAPIC_REDIR_TRIGGER_LEVEL;
    }
    if masked {
        low |= IOAPIC_REDIR_MASK;
    }
    let high = (destination_apic_id as u32) << 24;
    Ok((low, high))
}

/// Safe initial masked value for unused I/O APIC redirection entries (`MASK | 0xFF`, never illegal
/// vector `0x00`).
#[must_use]
pub const fn encode_ioapic_masked_unused() -> (u32, u32) {
    (IOAPIC_REDIR_MASK | (LAPIC_SPURIOUS_VECTOR as u32), 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vector_policy_separates_exceptions_pic_timer_error_and_spurious() {
        assert_eq!(
            InterruptDisposition::classify(14),
            InterruptDisposition::CpuException(14)
        );
        assert_eq!(
            InterruptDisposition::classify(0x27),
            InterruptDisposition::LegacyPicQuarantined {
                vector: 0x27,
                irq_line: 7,
                likely_spurious: true,
            }
        );
        assert_eq!(
            InterruptDisposition::classify(LAPIC_TIMER_VECTOR),
            InterruptDisposition::LocalApicTimer
        );
        assert!(InterruptDisposition::LocalApicTimer.requires_unconditional_lapic_eoi());
        assert!(InterruptDisposition::LocalApicError.requires_unconditional_lapic_eoi());
        assert!(!InterruptDisposition::LocalApicSpurious.requires_unconditional_lapic_eoi());
        assert_eq!(
            InterruptDisposition::classify(0x80),
            InterruptDisposition::UnassignedExternal(0x80)
        );
    }

    #[test]
    fn eoi_follows_in_service_bit_for_vectors_without_an_assigned_source() {
        for vector in 0..=u8::MAX {
            let disposition = InterruptDisposition::classify(vector);
            let assigned = matches!(
                vector,
                LAPIC_TIMER_VECTOR | IOAPIC_ROUTED_VECTOR | LAPIC_ERROR_VECTOR
            );
            assert_eq!(
                disposition.needs_lapic_eoi(true),
                vector >= 32,
                "in service, vector {vector:#04x}"
            );
            assert_eq!(
                disposition.needs_lapic_eoi(false),
                assigned,
                "not in service, vector {vector:#04x}"
            );
        }
    }

    #[test]
    fn storm_guard_counts_only_unexpected_vectors_and_trips_at_the_limit() {
        for vector in 0..=u8::MAX {
            let expected_source =
                vector < 32 || vector == LAPIC_TIMER_VECTOR || vector == IOAPIC_ROUTED_VECTOR;
            assert_eq!(
                InterruptDisposition::classify(vector).counts_toward_storm(),
                !expected_source,
                "vector {vector:#04x}"
            );
        }
        // One requested plus one in-service interrupt on every external vector is not a storm.
        assert!(!is_unexpected_irq_storm(2 * 224));
        assert!(!is_unexpected_irq_storm(UNEXPECTED_IRQ_STORM_LIMIT - 1));
        assert!(is_unexpected_irq_storm(UNEXPECTED_IRQ_STORM_LIMIT));
        assert!(is_unexpected_irq_storm(u32::MAX));
    }

    #[test]
    fn apic_base_validation_enforces_cpuid_maxphyaddr_and_sdm_rules() {
        // Missing CPUID APIC bit is rejected cleanly.
        assert_eq!(
            validate_apic_base_msr(0xFEE0_0900, false, false, 39),
            Err(ApicValidationError::CpuLacksLocalApic)
        );
        // Standard Haswell BSP xAPIC (`0xFEE0_0000 | BSP | EN`, 39-bit MAXPHYADDR).
        let ok = validate_apic_base_msr(0xFEE0_0900, true, true, 39).unwrap();
        assert!(ok.is_bsp);
        assert!(ok.was_globally_enabled);
        assert_eq!(
            ok.mode,
            ApicOperatingMode::XApicMmio {
                phys_base: 0xFEE0_0000
            }
        );
        // Non-default firmware-relocated APIC MMIO base (`0xFED8_0000`) is respected, never hardcoded.
        let relocated = validate_apic_base_msr(0xFED8_0800, true, false, 40).unwrap();
        assert!(!relocated.is_bsp);
        assert_eq!(
            relocated.mode,
            ApicOperatingMode::XApicMmio {
                phys_base: 0xFED8_0000
            }
        );
        // Address exceeding 36-bit MAXPHYADDR sets reserved physical bits and is rejected.
        assert_eq!(
            validate_apic_base_msr(0x0010_0000_0900, true, false, 36),
            Err(ApicValidationError::ReservedBitsSet)
        );
        // Reserved low bits [7:0], bit 9, or high bits [63:52] are rejected in both xAPIC and x2APIC.
        assert_eq!(
            validate_apic_base_msr(0xFEE0_0901, true, true, 40),
            Err(ApicValidationError::ReservedBitsSet)
        );
        assert_eq!(
            validate_apic_base_msr(0xFEE0_0B00, true, true, 40),
            Err(ApicValidationError::ReservedBitsSet)
        );
        assert_eq!(
            validate_apic_base_msr((1u64 << 52) | 0xFEE0_0D00, true, true, 40),
            Err(ApicValidationError::ReservedBitsSet)
        );
        // Zero physical base in xAPIC mode is rejected.
        assert_eq!(
            validate_apic_base_msr(0x0000_0900, true, false, 40),
            Err(ApicValidationError::InvalidMmioPhysicalBase)
        );
        // Illegal EXTD=1 with EN=0 is rejected.
        assert_eq!(
            validate_apic_base_msr(0xFEE0_0400, true, true, 40),
            Err(ApicValidationError::IllegalExtdWithoutGlobalEnable)
        );
        // Pre-enabled x2APIC without CPUID support is rejected; with CPUID support succeeds.
        assert_eq!(
            validate_apic_base_msr(0xFEE0_0D00, true, false, 40),
            Err(ApicValidationError::X2ApicUnsupportedByCpu)
        );
        assert_eq!(
            validate_apic_base_msr(0xFEE0_0D00, true, true, 40)
                .unwrap()
                .mode,
            ApicOperatingMode::X2ApicMsr
        );
    }

    #[test]
    fn svr_lvt_and_isr_encodings_match_x86_64_sdm() {
        assert_eq!(encode_svr(0xF0, true), None); // low nibble must be 0xF for P6/Haswell safety
        assert_eq!(encode_svr(0x1F, true), None); // vector < 32 forbidden
        assert_eq!(encode_svr(LAPIC_SPURIOUS_VECTOR, true), Some(0x1FF));

        assert_eq!(encode_lvt_timer(14, true, false), None);
        assert_eq!(
            encode_lvt_timer(LAPIC_TIMER_VECTOR, true, false),
            Some(0x0002_0030)
        );
        assert_eq!(
            encode_lvt_timer(LAPIC_TIMER_VECTOR, false, true),
            Some(0x0001_0030)
        );

        assert_eq!(lapic_isr_offset_and_mask(0x30), (0x110, 1 << 16));
        assert_eq!(lapic_isr_offset_and_mask(0xFF), (0x170, 1 << 31));
        assert_eq!(xapic_offset_to_x2apic_msr(LAPIC_REG_EOI), Some(0x80B));
        assert_eq!(xapic_offset_to_x2apic_msr(0x0B4), None);
    }

    #[test]
    fn ioapic_identity_accepts_full_byte_ids_and_reports_mismatch() {
        for id in [15u8, 16, 25, 0xF0] {
            assert_eq!(validate_ioapic_identity(u32::from(id) << 24, id), Ok(None));
        }
        // Firmware may leave the ID register unprogrammed.
        assert_eq!(
            validate_ioapic_identity(0, 25),
            Ok(Some(IoApicIdMismatch {
                register_id: 0,
                madt_id: 25,
            }))
        );
        // A floating bus is refused even when the MADT ID byte is also 0xFF.
        for id in [0u8, 25, 0xFF] {
            assert_eq!(
                validate_ioapic_identity(u32::MAX, id),
                Err(IoApicValidationError::FloatingIdRegister)
            );
        }
    }

    #[test]
    fn two_ioapics_with_ids_25_and_26_are_accepted_and_routable() {
        use crate::acpi::parse_madt_bytes;
        extern crate std;
        use std::vec::Vec;

        let mut madt = Vec::from([0u8; 44]);
        madt[0..4].copy_from_slice(b"APIC");
        madt[36..40].copy_from_slice(&0xFEE0_0000u32.to_le_bytes());
        madt.extend_from_slice(&[0, 8, 0, 0, 1, 0, 0, 0]);
        for (id, base, gsi) in [(25u8, 0xFEC0_0000u32, 0u32), (26, 0xFEC0_1000, 24)] {
            madt.extend_from_slice(&[1, 12, id, 0]);
            madt.extend_from_slice(&base.to_le_bytes());
            madt.extend_from_slice(&gsi.to_le_bytes());
        }
        madt.extend_from_slice(&[2, 10, 0, 0, 2, 0, 0, 0, 0, 0]);
        let len = madt.len() as u32;
        madt[4..8].copy_from_slice(&len.to_le_bytes());
        let sum: u8 = madt.iter().fold(0u8, |a, &b| a.wrapping_add(b));
        madt[9] = 0u8.wrapping_sub(sum);
        let topo = parse_madt_bytes(&madt, 40).unwrap();

        let (_, max_entry) = decode_ioapic_version(0x0017_0021).unwrap();
        let ranges: Vec<GsiRange> = topo
            .io_apics()
            .iter()
            .map(|io| {
                let raw_id = u32::from(io.io_apic_id) << 24;
                assert_eq!(validate_ioapic_identity(raw_id, io.io_apic_id), Ok(None));
                GsiRange {
                    start: io.gsi_base,
                    end: io.gsi_base + max_entry,
                }
            })
            .collect();
        assert_eq!(ranges.len(), 2);
        assert_eq!(validate_gsi_ranges(&ranges), Ok(()));
        assert_eq!(
            resolve_isa_irq_route(&topo, &ranges, 0, true),
            Ok((0, 2, Polarity::ActiveHigh, TriggerMode::Edge))
        );
    }

    #[test]
    fn ioapic_version_gsi_override_and_destination_validation_reject_hazards() {
        use crate::acpi::parse_madt_bytes;
        extern crate std;
        use std::vec::Vec;

        // Floating MMIO `0xFFFF_FFFF` and `0` must fail closed, never wrap 8-bit IOREGSEL!
        assert_eq!(
            decode_ioapic_version(0xFFFF_FFFF),
            Err(IoApicValidationError::InvalidVersionOrCapacity)
        );
        assert_eq!(
            decode_ioapic_version(0),
            Err(IoApicValidationError::InvalidVersionOrCapacity)
        );
        assert_eq!(
            decode_ioapic_version(0x0078_0020), // max_entry = 120 -> 0x10 + 241 = 0x101 > 0xFF
            Err(IoApicValidationError::InvalidVersionOrCapacity)
        );
        assert_eq!(decode_ioapic_version(0x0017_0020), Ok((0x20, 23)));
        assert_eq!(validate_ioapic_identity(0x0300_8000, 3), Ok(None));
        assert_eq!(
            validate_ioapic_identity(0x0300_8000, 4),
            Ok(Some(IoApicIdMismatch {
                register_id: 3,
                madt_id: 4,
            }))
        );
        let route = (u32::from(IOAPIC_ROUTED_VECTOR), 0x0300_0000);
        assert!(ioapic_route_matches(route, (route.0 | (1 << 12), route.1)));
        assert!(!ioapic_route_matches(route, (route.0 | (1 << 11), route.1)));
        assert_eq!(decode_lapic_version(0x0005_0014), Ok((0x14, 5)));
        assert_eq!(
            decode_lapic_version(0x0002_0014),
            Err(ApicValidationError::MissingRequiredLocalApicRegisters)
        );

        // Overlapping vs adjacent GSI ranges.
        assert_eq!(
            validate_gsi_ranges(&[
                GsiRange { start: 0, end: 23 },
                GsiRange { start: 23, end: 47 },
            ]),
            Err(IoApicValidationError::OverlappingGsiRanges)
        );
        assert_eq!(
            validate_gsi_ranges(&[
                GsiRange { start: 0, end: 23 },
                GsiRange { start: 24, end: 47 },
            ]),
            Ok(())
        );

        // Build a synthetic MADT with BSP x2APIC ID 0x102 and IRQ0 -> GSI 2 + IRQ9 -> GSI 9 (Level).
        let mut madt = Vec::from([0u8; 44]);
        madt[0..4].copy_from_slice(b"APIC");
        madt[36..40].copy_from_slice(&0xFEE0_0000u32.to_le_bytes());
        // Type 0: CPU0 APIC ID 0
        madt.extend_from_slice(&[0, 8, 0, 0, 1, 0, 0, 0]);
        // Type 0: online-capable CPU2 is not boot-enabled.
        madt.extend_from_slice(&[0, 8, 2, 2, 2, 0, 0, 0]);
        // Type 9: CPU1 x2APIC ID 0x102 (258)
        let mut t9 = [0u8; 16];
        t9[0] = 9;
        t9[1] = 16;
        t9[4..8].copy_from_slice(&0x0000_0102u32.to_le_bytes());
        t9[8..12].copy_from_slice(&1u32.to_le_bytes());
        t9[12..16].copy_from_slice(&1u32.to_le_bytes());
        madt.extend_from_slice(&t9);
        // Type 1: I/O APIC @ 0xFEC0_0000, GSI 0
        let mut io = [0u8; 12];
        io[0] = 1;
        io[1] = 12;
        io[4..8].copy_from_slice(&0xFEC0_0000u32.to_le_bytes());
        madt.extend_from_slice(&io);
        // Type 2: ISA IRQ0 -> GSI 2 (BusDefault = 0x0000)
        madt.extend_from_slice(&[2, 10, 0, 0, 2, 0, 0, 0, 0, 0]);
        // Type 2: ISA IRQ9 -> GSI 9 (ActiveHigh + Level = 0x000D)
        madt.extend_from_slice(&[2, 10, 0, 9, 9, 0, 0, 0, 0x0D, 0]);
        let len = madt.len() as u32;
        madt[4..8].copy_from_slice(&len.to_le_bytes());
        let sum: u8 = madt.iter().fold(0u8, |a, &b| a.wrapping_add(b));
        madt[9] = 0u8.wrapping_sub(sum);

        let topo = parse_madt_bytes(&madt, 40).unwrap();
        let ranges = [GsiRange { start: 0, end: 23 }];

        assert_eq!(validate_ioapic_destination(&topo, 0), Ok(0));
        assert_eq!(validate_bsp_identity(&topo, true, 0), Ok(()));
        assert!(
            topo.local_apics()
                .iter()
                .any(|cpu| cpu.apic_id == 2 && cpu.online_capable)
        );
        assert_eq!(
            validate_ioapic_destination(&topo, 2),
            Err(IoApicValidationError::DestinationNotInMadt)
        );
        assert_eq!(
            validate_bsp_identity(&topo, true, 2),
            Err(ApicValidationError::InvalidBootProcessorIdentity)
        );
        // Unlisted APIC ID 7 must be rejected.
        assert_eq!(
            validate_ioapic_destination(&topo, 7),
            Err(IoApicValidationError::DestinationNotInMadt)
        );
        // 32-bit x2APIC ID 0x102 must NOT silently truncate to 0x02!
        assert_eq!(
            validate_ioapic_destination(&topo, 0x102),
            Err(IoApicValidationError::DestinationOutOfPhysicalRange)
        );

        // IRQ0 BusDefault resolves to GSI 2, ActiveHigh, Edge; unrelated IRQ9 Level is allowed.
        assert_eq!(
            resolve_isa_irq_route(&topo, &ranges, 0, true),
            Ok((0, 2, Polarity::ActiveHigh, TriggerMode::Edge))
        );
        // Requesting edge-only timer routing on Level-triggered IRQ9 is rejected!
        assert_eq!(
            resolve_isa_irq_route(&topo, &ranges, 9, true),
            Err(IoApicValidationError::UnsupportedLevelTriggeredTimerOverride)
        );
        // Out-of-range override (if ranges only cover 0..7, IRQ9 -> GSI 9 fails even when routing IRQ0!).
        assert_eq!(
            resolve_isa_irq_route(&topo, &[GsiRange { start: 0, end: 7 }], 0, true),
            Err(IoApicValidationError::OverrideOutsideGsiRanges)
        );

        // Unused masked entry uses vector 0xFF rather than illegal vector 0x00.
        let (masked_lo, masked_hi) = encode_ioapic_masked_unused();
        assert_eq!(masked_lo & 0xFF, LAPIC_SPURIOUS_VECTOR as u32);
        assert_ne!(masked_lo & IOAPIC_REDIR_MASK, 0);
        assert_eq!(masked_hi, 0);
    }
}
