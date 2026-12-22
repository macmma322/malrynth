//! x86-64 Local APIC initialization, legacy 8259A PIC quarantine, hardware timer calibration,
//! lock-free monotonic clock, external-interrupt dispatch, and live timer + GPR self-test (M1D).
//!
//! Strictly confined to `core/kernel/src/arch/x86_64/` per [`docs/security/UNSAFE-RUST-POLICY.md`].

use crate::arch::x86_64::{
    CpuInterruptTimeInfo, cpuid, disable_interrupts, inb, outb, rdmsr, rdtsc_serialized, wrmsr,
};
use crate::println;
use core::arch::{asm, global_asm};
use core::mem::size_of;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use malrynth_kernel::acpi::MadtTopology;
use malrynth_kernel::exceptions::ExceptionFrame;
use malrynth_kernel::interrupts::{
    APIC_BASE_GLOBAL_ENABLE, ApicOperatingMode, ApicValidationError, IA32_APIC_BASE_MSR,
    InterruptDisposition, LAPIC_ERROR_VECTOR, LAPIC_REG_EOI, LAPIC_REG_ESR, LAPIC_REG_ID,
    LAPIC_REG_IRR_BASE, LAPIC_REG_ISR_BASE, LAPIC_REG_LVT_CMCI, LAPIC_REG_LVT_ERROR,
    LAPIC_REG_LVT_LINT0, LAPIC_REG_LVT_LINT1, LAPIC_REG_LVT_PMC, LAPIC_REG_LVT_THERMAL,
    LAPIC_REG_LVT_TIMER, LAPIC_REG_SVR, LAPIC_REG_TIMER_CURRENT_COUNT, LAPIC_REG_TIMER_DIVIDE,
    LAPIC_REG_TIMER_INIT_COUNT, LAPIC_REG_TPR, LAPIC_REG_VERSION, LAPIC_SPURIOUS_VECTOR,
    LAPIC_TIMER_VECTOR, LEGACY_PIC_VECTOR_BASE, LVT_MASKED, TIMER_DIVIDE_BY_16,
    decode_lapic_version, encode_lvt_timer, encode_svr, is_unexpected_irq_storm,
    lapic_isr_offset_and_mask, validate_apic_base_msr, validate_bsp_identity,
    xapic_offset_to_x2apic_msr,
};
use malrynth_kernel::time::{
    BootIrqPollBudget, CalibrationSource, MAX_PLAUSIBLE_LAPIC_TIMER_HZ, MAX_PLAUSIBLE_TSC_HZ,
    MIN_PLAUSIBLE_LAPIC_TIMER_HZ, MIN_PLAUSIBLE_TSC_HZ, MonotonicObservation, TimeCalibration,
    compute_periodic_initial_count, decode_cpuid_15h, median_and_spread_ppm,
    pit_window_ticks_to_hz, ticks_to_nanos_saturating,
};

// Legacy 8259A PIC ports.
const PIC1_CMD: u16 = 0x20;
const PIC1_DATA: u16 = 0x21;
const PIC2_CMD: u16 = 0xA0;
const PIC2_DATA: u16 = 0xA1;
const IO_DELAY_PORT: u16 = 0x80;

// 8254 PIT Channel 2 reference ports (speaker off, hardware OUT2 status bit 5).
const PIT_CH2_DATA: u16 = 0x42;
const PIT_MODE_CMD: u16 = 0x43;
const PIT_PORT_B: u16 = 0x61;
/// ~10.00015 ms window (`11,932 / 1,193,182` s).
const PIT_RELOAD_10MS: u16 = 11_932;
/// Bounded port-read and TSC-delta guards (~0.25–0.5s ceiling) so platforms without a working
/// 8254 PIT fail closed cleanly into `Uncalibrated` instead of stalling boot.
const MAX_PIT_POLLS: u32 = 2_000_000;
const MAX_PIT_TSC_CYCLES: u64 = 1_500_000_000;

/// Target periodic Local APIC timer validation rate (`200 Hz` = `5 ms` period, 5 ticks = `25 ms`).
const VALIDATION_TIMER_HZ: u32 = 200;
const REQUIRED_VALIDATION_TICKS: u64 = 5;

const IRQ_GPR_SENTINEL_BASE: u64 = 0xB17E_0000_0000_0000;

const MODE_UNINIT: u8 = 0;
const MODE_XAPIC_MMIO: u8 = 1;
const MODE_X2APIC_MSR: u8 = 2;

static LAPIC_MODE: AtomicU8 = AtomicU8::new(MODE_UNINIT);
static LAPIC_MMIO_VIRT: AtomicU64 = AtomicU64::new(0);

static CLOCK_READY: AtomicBool = AtomicBool::new(false);
static CLOCK_ANCHOR_TSC: AtomicU64 = AtomicU64::new(0);
static CLOCK_TSC_HZ: AtomicU64 = AtomicU64::new(0);
static CLOCK_LAST_TICKS: AtomicU64 = AtomicU64::new(0);
static CLOCK_LAST_NANOS: AtomicU64 = AtomicU64::new(0);

static TIMER_IRQ_TICKS: AtomicU64 = AtomicU64::new(0);
static IOAPIC_IRQ_TICKS: AtomicU64 = AtomicU64::new(0);
static SPURIOUS_IRQ_COUNT: AtomicU64 = AtomicU64::new(0);
static ERROR_IRQ_COUNT: AtomicU64 = AtomicU64::new(0);
static LAST_LAPIC_ESR: AtomicU32 = AtomicU32::new(0);
static LEGACY_PIC_IRQ_COUNT: AtomicU64 = AtomicU64::new(0);
static UNASSIGNED_IRQ_COUNT: AtomicU64 = AtomicU64::new(0);
static LOGGED_UNEXPECTED_IRQS: AtomicU32 = AtomicU32::new(0);
/// Unexpected interrupts since main context last opened an IRQ window.
static WINDOW_UNEXPECTED_IRQS: AtomicU32 = AtomicU32::new(0);

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct IrqGprSnapshot {
    post_regs: [u64; 15],
    pre_rsp: u64,
    post_rsp: u64,
}

