//! Hardware-independent interrupt-vector policy, Local APIC register encodings, and
//! `IA32_APIC_BASE` validation for M1D.
//!
//! Keeps vector ownership, EOI rules, spurious-vector invariants, and APIC MSR decoding in safe,
//! host-tested Rust before `core/kernel/src/arch/x86_64/apic.rs` touches hardware registers.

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
    /// `IA32_APIC_BASE` physical base is zero or exceeds `1 << max_phys_bits`.
    InvalidMmioPhysicalBase,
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

    let phys_base = raw_msr & APIC_BASE_ADDR_MASK;
    let phys_limit = 1u64 << max_phys_bits;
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
    /// Local APIC spurious interrupt (`0xFF`, **never** send `EOI`).
    LocalApicSpurious,
    /// Unassigned external interrupt vector (`0x31..=0xFD`).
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
    /// (`true` for known LAPIC-delivered vectors `Timer` and `Error`, `false` for `Spurious`,
    /// `CpuException`, and `LegacyPicQuarantined`).
    #[must_use]
    pub const fn requires_unconditional_lapic_eoi(self) -> bool {
        matches!(self, Self::LocalApicTimer | Self::LocalApicError)
    }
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

/// Extracts `(version, max_lvt_entry)` from the raw 32-bit Local APIC Version Register.
#[must_use]
pub const fn decode_lapic_version(raw_version: u32) -> (u8, u8) {
    let version = (raw_version & 0xFF) as u8;
    let max_lvt = ((raw_version >> 16) & 0xFF) as u8;
    (version, max_lvt)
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
        // Address exceeding 36-bit MAXPHYADDR is rejected.
        assert_eq!(
            validate_apic_base_msr(0x0010_0000_0900, true, false, 36),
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
}