const _: () = {
    assert!(size_of::<IrqGprSnapshot>() == 0x88);
};

// Loads 15 sentinel GPRs and opens a finite IRQ window. NOP consumes the one-instruction STI
// shadow; pending IRQs can be serviced with all sentinels live before CLI. This returns even
// without an IRQ so the caller can enforce a deadline, then records the GPRs and RSP.
global_asm!(
    r#"
    .section .text, "ax", @progbits
    .global malrynth_poll_irq_preserving_gprs
    .balign 16
malrynth_poll_irq_preserving_gprs:
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    push rdi

    mov [rdi + 0x78], rsp

    movabs rax, 0xB17E000000000001
    movabs rbx, 0xB17E000000000002
    movabs rcx, 0xB17E000000000003
    movabs rdx, 0xB17E000000000004
    movabs rsi, 0xB17E000000000005
    movabs rdi, 0xB17E000000000006
    movabs rbp, 0xB17E000000000007
    movabs r8,  0xB17E000000000008
    movabs r9,  0xB17E000000000009
    movabs r10, 0xB17E00000000000A
    movabs r11, 0xB17E00000000000B
    movabs r12, 0xB17E00000000000C
    movabs r13, 0xB17E00000000000D
    movabs r14, 0xB17E00000000000E
    movabs r15, 0xB17E00000000000F

    sti
    nop
    .rept 8
    pause
    .endr
    cli

    push rdi
    mov rdi, [rsp + 8]
    mov [rdi + 0x00], rax
    mov [rdi + 0x08], rbx
    mov [rdi + 0x10], rcx
    mov [rdi + 0x18], rdx
    mov [rdi + 0x20], rsi
    pop rax
    mov [rdi + 0x28], rax
    mov [rdi + 0x30], rbp
    mov [rdi + 0x38], r8
    mov [rdi + 0x40], r9
    mov [rdi + 0x48], r10
    mov [rdi + 0x50], r11
    mov [rdi + 0x58], r12
    mov [rdi + 0x60], r13
    mov [rdi + 0x68], r14
    mov [rdi + 0x70], r15
    mov [rdi + 0x80], rsp

    add rsp, 8
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbx
    pop rbp
    ret
    "#
);

unsafe extern "C" {
    fn malrynth_poll_irq_preserving_gprs(out: *mut IrqGprSnapshot);
}

/// Errors encountered during M1D Local APIC and monotonic-timer bring-up.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApicInitError {
    /// CPU lacks `RDTSC` (`CPUID.01H:EDX.TSC == 0`).
    CpuLacksTsc,
    /// `IA32_APIC_BASE` or `CPUID` APIC capability validation failed.
    Validation(ApicValidationError),
    /// Required `MmioUncached` virtual mapping for xAPIC was not prepared before `CR3` switch.
    MissingXApicMmioMapping,
    /// `SVR` software-enable bit failed hardware readback after initialization.
    SvrReadbackFailed,
    /// Neither CPUID (`0x15` / `0x40000010`) nor 8254 PIT Channel 2 yielded a bounded Local APIC
    /// timer rate, so M1D refuses to claim timer/GPR qualification without live IRQs.
    UncalibratedLocalApicTimer,
    /// Live periodic timer interrupt failed to fire, clobbered a GPR/`RSP`, left `ISR` set after
    /// `EOI`, triggered an APIC error, or failed monotonic clock progression.
    LiveTimerValidationFailed,
}

impl core::fmt::Display for ApicInitError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{self:?}")
    }
}

/// Summary of verified M1D Local APIC, calibration, and live timer execution.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InitializedLocalApicTime {
    /// Active APIC access mode (`XApicMmio` vs pre-enabled `X2ApicMsr`).
    pub mode: ApicOperatingMode,
    /// Virtual MMIO base (`0` when running in `X2ApicMsr`).
    pub mmio_virt: u64,
    /// Whether this CPU is the Bootstrap Processor (`IA32_APIC_BASE.BSP`).
    pub is_bsp: bool,
    /// Hardware Local APIC ID read from `LAPIC_REG_ID`.
    pub apic_id: u32,
    /// Hardware Local APIC version (`0x14` / `0x15` on modern Intel/QEMU).
    pub apic_version: u8,
    /// Maximum LVT entry index (`LAPIC_REG_VERSION[23:16]`).
    pub max_lvt_entry: u8,
    /// Whether `CPUID.80000007H:EDX[8]` advertises Invariant TSC.
    pub tsc_invariant: bool,
    /// Calibrated TSC and Local APIC timer rates (or `Uncalibrated`).
    pub calibration: TimeCalibration,
    /// Number of real hardware Local APIC timer interrupts delivered and acknowledged.
    pub delivered_timer_irqs: u64,
    /// Elapsed monotonic nanoseconds measured across the live timer window (`None` if uncalibrated).
    pub measured_window_nanos: Option<u64>,
    /// Expected nominal window duration in nanoseconds (`ticks * period`).
    pub expected_window_nanos: u64,
}

/// Probes `IA32_APIC_BASE` safely before `CR3` switches so `memory_boot` knows which 4 KiB
/// physical page (if any) to map as `MmioUncached` in the Explicit MMIO Window.
pub(crate) fn probe_xapic_mmio_phys(max_phys_bits: u8) -> Option<u64> {
    #[cfg(feature = "fault-test")]
    if option_env!("MALRYNTH_FAULT_CASE") == Some("synthetic-no-apic") {
        return None;
    }

    let cpu = crate::arch::x86_64::query_cpu_interrupt_time_info();
    if !cpu.apic_supported {
        return None;
    }
    // SAFETY: `cpu.apic_supported` (`CPUID.01H:EDX[9]`) confirmed `IA32_APIC_BASE` (`0x1B`) exists.
    let raw = unsafe { rdmsr(IA32_APIC_BASE_MSR) };
    match validate_apic_base_msr(raw, cpu.apic_supported, cpu.x2apic_supported, max_phys_bits) {
        Ok(valid) => match valid.mode {
            ApicOperatingMode::XApicMmio { phys_base } => Some(phys_base),
            ApicOperatingMode::X2ApicMsr => None,
        },
        Err(_) => None,
    }
}

/// Remaps the legacy dual-8259A PIC to vectors `0x20..=0x2F` (`32..=47`) and masks all 16 IRQ
/// lines (`0xFF`) so legacy ISA edges can never collide with CPU exceptions `0..31` once `IF = 1`.
unsafe fn quarantine_legacy_8259_pic() {
    let io_wait = || {
        // SAFETY: writing `0` to diagnostic port `0x80` provides a standard ~1 µs ISA bus settle.
        unsafe { outb(IO_DELAY_PORT, 0) };
    };
    // SAFETY: standard 8259A ICW1..ICW4 initialization + OCW1 full mask on PC-compatible ports.
    unsafe {
        outb(PIC1_CMD, 0x11);
        io_wait();
        outb(PIC2_CMD, 0x11);
        io_wait();
        outb(PIC1_DATA, LEGACY_PIC_VECTOR_BASE);
        io_wait();
        outb(PIC2_DATA, LEGACY_PIC_VECTOR_BASE + 8);
        io_wait();
        outb(PIC1_DATA, 0x04);
        io_wait();
        outb(PIC2_DATA, 0x02);
        io_wait();
        outb(PIC1_DATA, 0x01);
        io_wait();
        outb(PIC2_DATA, 0x01);
        io_wait();
        outb(PIC1_DATA, 0xFF);
        io_wait();
        outb(PIC2_DATA, 0xFF);
        io_wait();
    }
}

#[inline]
unsafe fn lapic_read(offset: u32) -> u32 {
    match LAPIC_MODE.load(Ordering::Acquire) {
        MODE_XAPIC_MMIO => {
            let virt = LAPIC_MMIO_VIRT.load(Ordering::Relaxed);
            // SAFETY: `virt` was mapped `MmioUncached` (`4 KiB`) in `memory_boot` and `offset`
            // is a 16-byte-aligned 32-bit xAPIC register offset `< 4096`.
            unsafe { ((virt + u64::from(offset)) as *const u32).read_volatile() }
        }
        MODE_X2APIC_MSR => {
            let msr = xapic_offset_to_x2apic_msr(offset).expect("invalid x2APIC offset");
            // SAFETY: CPU and `IA32_APIC_BASE.EXTD` confirmed x2APIC MSR availability.
            unsafe { rdmsr(msr) as u32 }
        }
        _ => 0,
    }
}

#[inline]
unsafe fn lapic_write(offset: u32, value: u32) {
    match LAPIC_MODE.load(Ordering::Acquire) {
        MODE_XAPIC_MMIO => {
            let virt = LAPIC_MMIO_VIRT.load(Ordering::Relaxed);
            // SAFETY: `virt` was mapped `MmioUncached` (`4 KiB`) in `memory_boot`; dummy read of
            // `LAPIC_REG_ID` serializes posted MMIO writes per Intel SDM Vol. 3A §10.4.1.
            unsafe {
                ((virt + u64::from(offset)) as *mut u32).write_volatile(value);
                let _ = ((virt + u64::from(LAPIC_REG_ID)) as *const u32).read_volatile();
            }
        }
        MODE_X2APIC_MSR => {
            let msr = xapic_offset_to_x2apic_msr(offset).expect("invalid x2APIC offset");
            // SAFETY: `WRMSR` in x2APIC mode (`EOI`, `TPR`, `SVR`, `LVT*`, `INIT_COUNT`, etc.).
            unsafe {
                wrmsr(msr, u64::from(value));
            }
        }
        _ => {}
    }
}

#[inline]
unsafe fn lapic_send_eoi() {
    // SAFETY: writing `0` to `LAPIC_REG_EOI` (`0x0B0` / `MSR 0x80B`) acknowledges the highest
    // priority in-service LAPIC interrupt.
    unsafe {
        lapic_write(LAPIC_REG_EOI, 0);
    }
}

#[inline]
unsafe fn lapic_is_in_service(vector: u8) -> bool {
    let (isr_off, mask) = lapic_isr_offset_and_mask(vector);
    // SAFETY: `isr_off` lies in `0x100..=0x170`.
    let word = unsafe { lapic_read(isr_off) };
    (word & mask) != 0
}

/// Acknowledges a vector without an assigned source only if the Local APIC really delivered it.
///
/// # Safety
///
/// Must be called from the external interrupt dispatcher for `vector`, with `RFLAGS.IF == 0`,
/// after the Local APIC access mode has been initialised (before that the `ISR` read is inert).
#[inline]
unsafe fn lapic_eoi_if_in_service(disposition: InterruptDisposition, vector: u8) {
    // SAFETY: caller is the interrupt dispatcher with `IF == 0`, so a set `ISR` bit for `vector`
    // belongs to the interrupt being handled and an `EOI` cannot retire an unrelated one.
    unsafe {
        if disposition.needs_lapic_eoi(lapic_is_in_service(vector)) {
            lapic_send_eoi();
        }
    }
}

/// Samples the lock-free monotonic clock (`None` before M1D clock initialization).
#[must_use]
pub fn monotonic_now() -> Option<MonotonicObservation> {
    if !CLOCK_READY.load(Ordering::Acquire) {
        return None;
    }
    // SAFETY: `CLOCK_READY` is published only after `CPUID.01H:EDX.TSC` was verified true.
    let raw_tsc = unsafe { rdtsc_serialized() };
    let anchor = CLOCK_ANCHOR_TSC.load(Ordering::Relaxed);
    let candidate_delta = raw_tsc.saturating_sub(anchor);
    let prev_ticks = CLOCK_LAST_TICKS.fetch_max(candidate_delta, Ordering::AcqRel);
    let monotonic_ticks = candidate_delta.max(prev_ticks);

    let tsc_hz = CLOCK_TSC_HZ.load(Ordering::Relaxed);
    let elapsed_nanos = if tsc_hz != 0 {
        let candidate_ns = ticks_to_nanos_saturating(monotonic_ticks, tsc_hz).unwrap_or(0);
        let prev_ns = CLOCK_LAST_NANOS.fetch_max(candidate_ns, Ordering::AcqRel);
        Some(candidate_ns.max(prev_ns))
    } else {
        None
    };

    Some(MonotonicObservation {
        delta_ticks: monotonic_ticks,
        elapsed_nanos,
    })
}

/// Halts with a diagnostic when unexpected interrupts keep firing within one IRQ window, because
/// main context then cannot reach its deadline check.
fn guard_unexpected_irq_storm(vector: u8) {
    let count = WINDOW_UNEXPECTED_IRQS
        .fetch_add(1, Ordering::Relaxed)
        .saturating_add(1);
    if is_unexpected_irq_storm(count) {
        println!(
            "FATAL: M1D interrupt storm: {count} unexpected interrupts in one IRQ window, last vector {vector:#04x}"
        );
        // The storm can only fire inside a finite IRQ window, where main context is not drawing,
        // so the one-shot fatal banner is free; without it a machine with no COM1 just freezes.
        crate::fatal_post_cr3_halt(
            "M1D INTERRUPT STORM",
            "UNEXPECTED INTERRUPTS KEEP FIRING - SEE SERIAL",
        );
    }
}

/// Central dispatcher for external interrupt vectors (`32..=255`) invoked from `.Lmalrynth_exc_common`
/// with `RFLAGS.IF == 0` and all 15 GPRs saved on the guarded kernel stack.
pub(crate) fn dispatch_external_interrupt(frame: &mut ExceptionFrame) {
    let vector = u8::try_from(frame.vector).unwrap_or(LAPIC_SPURIOUS_VECTOR);
    let disposition = InterruptDisposition::classify(vector);
    if disposition.counts_toward_storm() {
        guard_unexpected_irq_storm(vector);
    }
    match disposition {
        InterruptDisposition::LocalApicTimer => {
            TIMER_IRQ_TICKS.fetch_add(1, Ordering::AcqRel);
            let _ = monotonic_now();
            // SAFETY: Local APIC timer interrupt sets `ISR[0x30]`; `EOI` must precede `iretq`.
            unsafe { lapic_send_eoi() };
        }
        InterruptDisposition::IoApicRouted => {
            IOAPIC_IRQ_TICKS.fetch_add(1, Ordering::AcqRel);
            // SAFETY: vector 0x31 is a configured I/O APIC delivery and therefore sets a LAPIC
            // ISR bit which must be acknowledged before iretq.
            unsafe { lapic_send_eoi() };
        }
        InterruptDisposition::LocalApicError => {
            // SAFETY: Intel SDM §10.5.3 requires writing `0` to `ESR` before reading latched bits
            // in xAPIC mode (in x2APIC mode writing `0` clears/updates `ESR` cleanly as well).
            let esr = unsafe {
                lapic_write(LAPIC_REG_ESR, 0);
                lapic_read(LAPIC_REG_ESR)
            };
            LAST_LAPIC_ESR.store(esr, Ordering::Release);
            ERROR_IRQ_COUNT.fetch_add(1, Ordering::AcqRel);
            if LOGGED_UNEXPECTED_IRQS.fetch_add(1, Ordering::Relaxed) < 4 {
                println!("M1D warn: Local APIC error interrupt (ESR={esr:#010x})");
            }
            // SAFETY: `LVT_ERROR` sets `ISR[0xFE]`; `EOI` must precede `iretq`.
            unsafe { lapic_send_eoi() };
        }
        InterruptDisposition::LocalApicSpurious => {
            // Architectural rule (Intel SDM Vol. 3A §10.9): spurious interrupts do NOT set an `ISR`
            // bit and MUST NOT write `EOI`. A set bit means a real source used this vector.
            SPURIOUS_IRQ_COUNT.fetch_add(1, Ordering::AcqRel);
            // SAFETY: dispatcher context with `IF == 0`.
            unsafe { lapic_eoi_if_in_service(disposition, vector) };
        }
        InterruptDisposition::LegacyPicQuarantined {
            vector,
            irq_line,
            likely_spurious,
        } => {
            LEGACY_PIC_IRQ_COUNT.fetch_add(1, Ordering::AcqRel);
            // SAFETY: dispatcher context with `IF == 0`; 8259A deliveries leave the `ISR` bit clear.
            unsafe { lapic_eoi_if_in_service(disposition, vector) };
            if !likely_spurious && LOGGED_UNEXPECTED_IRQS.fetch_add(1, Ordering::Relaxed) < 4 {
                println!(
                    "M1D warn: quarantined legacy 8259A PIC vector {vector:#04x} (IRQ{irq_line})"
                );
            }
        }
        InterruptDisposition::UnassignedExternal(vec) => {
            UNASSIGNED_IRQ_COUNT.fetch_add(1, Ordering::AcqRel);
            // SAFETY: read `ISR` before deciding whether this vector came from the Local APIC so
            // software `INT n` or external glitches never corrupt an unrelated `ISR` priority slot.
            unsafe { lapic_eoi_if_in_service(disposition, vec) };
            if LOGGED_UNEXPECTED_IRQS.fetch_add(1, Ordering::Relaxed) < 4 {
                println!("M1D warn: unassigned external interrupt vector {vec:#04x}");
            }
        }
        InterruptDisposition::CpuException(_) => {}
    }
}

/// Returns the number of controlled I/O APIC routed interrupts observed since reset.
pub(crate) fn ioapic_irq_count() -> u64 {
    IOAPIC_IRQ_TICKS.load(Ordering::Acquire)
}

/// Resets the controlled I/O APIC routed interrupt counter for one acceptance run.
pub(crate) fn reset_ioapic_irq_count() {
    IOAPIC_IRQ_TICKS.store(0, Ordering::Release);
}

/// Returns the number of Local APIC error interrupts (`LVT_ERROR`) observed since reset/arm.
pub(crate) fn error_irq_count() -> u64 {
    ERROR_IRQ_COUNT.load(Ordering::Acquire)
}

/// Whether the Local APIC has accepted this vector but not completed it (IRR or ISR).
pub(crate) unsafe fn vector_outstanding(vector: u8) -> bool {
    let (isr_off, mask) = lapic_isr_offset_and_mask(vector);
    // SAFETY: the corresponding IRR offset is a valid register in the initialized LAPIC.
    unsafe {
        (lapic_read(isr_off + LAPIC_REG_IRR_BASE - LAPIC_REG_ISR_BASE) & mask) != 0
            || lapic_is_in_service(vector)
    }
}

/// Opens a finite IRQ window when the IDT and guarded stack are active and IF is clear.
pub(crate) unsafe fn poll_boot_irqs() {
    WINDOW_UNEXPECTED_IRQS.store(0, Ordering::Relaxed);
    // SAFETY: caller ensures interrupt dispatch is initialized; CLI restores IF == 0.
    unsafe { asm!("sti", "nop", ".rept 8", "pause", ".endr", "cli") };
}

/// Drains the masked boot source via normal dispatch without sending a blind EOI.
pub(crate) unsafe fn drain_boot_vector(vector: u8, mut sending: impl FnMut() -> bool) -> bool {
    let Some(start) = monotonic_now() else {
        return false;
    };
    let mut budget = BootIrqPollBudget::new(start);
    // SAFETY: callers own the disabled boot source and the guarded IDT is ready.
    while sending() || unsafe { vector_outstanding(vector) } {
        if monotonic_now().is_none_or(|now| budget.expired(now)) {
            return false;
        }
        // SAFETY: dispatch handles any accepted IRQ normally and IF returns clear.
        unsafe { poll_boot_irqs() };
    }
    true
}

/// Measures `(tsc_delta, lapic_delta)` over one `PIT_RELOAD_10MS` (`~10 ms`) window using 8254 PIT
/// Channel 2 (`port 0x61` speaker off, polling `OUT2` bit 5 with `IF == 0`).
unsafe fn measure_one_pit_window() -> Option<(u64, u64)> {
    // SAFETY: ports `0x61`, `0x43`, `0x42` are architectural PC 8254 Channel 2 timers; bit 1 of
    // `0x61` is cleared so the PC speaker never emits sound.
    unsafe {
        let port_b_initial = inb(PIT_PORT_B);
        if port_b_initial == 0xFF {
            return None;
        }
        // Preserve NMI control bits [3:2]; clear speaker enable (bit 1 = 0) and assert GATE2
        // (bit 0 = 1) FIRST per Intel 8254 Mode 0 semantics: in Mode 0, writing the reload MSB
        // while GATE2 == 1 loads the down-counter immediately and drives OUT2 low -> high at TC.
        let base_ctl = port_b_initial & 0x0C;
        outb(PIT_PORT_B, base_ctl | 0x01);

        // Prepare masked one-shot LAPIC down-counter (divide-by-16) before starting PIT countdown.
        lapic_write(LAPIC_REG_TIMER_DIVIDE, TIMER_DIVIDE_BY_16);
        lapic_write(
            LAPIC_REG_LVT_TIMER,
            encode_lvt_timer(LAPIC_TIMER_VECTOR, false, true).unwrap(),
        );

        // Ch2 (10b), lobyte/hibyte (11b), mode 0 interrupt-on-terminal-count (000b), binary (0b) = 0xB0.
        outb(PIT_MODE_CMD, 0xB0);
        outb(PIT_CH2_DATA, (PIT_RELOAD_10MS & 0xFF) as u8);
        outb(PIT_CH2_DATA, (PIT_RELOAD_10MS >> 8) as u8);

        let tsc_start = rdtsc_serialized();
        lapic_write(LAPIC_REG_TIMER_INIT_COUNT, u32::MAX);

        let mut polls = 0u32;
        while (inb(PIT_PORT_B) & 0x20) == 0 {
            polls += 1;
            if polls >= MAX_PIT_POLLS
                || (polls.is_multiple_of(1024)
                    && rdtsc_serialized().saturating_sub(tsc_start) > MAX_PIT_TSC_CYCLES)
            {
                lapic_write(LAPIC_REG_TIMER_INIT_COUNT, 0);
                outb(PIT_PORT_B, base_ctl);
                return None;
            }
            core::hint::spin_loop();
        }

        let lapic_rem = lapic_read(LAPIC_REG_TIMER_CURRENT_COUNT);
        let tsc_end = rdtsc_serialized();
        lapic_write(LAPIC_REG_TIMER_INIT_COUNT, 0);
        outb(PIT_PORT_B, base_ctl);

        let tsc_delta = tsc_end.saturating_sub(tsc_start);
        let lapic_delta = u64::from(u32::MAX - lapic_rem);
        if tsc_delta == 0 || lapic_delta == 0 {
            return None;
        }
        Some((tsc_delta, lapic_delta))
    }
}

unsafe fn calibrate_clocks(cpu: &CpuInterruptTimeInfo) -> TimeCalibration {
    // Hypervisor CPUID leaves are not a generic timing ABI. In the current VM profile use
    // the direct PIT comparison, not a guessed rate from a hypervisor leaf number.
    let arch_tsc = if !cpu.hypervisor_present
        && cpu.max_basic_leaf >= 0x15
        && crate::arch::x86_64::query_cpu_paging_info().vendor_str() == "GenuineIntel"
    {
        let (denom, numer, crystal_hz, _) = cpuid(0x15, 0);
        decode_cpuid_15h(denom, numer, crystal_hz)
    } else {
        None
    };

    // Run 3 consecutive ~10 ms 8254 PIT Channel 2 hardware reference windows (~30 ms total).
    // SAFETY: `IF == 0`, Local APIC is initialized with LVT Timer masked.
    let windows = unsafe {
        match (
            measure_one_pit_window(),
            measure_one_pit_window(),
            measure_one_pit_window(),
        ) {
            (Some(w0), Some(w1), Some(w2)) => Some((w0, w1, w2)),
            _ => None,
        }
    };

    if let Some(((t0, a0), (t1, a1), (t2, a2))) = windows {
        let (tsc_med_ticks, tsc_ppm) = median_and_spread_ppm(t0, t1, t2);
        let (apic_med_ticks, apic_ppm) = median_and_spread_ppm(a0, a1, a2);

        let pit_tsc_hz = pit_window_ticks_to_hz(tsc_med_ticks, PIT_RELOAD_10MS)
            .filter(|&hz| (MIN_PLAUSIBLE_TSC_HZ..=MAX_PLAUSIBLE_TSC_HZ).contains(&hz));
        let pit_apic_hz = pit_window_ticks_to_hz(apic_med_ticks, PIT_RELOAD_10MS).filter(|&hz| {
            (MIN_PLAUSIBLE_LAPIC_TIMER_HZ..=MAX_PLAUSIBLE_LAPIC_TIMER_HZ).contains(&hz)
        });

        if let Some((hz, crystal_lapic)) = arch_tsc {
            return TimeCalibration {
                source: CalibrationSource::Cpuid15hCrystal,
                lapic_source: if pit_apic_hz.is_some() {
                    CalibrationSource::PitChannel2
                } else if crystal_lapic.is_some() {
                    CalibrationSource::Cpuid15hCrystal
                } else {
                    CalibrationSource::Uncalibrated
                },
                tsc_hz: Some(hz),
                lapic_timer_hz: pit_apic_hz.or(crystal_lapic),
                spread_ppm: tsc_ppm.max(apic_ppm),
                enumerated_lapic_hz: crystal_lapic,
                pit_tsc_hz,
                pit_lapic_hz: pit_apic_hz,
            };
        }
        if pit_tsc_hz.is_some() {
            return TimeCalibration {
                source: CalibrationSource::PitChannel2,
                lapic_source: if pit_apic_hz.is_some() {
                    CalibrationSource::PitChannel2
                } else {
                    CalibrationSource::Uncalibrated
                },
                tsc_hz: pit_tsc_hz,
                lapic_timer_hz: pit_apic_hz,
                spread_ppm: tsc_ppm.max(apic_ppm),
                enumerated_lapic_hz: None,
                pit_tsc_hz,
                pit_lapic_hz: pit_apic_hz,
            };
        }
    }

    if let Some((hz, crystal_lapic)) = arch_tsc {
        return TimeCalibration {
            source: CalibrationSource::Cpuid15hCrystal,
            lapic_source: if crystal_lapic.is_some() {
                CalibrationSource::Cpuid15hCrystal
            } else {
                CalibrationSource::Uncalibrated
            },
            tsc_hz: Some(hz),
            lapic_timer_hz: crystal_lapic,
            spread_ppm: 0,
            enumerated_lapic_hz: crystal_lapic,
            pit_tsc_hz: None,
            pit_lapic_hz: None,
        };
    }

    TimeCalibration::UNCALIBRATED
}

#[inline]
unsafe fn mask_periodic_timer() {
    // SAFETY: caller holds single-core Local APIC ownership during M1D validation.
    unsafe {
        disable_interrupts();
        lapic_write(
            LAPIC_REG_LVT_TIMER,
            encode_lvt_timer(LAPIC_TIMER_VECTOR, false, true).unwrap(),
        );
        lapic_write(LAPIC_REG_TIMER_INIT_COUNT, 0);
    }
}

fn verify_gpr_snapshot(snap: &IrqGprSnapshot) -> bool {
    if snap.pre_rsp != snap.post_rsp {
        return false;
    }
    for (idx, &observed) in snap.post_regs.iter().enumerate() {
        let expected = IRQ_GPR_SENTINEL_BASE | ((idx as u64) + 1);
        if observed != expected {
            return false;
        }
    }
    true
}

/// Initializes the Local APIC, masks legacy 8259A PIC lines, calibrates the monotonic TSC clock
/// and Local APIC timer, and executes the live periodic timer + 15-GPR interrupt self-test.
///
/// # Safety
///
/// Must be called once on the bootstrap CPU *after* M1C has installed the 256-entry IDT and
/// guarded stacks, with `RFLAGS.IF == 0`, and with `xapic_mmio_virt` mapped `MmioUncached` (`4 KiB`)
/// whenever `IA32_APIC_BASE` operates in `XApicMmio` mode. Every I/O APIC redirection entry must
/// already be masked (`ioapic::mask_all_entries`), because this function opens IRQ windows.
pub unsafe fn initialize_and_verify(
    max_phys_bits: u8,
    xapic_mmio_virt: Option<u64>,
    topology: &MadtTopology,
) -> Result<InitializedLocalApicTime, ApicInitError> {
    #[allow(unused_mut)]
    let mut cpu = crate::arch::x86_64::query_cpu_interrupt_time_info();
    #[cfg(feature = "fault-test")]
    if option_env!("MALRYNTH_FAULT_CASE") == Some("synthetic-no-apic") {
        println!(
            "SYNTHETIC QUALIFICATION INJECTION: forcing CpuInterruptTimeInfo.apic_supported=false (not real APIC-disabled hardware)"
        );
        cpu.apic_supported = false;
    }

    if !cpu.tsc_supported {
        return Err(ApicInitError::CpuLacksTsc);
    }
    if !cpu.apic_supported {
        return Err(ApicInitError::Validation(
            ApicValidationError::CpuLacksLocalApic,
        ));
    }

    // SAFETY: `cpu.apic_supported` confirmed `IA32_APIC_BASE` (`0x1B`) is implemented.
    let mut raw_base = unsafe { rdmsr(IA32_APIC_BASE_MSR) };
    let validated = validate_apic_base_msr(
        raw_base,
        cpu.apic_supported,
        cpu.x2apic_supported,
        max_phys_bits,
    )
    .map_err(ApicInitError::Validation)?;

    if !validated.is_bsp {
        return Err(ApicInitError::Validation(
            ApicValidationError::InvalidBootProcessorIdentity,
        ));
    }
    if let ApicOperatingMode::XApicMmio { phys_base } = validated.mode {
        if topology.local_apic_phys != phys_base {
            return Err(ApicInitError::Validation(
                ApicValidationError::MadtLocalApicBaseMismatch,
            ));
        }
        if xapic_mmio_virt.is_none() {
            return Err(ApicInitError::MissingXApicMmioMapping);
        }
    }

    if !validated.was_globally_enabled {
        raw_base |= APIC_BASE_GLOBAL_ENABLE;
        // SAFETY: setting bit 11 (`EN`) while preserving the validated physical base enables the
        // Local APIC before touching its MMIO registers.
        unsafe { wrmsr(IA32_APIC_BASE_MSR, raw_base) };
    }

    let mmio_virt = match validated.mode {
        ApicOperatingMode::XApicMmio { .. } => {
            let virt = xapic_mmio_virt.ok_or(ApicInitError::MissingXApicMmioMapping)?;
            LAPIC_MMIO_VIRT.store(virt, Ordering::Relaxed);
            LAPIC_MODE.store(MODE_XAPIC_MMIO, Ordering::Release);
            virt
        }
        ApicOperatingMode::X2ApicMsr => {
            LAPIC_MMIO_VIRT.store(0, Ordering::Relaxed);
            LAPIC_MODE.store(MODE_X2APIC_MSR, Ordering::Release);
            0
        }
    };

    // 1. Quarantine and mask legacy 8259A PIC (`0x20..=0x2F`, mask `0xFF`) BEFORE touching `IF`.
    // SAFETY: single-core boot with `IF == 0`.
    unsafe { quarantine_legacy_8259_pic() };

    // 2. Read version/ID, mask all LVT entries with valid >= 32 vectors (never illegal vector 0x00
    //    per Intel SDM Vol. 3A §10.5.2), clear TPR & ESR, and software-enable `SVR`.
    let unused_masked_lvt = LVT_MASKED | u32::from(LAPIC_SPURIOUS_VECTOR);
    let (apic_id, apic_version, max_lvt_entry) = unsafe {
        let raw_id = lapic_read(LAPIC_REG_ID);
        let id = match validated.mode {
            ApicOperatingMode::XApicMmio { .. } => raw_id >> 24,
            ApicOperatingMode::X2ApicMsr => raw_id,
        };
        let (ver, max_lvt) = decode_lapic_version(lapic_read(LAPIC_REG_VERSION))
            .map_err(ApicInitError::Validation)?;
        validate_bsp_identity(topology, validated.is_bsp, id).map_err(ApicInitError::Validation)?;
        // Do not guess which firmware interrupt to acknowledge with an unqualified EOI.
        for offset in (0..0x80).step_by(0x10) {
            if lapic_read(LAPIC_REG_ISR_BASE + offset) != 0
                || lapic_read(LAPIC_REG_IRR_BASE + offset) != 0
            {
                return Err(ApicInitError::Validation(
                    ApicValidationError::OutstandingFirmwareInterrupts,
                ));
            }
        }

        lapic_write(
            LAPIC_REG_LVT_TIMER,
            LVT_MASKED | u32::from(LAPIC_TIMER_VECTOR),
        );
        lapic_write(LAPIC_REG_LVT_LINT0, unused_masked_lvt);
        lapic_write(LAPIC_REG_LVT_LINT1, unused_masked_lvt);
        lapic_write(
            LAPIC_REG_LVT_ERROR,
            LVT_MASKED | u32::from(LAPIC_ERROR_VECTOR),
        );
        if max_lvt >= 4 {
            lapic_write(LAPIC_REG_LVT_PMC, unused_masked_lvt);
        }
        if max_lvt >= 5 {
            lapic_write(LAPIC_REG_LVT_THERMAL, unused_masked_lvt);
        }
        if max_lvt >= 6 {
            lapic_write(LAPIC_REG_LVT_CMCI, unused_masked_lvt);
        }

        lapic_write(LAPIC_REG_TPR, 0);
        lapic_write(LAPIC_REG_ESR, 0);
        let _ = lapic_read(LAPIC_REG_ESR);

        let svr = encode_svr(LAPIC_SPURIOUS_VECTOR, true).unwrap();
        lapic_write(LAPIC_REG_SVR, svr);
        if (lapic_read(LAPIC_REG_SVR) & (1 << 8)) == 0 {
            return Err(ApicInitError::SvrReadbackFailed);
        }

        // Unmask LVT Error (`0xFE`); the initial firmware IRR and ISR were empty.
        lapic_write(LAPIC_REG_LVT_ERROR, u32::from(LAPIC_ERROR_VECTOR));

        (id, ver, max_lvt)
    };

    // 3. Calibrate TSC and Local APIC Timer deterministically with `IF == 0`.
    // SAFETY: `IF == 0` and Local APIC is active with LVT Timer masked.
    let calibration = unsafe { calibrate_clocks(&cpu) };

    // 4. Publish lock-free monotonic clock state anchored right after calibration.
    // SAFETY: `cpu.tsc_supported` was verified above.
    let anchor_tsc = unsafe { rdtsc_serialized() };
    CLOCK_ANCHOR_TSC.store(anchor_tsc, Ordering::Relaxed);
    CLOCK_TSC_HZ.store(calibration.tsc_hz.unwrap_or(0), Ordering::Relaxed);
    CLOCK_LAST_TICKS.store(0, Ordering::Relaxed);
    CLOCK_LAST_NANOS.store(0, Ordering::Relaxed);
    CLOCK_READY.store(true, Ordering::Release);

    // 5. Live periodic Local APIC timer delivery, EOI acknowledgement, 15-GPR preservation, and
    //    monotonicity validation. M1D refuses to report timer qualification without a calibrated
    //    Local APIC timer rate and real delivered interrupts.
    let lapic_hz = calibration
        .lapic_timer_hz
        .ok_or(ApicInitError::UncalibratedLocalApicTimer)?;
    let expected_window_nanos =
        (REQUIRED_VALIDATION_TICKS * 1_000_000_000) / u64::from(VALIDATION_TIMER_HZ);
    let init_count = compute_periodic_initial_count(lapic_hz, VALIDATION_TIMER_HZ)
        .ok_or(ApicInitError::LiveTimerValidationFailed)?;

    TIMER_IRQ_TICKS.store(0, Ordering::Release);
    ERROR_IRQ_COUNT.store(0, Ordering::Release);

    let obs_before = monotonic_now().ok_or(ApicInitError::LiveTimerValidationFailed)?;
    let mut prev_obs = obs_before;

    // SAFETY: the validation vector belongs to the initialized LAPIC; the source is masked.
    if unsafe { vector_outstanding(LAPIC_TIMER_VECTOR) } {
        return Err(ApicInitError::LiveTimerValidationFailed);
    }

    // Arm periodic timer on `LAPIC_TIMER_VECTOR` (`0x30`) while `IF == 0`.
    // SAFETY: IDT vector `0x30` is installed and `init_count > 0`.
    unsafe {
        lapic_write(LAPIC_REG_TIMER_DIVIDE, TIMER_DIVIDE_BY_16);
        lapic_write(
            LAPIC_REG_LVT_TIMER,
            encode_lvt_timer(LAPIC_TIMER_VECTOR, true, false).unwrap(),
        );
        lapic_write(LAPIC_REG_TIMER_INIT_COUNT, init_count);
    }

    let mut budget = BootIrqPollBudget::new(obs_before);
    let mut verified_timer_irqs = 0;
    while TIMER_IRQ_TICKS.load(Ordering::Acquire) < REQUIRED_VALIDATION_TICKS {
        if budget.expired(prev_obs) {
            break;
        }
        let ticks_before = TIMER_IRQ_TICKS.load(Ordering::Acquire);
        let mut snap = IrqGprSnapshot::default();
        WINDOW_UNEXPECTED_IRQS.store(0, Ordering::Relaxed);
        // SAFETY: IDT and guarded stacks are active. The assembly opens a finite IRQ window
        // with all 15 GPR sentinels live, snapshots GPRs and RSP, and returns with IF == 0.
        unsafe {
            malrynth_poll_irq_preserving_gprs(&raw mut snap);
        }
        if !verify_gpr_snapshot(&snap) {
            // SAFETY: stop periodic timer and restore `IF == 0` before returning error.
            unsafe { mask_periodic_timer() };
            return Err(ApicInitError::LiveTimerValidationFailed);
        }
        // IF is clear outside the assembly. Only count ticks that occurred while the
        // sentinel GPRs and saved RSP were live, never an empty observation window.
        let ticks_after = TIMER_IRQ_TICKS.load(Ordering::Acquire);
        verified_timer_irqs += ticks_after.saturating_sub(ticks_before);
        let Some(cur_obs) = monotonic_now() else {
            // SAFETY: stop periodic timer and restore `IF == 0` before returning error.
            unsafe { mask_periodic_timer() };
            return Err(ApicInitError::LiveTimerValidationFailed);
        };
        if cur_obs.delta_ticks < prev_obs.delta_ticks {
            // SAFETY: stop periodic timer and restore `IF == 0` before returning error.
            unsafe { mask_periodic_timer() };
            return Err(ApicInitError::LiveTimerValidationFailed);
        }
        if let (Some(prev_ns), Some(cur_ns)) = (prev_obs.elapsed_nanos, cur_obs.elapsed_nanos)
            && cur_ns < prev_ns
        {
            // SAFETY: stop periodic timer and restore `IF == 0` before returning error.
            unsafe { mask_periodic_timer() };
            return Err(ApicInitError::LiveTimerValidationFailed);
        }
        prev_obs = cur_obs;
    }

    // Snapshot evidence before draining any IRQ accepted just before the timer was masked.
    let delivered_timer_irqs = verified_timer_irqs;
    let obs_after = monotonic_now();
    // SAFETY: timer route and IDT are live, and interrupt delivery is stopped before drain.
    let drained = unsafe {
        mask_periodic_timer();
        drain_boot_vector(LAPIC_TIMER_VECTOR, || {
            (lapic_read(LAPIC_REG_LVT_TIMER) & (1 << 12)) != 0
        })
    };
    let obs_after = obs_after.ok_or(ApicInitError::LiveTimerValidationFailed)?;

    if !drained
        || delivered_timer_irqs < REQUIRED_VALIDATION_TICKS
        || ERROR_IRQ_COUNT.load(Ordering::Acquire) != 0
        || obs_after.delta_ticks <= obs_before.delta_ticks
    {
        return Err(ApicInitError::LiveTimerValidationFailed);
    }

    let mut measured_window_nanos = None;
    if let (Some(ns_start), Some(ns_end)) = (obs_before.elapsed_nanos, obs_after.elapsed_nanos) {
        if ns_end <= ns_start {
            return Err(ApicInitError::LiveTimerValidationFailed);
        }
        measured_window_nanos = Some(ns_end - ns_start);
    }

    Ok(InitializedLocalApicTime {
        mode: validated.mode,
        mmio_virt,
        is_bsp: validated.is_bsp,
        apic_id,
        apic_version,
        max_lvt_entry,
        tsc_invariant: cpu.tsc_invariant,
        calibration,
        delivered_timer_irqs,
        measured_window_nanos,
        expected_window_nanos,
    })
}
