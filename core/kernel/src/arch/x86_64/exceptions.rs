//! x86-64 GDT, TSS (`IST1`), 256-entry IDT installation, audited assembly entry stubs,
//! non-allocating exception diagnostics, and live M1C fault-injection routines.
//!
//! This module stays strictly inside `core/kernel/src/arch/x86_64/` per
//! [`docs/security/UNSAFE-RUST-POLICY.md`]. Pure descriptor bit encodings and `#PF` classification
//! live in [`malrynth_kernel::exceptions`] so they are host-tested independently.

use crate::arch::x86_64::{halt_forever, read_cr2};
use crate::{BUILD_IDENTITY, VERSION, println, try_render_fatal_banner};
use core::arch::{asm, global_asm};
use core::fmt::Write;
use core::mem::size_of;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use malrynth_kernel::exceptions::{
    DOUBLE_FAULT_IST_INDEX, ExceptionFrame, GlobalDescriptorTable, IDT_ENTRY_COUNT, IdtEntry,
    InterruptDescriptorTable, KERNEL_CODE_SELECTOR, KERNEL_DATA_SELECTOR, PageFaultClassification,
    TSS_SELECTOR, TaskStateSegment, exception_metadata, is_frame_pointer_on_mapped_stack,
    vector_has_hardware_error_code,
};
use malrynth_kernel::framebuffer::{FatalBannerInfo, LineBuf};
use malrynth_kernel::memory::{
    DOUBLE_FAULT_STACK_BASE, KERNEL_STACK_GUARD_SIZE, KERNEL_STACK_SIZE, KERNEL_STACK_WINDOW_BASE,
};

const BOOT_FAIL_MARKER: &str = "MALRYNTH_M0_BOOT_FAIL";
const MAX_EXCEPTION_BACKTRACE_FRAMES: usize = 16;
const MAX_FRAME_GAP: u64 = 64 * 1024;
const EXTERNAL_IRQ_VECTOR_COUNT: usize = IDT_ENTRY_COUNT - 32;
const IRQ_STUB_STRIDE: u64 = 16;

const BP_REG_BASE: u64 = 0xA11C_E000_0000_0000;

/// Packed 10-byte descriptor-table register operand (`LGDT` / `SGDT` / `LIDT` / `SIDT`).
#[repr(C, packed)]
#[derive(Clone, Copy, Debug)]
struct DescriptorTablePointer {
    limit: u16,
    base: u64,
}

const _: () = {
    assert!(size_of::<DescriptorTablePointer>() == 10);
};

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct BpSelfTestResult {
    post_regs: [u64; 15],
    pre_rsp: u64,
    post_rsp: u64,
    expected_rip: u64,
}

const _: () = {
    assert!(size_of::<BpSelfTestResult>() == 0x90);
};

/// 128-byte-aligned wrapper around the 104-byte packed [`TaskStateSegment`].
///
/// Intel SDM Vol. 3A §8.2.1 requires avoiding a 4 KiB page boundary within the first 104 bytes of
/// the TSS and recommends 16-byte base alignment. Because `4096 % 128 == 0` and `104 < 128`, any
/// 128-byte-aligned `AlignedTss` slot is both 16-byte aligned and structurally incapable of
/// crossing a 4 KiB page boundary.
#[repr(C, align(128))]
struct AlignedTss(TaskStateSegment);

// Permanent higher-half `.bss` descriptor storage. Never placed on a stack frame.
static mut TSS: AlignedTss = AlignedTss(TaskStateSegment::new());
static mut GDT: GlobalDescriptorTable = GlobalDescriptorTable::empty();
static mut IDT: InterruptDescriptorTable = InterruptDescriptorTable::new();

static BOOT_STACK_BASE_ATOM: AtomicU64 = AtomicU64::new(0);
static BOOT_STACK_TOP_ATOM: AtomicU64 = AtomicU64::new(0);
static IST1_STACK_TOP_ATOM: AtomicU64 = AtomicU64::new(0);

static BREAKPOINT_SELFTEST_ARMED: AtomicBool = AtomicBool::new(false);
static BREAKPOINT_HANDLER_OK: AtomicBool = AtomicBool::new(false);
static BREAKPOINT_SELFTEST_COUNT: AtomicU64 = AtomicU64::new(0);
static BREAKPOINT_OBSERVED_RIP: AtomicU64 = AtomicU64::new(0);

static EXCEPTION_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

// Audited x86-64 exception entry stubs (`0..32` architectural vectors + `unexpected` catch-all)
// plus the deterministic `#BP` register-preservation self-test trampoline.
//
// Hardware error-code rule (Intel SDM Vol. 3A §6.15 / Table 6-1):
// Vectors pushing a hardware error code: `8, 10, 11, 12, 13, 14, 17, 21, 29, 30`.
// All other vectors push a synthetic `0` error code so `ExceptionFrame` has a uniform 22-qword
// (`176`-byte) layout.
global_asm!(
    r#"
    .macro MALRYNTH_EXC_NOERR vec
    .global malrynth_exc_stub_\vec
    .balign 16
malrynth_exc_stub_\vec:
    push 0
    push \vec
    jmp .Lmalrynth_exc_common
    .endm

    .macro MALRYNTH_EXC_ERR vec
    .global malrynth_exc_stub_\vec
    .balign 16
malrynth_exc_stub_\vec:
    push \vec
    jmp .Lmalrynth_exc_common
    .endm

    .section .text, "ax", @progbits

    MALRYNTH_EXC_NOERR 0
    MALRYNTH_EXC_NOERR 1
    MALRYNTH_EXC_NOERR 2
    MALRYNTH_EXC_NOERR 3
    MALRYNTH_EXC_NOERR 4
    MALRYNTH_EXC_NOERR 5
    MALRYNTH_EXC_NOERR 6
    MALRYNTH_EXC_NOERR 7
    MALRYNTH_EXC_ERR   8
    MALRYNTH_EXC_NOERR 9
    MALRYNTH_EXC_ERR   10
    MALRYNTH_EXC_ERR   11
    MALRYNTH_EXC_ERR   12
    MALRYNTH_EXC_ERR   13
    MALRYNTH_EXC_ERR   14
    MALRYNTH_EXC_NOERR 15
    MALRYNTH_EXC_NOERR 16
    MALRYNTH_EXC_ERR   17
    MALRYNTH_EXC_NOERR 18
    MALRYNTH_EXC_NOERR 19
    MALRYNTH_EXC_NOERR 20
    MALRYNTH_EXC_ERR   21
    MALRYNTH_EXC_NOERR 22
    MALRYNTH_EXC_NOERR 23
    MALRYNTH_EXC_NOERR 24
    MALRYNTH_EXC_NOERR 25
    MALRYNTH_EXC_NOERR 26
    MALRYNTH_EXC_NOERR 27
    MALRYNTH_EXC_NOERR 28
    MALRYNTH_EXC_ERR   29
    MALRYNTH_EXC_ERR   30
    MALRYNTH_EXC_NOERR 31

    .altmacro
    .macro MALRYNTH_IRQ_STUB vec
    .balign 16
    push 0
    push \vec
    jmp .Lmalrynth_exc_common
    .endm

    .global malrynth_irq_stubs_base
    .balign 16
malrynth_irq_stubs_base:
    .set .Lmalrynth_irq_vec, 32
    .rept 224
        MALRYNTH_IRQ_STUB %.Lmalrynth_irq_vec
        .set .Lmalrynth_irq_vec, .Lmalrynth_irq_vec + 1
    .endr
    .balign 16
    .global malrynth_irq_stubs_end
malrynth_irq_stubs_end:
    .noaltmacro

    .balign 16
.Lmalrynth_exc_common:
    push rax
    push rbx
    push rcx
    push rdx
    push rsi
    push rdi
    push rbp
    push r8
    push r9
    push r10
    push r11
    push r12
    push r13
    push r14
    push r15

    mov rbp, rsp
    and rsp, -16
    cld
    mov rdi, rbp
    call malrynth_exception_dispatch
    mov rsp, rbp

    pop r15
    pop r14
    pop r13
    pop r12
    pop r11
    pop r10
    pop r9
    pop r8
    pop rbp
    pop rdi
    pop rsi
    pop rdx
    pop rcx
    pop rbx
    pop rax

    add rsp, 16
    iretq

    .global malrynth_bp_selftest_trampoline
    .balign 16
malrynth_bp_selftest_trampoline:
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    push rdi

    lea rax, [rip + .Lmalrynth_bp_after]
    mov [rdi + 0x88], rax
    mov [rdi + 0x78], rsp

    movabs rax, 0xA11CE00000000001
    movabs rbx, 0xA11CE00000000002
    movabs rcx, 0xA11CE00000000003
    movabs rdx, 0xA11CE00000000004
    movabs rsi, 0xA11CE00000000005
    movabs rdi, 0xA11CE00000000006
    movabs rbp, 0xA11CE00000000007
    movabs r8,  0xA11CE00000000008
    movabs r9,  0xA11CE00000000009
    movabs r10, 0xA11CE0000000000A
    movabs r11, 0xA11CE0000000000B
    movabs r12, 0xA11CE0000000000C
    movabs r13, 0xA11CE0000000000D
    movabs r14, 0xA11CE0000000000E
    movabs r15, 0xA11CE0000000000F

    int3
.Lmalrynth_bp_after:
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
    fn malrynth_exc_stub_0();
    fn malrynth_exc_stub_1();
    fn malrynth_exc_stub_2();
    fn malrynth_exc_stub_3();
    fn malrynth_exc_stub_4();
    fn malrynth_exc_stub_5();
    fn malrynth_exc_stub_6();
    fn malrynth_exc_stub_7();
    fn malrynth_exc_stub_8();
    fn malrynth_exc_stub_9();
    fn malrynth_exc_stub_10();
    fn malrynth_exc_stub_11();
    fn malrynth_exc_stub_12();
    fn malrynth_exc_stub_13();
    fn malrynth_exc_stub_14();
    fn malrynth_exc_stub_15();
    fn malrynth_exc_stub_16();
    fn malrynth_exc_stub_17();
    fn malrynth_exc_stub_18();
    fn malrynth_exc_stub_19();
    fn malrynth_exc_stub_20();
    fn malrynth_exc_stub_21();
    fn malrynth_exc_stub_22();
    fn malrynth_exc_stub_23();
    fn malrynth_exc_stub_24();
    fn malrynth_exc_stub_25();
    fn malrynth_exc_stub_26();
    fn malrynth_exc_stub_27();
    fn malrynth_exc_stub_28();
    fn malrynth_exc_stub_29();
    fn malrynth_exc_stub_30();
    fn malrynth_exc_stub_31();
    static malrynth_irq_stubs_base: u8;
    static malrynth_irq_stubs_end: u8;
    fn malrynth_bp_selftest_trampoline(out: *mut BpSelfTestResult);
}

/// Initialization error for the M1C descriptor and exception subsystem.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExceptionInitError {
    /// `IST1` double-fault stack top was zero or not 16-byte aligned.
    InvalidIstStackTop,
    /// An IDT gate failed validation (null handler or out-of-range IST index).
    InvalidIdtGate,
    /// Post-load `SGDT`/`SIDT`/`CS`/`TR` readback disagreed with installed descriptors.
    DescriptorReadbackMismatch,
    /// Live `#BP` (`int3` -> `iretq`) roundtrip self-check failed to preserve CPU state.
    BreakpointSelfTestFailed,
}

impl core::fmt::Display for ExceptionInitError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{self:?}")
    }
}

/// Snapshot of installed M1C descriptor addresses verified via hardware readback.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InstalledExceptionTables {
    /// Higher-half virtual base of the active GDT.
    pub gdt_base: u64,
    /// Higher-half virtual base of the active 64-bit TSS.
    pub tss_base: u64,
    /// Higher-half virtual base of the active 256-entry IDT.
    pub idt_base: u64,
    /// Dedicated guarded `IST1` stack top wired to Vector 8 (`#DF`).
    pub ist1_stack_top: u64,
}

fn stub_addresses() -> [u64; 32] {
    [
        malrynth_exc_stub_0 as *const () as usize as u64,
        malrynth_exc_stub_1 as *const () as usize as u64,
        malrynth_exc_stub_2 as *const () as usize as u64,
        malrynth_exc_stub_3 as *const () as usize as u64,
        malrynth_exc_stub_4 as *const () as usize as u64,
        malrynth_exc_stub_5 as *const () as usize as u64,
        malrynth_exc_stub_6 as *const () as usize as u64,
        malrynth_exc_stub_7 as *const () as usize as u64,
        malrynth_exc_stub_8 as *const () as usize as u64,
        malrynth_exc_stub_9 as *const () as usize as u64,
        malrynth_exc_stub_10 as *const () as usize as u64,
        malrynth_exc_stub_11 as *const () as usize as u64,
        malrynth_exc_stub_12 as *const () as usize as u64,
        malrynth_exc_stub_13 as *const () as usize as u64,
        malrynth_exc_stub_14 as *const () as usize as u64,
        malrynth_exc_stub_15 as *const () as usize as u64,
        malrynth_exc_stub_16 as *const () as usize as u64,
        malrynth_exc_stub_17 as *const () as usize as u64,
        malrynth_exc_stub_18 as *const () as usize as u64,
        malrynth_exc_stub_19 as *const () as usize as u64,
        malrynth_exc_stub_20 as *const () as usize as u64,
        malrynth_exc_stub_21 as *const () as usize as u64,
        malrynth_exc_stub_22 as *const () as usize as u64,
        malrynth_exc_stub_23 as *const () as usize as u64,
        malrynth_exc_stub_24 as *const () as usize as u64,
        malrynth_exc_stub_25 as *const () as usize as u64,
        malrynth_exc_stub_26 as *const () as usize as u64,
        malrynth_exc_stub_27 as *const () as usize as u64,
        malrynth_exc_stub_28 as *const () as usize as u64,
        malrynth_exc_stub_29 as *const () as usize as u64,
        malrynth_exc_stub_30 as *const () as usize as u64,
        malrynth_exc_stub_31 as *const () as usize as u64,
    ]
}

/// Installs the Malrynth-owned GDT, 64-bit TSS (`IST1` double-fault stack), segment selectors,
/// and 256-entry IDT, then verifies descriptor readback and live `#BP` (`int3` -> `iretq`)
/// register preservation.
///
/// # Safety
///
/// Must be called once on the bootstrap CPU after `CR3` has activated Malrynth-owned higher-half
/// page tables in which `boot_stack_top` (`64 KiB` stack) and `ist1_stack_top` (`16 KiB` guarded
/// double-fault stack) are mapped `RW-` + `NX`, with maskable interrupts disabled (`IF == 0`).
pub unsafe fn initialize_and_verify(
    boot_stack_top: u64,
    ist1_stack_top: u64,
) -> Result<InstalledExceptionTables, ExceptionInitError> {
    let boot_stack_base = KERNEL_STACK_WINDOW_BASE + KERNEL_STACK_GUARD_SIZE;
    if boot_stack_top != boot_stack_base + KERNEL_STACK_SIZE {
        return Err(ExceptionInitError::InvalidIstStackTop);
    }
    BOOT_STACK_BASE_ATOM.store(boot_stack_base, Ordering::Relaxed);
    BOOT_STACK_TOP_ATOM.store(boot_stack_top, Ordering::Relaxed);
    IST1_STACK_TOP_ATOM.store(ist1_stack_top, Ordering::Relaxed);

    let (gdt_base, tss_base, idt_base) = {
        let tss_ptr = (&raw mut TSS).cast::<TaskStateSegment>();
        let gdt_ptr = &raw mut GDT;
        let idt_ptr = &raw mut IDT;

        // SAFETY: single-core initialization before `LGDT`/`LTR`/`LIDT`; static `.bss` storage
        // outlives all execution (`'static`) and has no other aliases.
        unsafe {
            let mut tss = TaskStateSegment::new();
            tss.privilege_stacks[0] = boot_stack_top;
            if !tss.set_ist(DOUBLE_FAULT_IST_INDEX, ist1_stack_top) {
                return Err(ExceptionInitError::InvalidIstStackTop);
            }
            tss_ptr.write(tss);

            let tss_addr = tss_ptr as u64;
            if !tss_addr.is_multiple_of(16)
                || (tss_addr & !0xFFF)
                    != ((tss_addr + (size_of::<TaskStateSegment>() as u64 - 1)) & !0xFFF)
            {
                return Err(ExceptionInitError::DescriptorReadbackMismatch);
            }
            gdt_ptr.write(GlobalDescriptorTable::with_tss(tss_addr));

            let mut idt = InterruptDescriptorTable::new();
            let stubs = stub_addresses();
            assert_eq!(
                stubs.len(),
                malrynth_kernel::exceptions::EXCEPTION_VECTOR_COUNT
            );
            for (vec, &handler) in stubs.iter().enumerate() {
                let ist = if vec == 8 { DOUBLE_FAULT_IST_INDEX } else { 0 };
                let Some(gate) = IdtEntry::interrupt_gate(handler, KERNEL_CODE_SELECTOR, ist)
                else {
                    return Err(ExceptionInitError::InvalidIdtGate);
                };
                if malrynth_kernel::exceptions::exception_metadata(vec as u8).has_error_code
                    != vector_has_hardware_error_code(vec as u8)
                {
                    return Err(ExceptionInitError::InvalidIdtGate);
                }
                idt.entries[vec] = gate;
            }
            let irq_base = (&raw const malrynth_irq_stubs_base) as u64;
            let irq_end = (&raw const malrynth_irq_stubs_end) as u64;
            if irq_end.saturating_sub(irq_base)
                != (EXTERNAL_IRQ_VECTOR_COUNT as u64) * IRQ_STUB_STRIDE
            {
                return Err(ExceptionInitError::InvalidIdtGate);
            }
            for idx in 0..EXTERNAL_IRQ_VECTOR_COUNT {
                let handler = irq_base + (idx as u64) * IRQ_STUB_STRIDE;
                let Some(gate) = IdtEntry::interrupt_gate(handler, KERNEL_CODE_SELECTOR, 0) else {
                    return Err(ExceptionInitError::InvalidIdtGate);
                };
                idt.entries[32 + idx] = gate;
            }
            idt_ptr.write(idt);

            (gdt_ptr as u64, tss_addr, idt_ptr as u64)
        }
    };

    let gdtr = DescriptorTablePointer {
        limit: (size_of::<GlobalDescriptorTable>() - 1) as u16,
        base: gdt_base,
    };
    let idtr = DescriptorTablePointer {
        limit: (size_of::<InterruptDescriptorTable>() - 1) as u16,
        base: idt_base,
    };

    // SAFETY: `gdtr` points to the initialized `'static` higher-half `GDT` (`null`, `code64`,
    // `data`, 16-byte `tss`).
    unsafe {
        asm!(
            "lgdt [{gdtr}]",
            gdtr = in(reg) &gdtr,
        );
    }
    // SAFETY: `0x08` (`KERNEL_CODE_SELECTOR`) is the valid 64-bit ring-0 code descriptor just
    // loaded via `lgdt`; `retfq` reloads `CS` cleanly onto the next instruction (`2:`).
    unsafe {
        asm!(
            "push 0x08",
            "lea rax, [rip + 2f]",
            "push rax",
            "retfq",
            "2:",
            out("rax") _,
        );
    }
    // SAFETY: `0x10` (`KERNEL_DATA_SELECTOR`) is the valid ring-0 writable data/stack descriptor
    // just loaded via `lgdt`.
    unsafe {
        asm!(
            "mov ax, 0x10",
            "mov ds, ax",
            "mov es, ax",
            "mov ss, ax",
            "mov fs, ax",
            "mov gs, ax",
            out("rax") _,
        );
    }
    // SAFETY: `0x18` (`TSS_SELECTOR`) points to the 104-byte available 64-bit `TSS` in `GDT[3..=4]`
    // with `IST1` initialized to the mapped guarded double-fault stack top.
    unsafe {
        asm!(
            "mov ax, 0x18",
            "ltr ax",
            out("rax") _,
        );
    }
    // SAFETY: `idtr` points to the initialized `'static` 256-entry `IDT` with valid ring-0
    // interrupt gates targeting our audited `.text` assembly stubs.
    unsafe {
        asm!(
            "lidt [{idtr}]",
            idtr = in(reg) &idtr,
        );
    }

    // Verify CPU descriptor registers (`SGDT`, `SIDT`, `CS`, `SS`, `STR`) match our tables.
    let mut read_gdtr = DescriptorTablePointer { limit: 0, base: 0 };
    let mut read_idtr = DescriptorTablePointer { limit: 0, base: 0 };
    let (active_cs, active_ss, active_tr): (u16, u16, u16);
    // SAFETY: `sgdt`, `sidt`, segment reads, and `str` are read-only queries at CPL 0.
    unsafe {
        asm!(
            "sgdt [{gdtr_out}]",
            "sidt [{idtr_out}]",
            "mov {cs_out:x}, cs",
            "mov {ss_out:x}, ss",
            "str {tr_out:x}",
            gdtr_out = in(reg) &mut read_gdtr,
            idtr_out = in(reg) &mut read_idtr,
            cs_out = out(reg) active_cs,
            ss_out = out(reg) active_ss,
            tr_out = out(reg) active_tr,
            options(nostack, preserves_flags),
        );
    }
    let gdtr_base = read_gdtr.base;
    let gdtr_limit = read_gdtr.limit;
    let idtr_base = read_idtr.base;
    let idtr_limit = read_idtr.limit;
    if gdtr_base != gdt_base
        || gdtr_limit != (size_of::<GlobalDescriptorTable>() - 1) as u16
        || idtr_base != idt_base
        || idtr_limit != (size_of::<InterruptDescriptorTable>() - 1) as u16
        || active_cs != KERNEL_CODE_SELECTOR
        || active_ss != KERNEL_DATA_SELECTOR
        || active_tr != TSS_SELECTOR
    {
        return Err(ExceptionInitError::DescriptorReadbackMismatch);
    }

    verify_breakpoint_roundtrip()?;

    Ok(InstalledExceptionTables {
        gdt_base,
        tss_base,
        idt_base,
        ist1_stack_top,
    })
}

fn verify_breakpoint_roundtrip() -> Result<(), ExceptionInitError> {
    let mut result = BpSelfTestResult::default();
    BREAKPOINT_HANDLER_OK.store(false, Ordering::Relaxed);
    BREAKPOINT_SELFTEST_COUNT.store(0, Ordering::Relaxed);
    BREAKPOINT_OBSERVED_RIP.store(0, Ordering::Relaxed);
    BREAKPOINT_SELFTEST_ARMED.store(true, Ordering::Release);

    // SAFETY: `IDT` is installed, Vector 3 (`#BP`) points to `malrynth_exc_stub_3`, and
    // `malrynth_bp_selftest_trampoline` preserves all SysV callee-saved registers.
    unsafe {
        malrynth_bp_selftest_trampoline(&raw mut result);
    }

    if BREAKPOINT_SELFTEST_ARMED.load(Ordering::Acquire)
        || !BREAKPOINT_HANDLER_OK.load(Ordering::Acquire)
        || BREAKPOINT_SELFTEST_COUNT.load(Ordering::Acquire) != 1
        || BREAKPOINT_OBSERVED_RIP.load(Ordering::Acquire) != result.expected_rip
        || result.pre_rsp != result.post_rsp
    {
        return Err(ExceptionInitError::BreakpointSelfTestFailed);
    }

    for (idx, &observed) in result.post_regs.iter().enumerate() {
        let expected = BP_REG_BASE | ((idx as u64) + 1);
        if observed != expected {
            return Err(ExceptionInitError::BreakpointSelfTestFailed);
        }
    }

    Ok(())
}

fn check_bp_selftest_frame(frame: &ExceptionFrame) -> bool {
    let expected = [
        frame.rax == (BP_REG_BASE | 0x01),
        frame.rbx == (BP_REG_BASE | 0x02),
        frame.rcx == (BP_REG_BASE | 0x03),
        frame.rdx == (BP_REG_BASE | 0x04),
        frame.rsi == (BP_REG_BASE | 0x05),
        frame.rdi == (BP_REG_BASE | 0x06),
        frame.rbp == (BP_REG_BASE | 0x07),
        frame.r8 == (BP_REG_BASE | 0x08),
        frame.r9 == (BP_REG_BASE | 0x09),
        frame.r10 == (BP_REG_BASE | 0x0A),
        frame.r11 == (BP_REG_BASE | 0x0B),
        frame.r12 == (BP_REG_BASE | 0x0C),
        frame.r13 == (BP_REG_BASE | 0x0D),
        frame.r14 == (BP_REG_BASE | 0x0E),
        frame.r15 == (BP_REG_BASE | 0x0F),
        frame.error_code == 0,
        frame.cs == u64::from(KERNEL_CODE_SELECTOR),
        frame.ss == u64::from(KERNEL_DATA_SELECTOR),
    ];
    expected.into_iter().all(|ok| ok)
}

/// Central Rust exception dispatcher invoked by `.Lmalrynth_exc_common`.
///
/// Only an explicitly armed one-shot `#BP` (`int3`, Vector 3) self-test returns cleanly via
/// `iretq`; every unhandled or unexpected exception logs allocation-free, lock-free diagnostics,
/// renders a one-shot fatal framebuffer banner if active, emits `MALRYNTH_M0_BOOT_FAIL`, and
/// halts permanently.
#[unsafe(no_mangle)]
extern "sysv64" fn malrynth_exception_dispatch(frame: &mut ExceptionFrame) {
    if frame.vector >= 32 {
        crate::arch::x86_64::apic::dispatch_external_interrupt(frame);
        return;
    }

    if frame.vector == 3
        && BREAKPOINT_SELFTEST_ARMED.swap(false, Ordering::AcqRel)
        && check_bp_selftest_frame(frame)
    {
        BREAKPOINT_OBSERVED_RIP.store(frame.rip, Ordering::Release);
        BREAKPOINT_SELFTEST_COUNT.fetch_add(1, Ordering::AcqRel);
        BREAKPOINT_HANDLER_OK.store(true, Ordering::Release);
        return;
    }

    // Reentrancy guard: if a secondary fault ever occurs inside diagnostic output itself, emit
    // minimal fixed text and halt immediately rather than recursing.
    if EXCEPTION_IN_PROGRESS.swap(true, Ordering::AcqRel) {
        println!();
        println!("EXCEPTION FAULT (NESTED)");
        println!("{BOOT_FAIL_MARKER}");
        halt_forever();
    }

    let cr2 = read_cr2();
    let handler_rsp: u64;
    // SAFETY: reading RSP has no side effects.
    unsafe {
        asm!("mov {}, rsp", out(reg) handler_rsp, options(nomem, nostack, preserves_flags));
    }

    let vector_u8 = u8::try_from(frame.vector).unwrap_or(0xFF);
    let meta = exception_metadata(vector_u8);

    println!();
    println!("EXCEPTION FAULT");
    println!(
        "  vector: {} ({} - {})",
        meta.vector, meta.mnemonic, meta.name
    );
    println!("  build: {VERSION} ({BUILD_IDENTITY})");
    println!("  error_code: {:#018x}", frame.error_code);
    println!(
        "  rip: {:#018x}  cs: {:#06x}  rflags: {:#018x}",
        frame.rip, frame.cs, frame.rflags
    );
    println!(
        "  rsp: {:#018x}  ss: {:#06x}  handler_rsp: {:#018x}",
        frame.rsp, frame.ss, handler_rsp
    );

    if meta.vector == 14 {
        let pf = PageFaultClassification::decode(frame.error_code);
        println!("  cr2: {cr2:#018x}");
        println!(
            "  page_fault: cause={} access={} mode={} rsvd={}",
            pf.cause_str(),
            pf.access_str(),
            pf.mode_str(),
            pf.reserved_bit_violation
        );
    }

    println!(
        "  regs: rax={:#018x} rbx={:#018x} rcx={:#018x}",
        frame.rax, frame.rbx, frame.rcx
    );
    println!(
        "        rdx={:#018x} rsi={:#018x} rdi={:#018x}",
        frame.rdx, frame.rsi, frame.rdi
    );
    println!(
        "        rbp={:#018x} r8={:#018x}  r9={:#018x}",
        frame.rbp, frame.r8, frame.r9
    );
    println!(
        "        r10={:#018x} r11={:#018x} r12={:#018x}",
        frame.r10, frame.r11, frame.r12
    );
    println!(
        "        r13={:#018x} r14={:#018x} r15={:#018x}",
        frame.r13, frame.r14, frame.r15
    );

    print_bounded_exception_backtrace(frame.rbp);

    let mut detail_buf = LineBuf::<96>::new();
    if meta.vector == 14 {
        let _ = write!(
            detail_buf,
            "VEC 14 (#PF) ERR={:#x} RIP={:#018x} CR2={:#018x}",
            frame.error_code, frame.rip, cr2
        );
    } else {
        let _ = write!(
            detail_buf,
            "VEC {} ({}) ERR={:#x} RIP={:#018x}",
            meta.vector, meta.mnemonic, frame.error_code, frame.rip
        );
    }
    try_render_fatal_banner(FatalBannerInfo {
        title: "CPU EXCEPTION FAULT - SEE SERIAL CONSOLE",
        detail: detail_buf.as_str(),
    });

    println!("{BOOT_FAIL_MARKER}");
    halt_forever();
}

/// Returns whether `[rbp, rbp + 16)` lies on an active mapped kernel stack once M1C stack bounds
/// have been published (`None` before M1C initialization).
#[must_use]
pub(crate) fn check_post_vmem_frame_pointer(rbp: u64) -> Option<bool> {
    let boot_base = BOOT_STACK_BASE_ATOM.load(Ordering::Acquire);
    let boot_top = BOOT_STACK_TOP_ATOM.load(Ordering::Acquire);
    let ist1_top = IST1_STACK_TOP_ATOM.load(Ordering::Acquire);
    if boot_base == 0 || boot_top == 0 || ist1_top == 0 {
        return None;
    }
    Some(is_frame_pointer_on_mapped_stack(
        rbp,
        boot_base,
        boot_top,
        DOUBLE_FAULT_STACK_BASE,
        ist1_top,
    ))
}

/// Walks the saved `RBP` chain only while every frame pointer lies strictly inside a mapped
/// kernel stack (`boot_stack` or `IST1`), preventing a corrupted or guard-page `RBP` from
/// triggering a secondary page fault inside `#PF` or `#DF`.
fn print_bounded_exception_backtrace(initial_rbp: u64) {
    let boot_base = BOOT_STACK_BASE_ATOM.load(Ordering::Relaxed);
    let boot_top = BOOT_STACK_TOP_ATOM.load(Ordering::Relaxed);
    let ist1_top = IST1_STACK_TOP_ATOM.load(Ordering::Relaxed);

    if !is_frame_pointer_on_mapped_stack(
        initial_rbp,
        boot_base,
        boot_top,
        DOUBLE_FAULT_STACK_BASE,
        ist1_top,
    ) {
        println!("  backtrace: unavailable (saved rbp outside mapped kernel stacks)");
        return;
    }

    println!("  backtrace:");
    let mut rbp = initial_rbp;
    for index in 0..MAX_EXCEPTION_BACKTRACE_FRAMES {
        if !is_frame_pointer_on_mapped_stack(
            rbp,
            boot_base,
            boot_top,
            DOUBLE_FAULT_STACK_BASE,
            ist1_top,
        ) {
            println!("    ... stopped (frame pointer left mapped stack)");
            break;
        }
        // SAFETY: `is_frame_pointer_on_mapped_stack` proved `[rbp, rbp + 16)` is 8-byte aligned
        // and lies wholly within the mapped boot stack or mapped `IST1` stack.
        let (saved_rbp, return_addr) = unsafe {
            let ptr = rbp as *const u64;
            (ptr.read_volatile(), ptr.add(1).read_volatile())
        };
        if return_addr == 0 {
            break;
        }
        println!("    #{index}  {return_addr:#018x}");
        if saved_rbp == 0 {
            break;
        }
        if saved_rbp <= rbp || saved_rbp - rbp > MAX_FRAME_GAP {
            println!("    ... stopped (non-monotonic frame chain)");
            break;
        }
        rbp = saved_rbp;
    }
}

#[cfg(feature = "fault-test")]
static RO_FAULT_SENTINEL: u64 = 0x4D41_4C52_594E_5448;

/// Triggers a named M1C fault-injection case using explicit machine instructions so compiler
/// optimizations cannot elide or transform the hardware fault under test.
///
/// Supported cases (`MALRYNTH_FAULT_CASE` at compile time):
/// - `"unmapped"`: supervisor read from unmapped canonical higher-half address (`#PF`).
/// - `"guard-page"`: supervisor write into the lower guard page below the boot stack (`#PF`).
/// - `"ro-write"`: supervisor write into read-only `.rodata` (`CR0.WP = 1`, `#PF`).
/// - `"text-write"`: supervisor write into executable higher-half `.text` (`#PF`).
/// - `"exec-alias"`: supervisor write into `DIRECT_MAP_BASE + text_phys` proving no writable
///   direct-map alias of executable frames exists (`#PF`).
/// - `"nx-exec"`: instruction fetch from writable `NX` stack memory (`IA32_EFER.NXE = 1`, `#PF`).
/// - `"invalid-opcode"`: `ud2` instruction (`#UD`, Vector 6).
/// - `"divide-error"`: unsigned integer division by zero (`#DE`, Vector 0).
/// - `"general-protection"`: non-canonical memory access (`#GP`, Vector 13).
/// - `"double-fault"`: stack exhaustion across the boot stack lower guard page escalating `#PF`
///   delivery to `#DF` (Vector 8) on the dedicated guarded `IST1` stack without triple-faulting.
#[cfg(feature = "fault-test")]
#[inline(never)]
pub fn trigger_fault_case(case_name: &str, info: &malrynth_abi::BootInfo) -> ! {
    use malrynth_kernel::memory::DIRECT_MAP_BASE;

    println!("fault-test: injecting case '{case_name}'");

    match case_name {
        "unmapped" => {
            let unmapped_virt: u64 = 0xFFFF_F400_0000_1000;
            println!("fault-test: reading unmapped address {unmapped_virt:#018x}");
            // SAFETY: intentional M1C fault-injection test (`fault-test` feature only).
            unsafe {
                asm!(
                    "mov rax, qword ptr [{addr}]",
                    addr = in(reg) unmapped_virt,
                    out("rax") _,
                    options(nostack),
                );
            }
        }
        "guard-page" => {
            let guard_virt: u64 = KERNEL_STACK_WINDOW_BASE + KERNEL_STACK_GUARD_SIZE - 8;
            println!("fault-test: writing stack guard page at {guard_virt:#018x}");
            // SAFETY: intentional M1C fault-injection test (`fault-test` feature only).
            unsafe {
                asm!(
                    "mov qword ptr [{addr}], {val}",
                    addr = in(reg) guard_virt,
                    val = in(reg) 0xDEAD_BEEF_CAFE_BABEu64,
                    options(nostack),
                );
            }
        }
        "ro-write" => {
            let ro_virt = (&raw const RO_FAULT_SENTINEL) as u64;
            println!("fault-test: writing read-only .rodata at {ro_virt:#018x}");
            // SAFETY: intentional M1C fault-injection test (`fault-test` feature only).
            unsafe {
                asm!(
                    "mov qword ptr [{addr}], {val}",
                    addr = in(reg) ro_virt,
                    val = in(reg) 0u64,
                    options(nostack),
                );
            }
        }
        "text-write" => {
            let text_virt = trigger_fault_case as *const () as usize as u64;
            println!("fault-test: writing executable .text at {text_virt:#018x}");
            // SAFETY: intentional M1C fault-injection test (`fault-test` feature only).
            unsafe {
                asm!(
                    "mov byte ptr [{addr}], 0x90",
                    addr = in(reg) text_virt,
                    options(nostack),
                );
            }
        }
        "exec-alias" => {
            let text_virt = trigger_fault_case as *const () as usize as u64;
            let segment_count = usize::try_from(info.kernel_segment_count).unwrap_or(0);
            let text_phys = info.kernel_segments[..segment_count.min(info.kernel_segments.len())]
                .iter()
                .find(|segment| {
                    segment.flags & malrynth_abi::SEG_FLAG_EXEC != 0
                        && text_virt >= segment.virt_addr
                        && text_virt
                            .checked_sub(segment.virt_addr)
                            .and_then(|offset| offset.checked_add(segment.phys_addr))
                            .and_then(|phys| {
                                segment
                                    .phys_addr
                                    .checked_add(segment.mem_size)
                                    .map(|end| phys < end)
                            })
                            .unwrap_or(false)
                })
                .and_then(|segment| {
                    text_virt
                        .checked_sub(segment.virt_addr)
                        .and_then(|offset| segment.phys_addr.checked_add(offset))
                })
                .unwrap_or_else(|| {
                    println!("FATAL: fault-test executable mapping not found");
                    println!("{BOOT_FAIL_MARKER}");
                    halt_forever();
                });
            let alias_virt = DIRECT_MAP_BASE + text_phys;
            println!(
                "fault-test: writing direct-map alias {alias_virt:#018x} for text phys {text_phys:#018x}"
            );
            // SAFETY: intentional M1C fault-injection test (`fault-test` feature only).
            unsafe {
                asm!(
                    "mov qword ptr [{addr}], {val}",
                    addr = in(reg) alias_virt,
                    val = in(reg) 0u64,
                    options(nostack),
                );
            }
        }
        "nx-exec" => {
            let mut stack_code = [0u8; 16];
            let exec_virt = stack_code.as_mut_ptr() as u64;
            // SAFETY: `stack_code` is a live 16-byte local buffer on the mapped kernel stack;
            // writing `0xC3` (`ret`) ensures that if `NX` ever failed to fault, control would
            // return cleanly into the failure guard below rather than executing garbage.
            unsafe {
                core::ptr::write_volatile(stack_code.as_mut_ptr(), 0xC3);
            }
            println!("fault-test: fetching instruction from NX stack buffer {exec_virt:#018x}");
            // SAFETY: intentional M1C fault-injection test (`fault-test` feature only).
            unsafe {
                asm!(
                    "call {target}",
                    target = in(reg) exec_virt,
                );
            }
        }
        "invalid-opcode" => {
            println!("fault-test: executing ud2");
            // SAFETY: intentional M1C fault-injection test (`fault-test` feature only).
            unsafe {
                asm!("ud2", options(noreturn));
            }
        }
        "divide-error" => {
            println!("fault-test: executing unsigned divide by zero");
            // SAFETY: intentional M1C fault-injection test (`fault-test` feature only).
            unsafe {
                asm!(
                    "xor edx, edx",
                    "xor ecx, ecx",
                    "mov eax, 1",
                    "div ecx",
                    out("eax") _,
                    out("ecx") _,
                    out("edx") _,
                    options(nostack),
                );
            }
        }
        "general-protection" => {
            let non_canonical: u64 = 0x0000_8000_0000_0000;
            println!("fault-test: reading non-canonical address {non_canonical:#018x}");
            // SAFETY: intentional M1C fault-injection test (`fault-test` feature only).
            unsafe {
                asm!(
                    "mov rax, qword ptr [{addr}]",
                    addr = in(reg) non_canonical,
                    out("rax") _,
                    options(nostack),
                );
            }
        }
        "double-fault" => {
            let stack_bottom: u64 = KERNEL_STACK_WINDOW_BASE + KERNEL_STACK_GUARD_SIZE;
            println!(
                "fault-test: exhausting stack at boundary {stack_bottom:#018x} to escalate #PF -> #DF on IST1"
            );
            // SAFETY: intentional M1C fault-injection test (`fault-test` feature only); `push rax`
            // writes `stack_bottom - 8` (unmapped guard page) while `RSP == stack_bottom`, so `#PF`
            // frame delivery also faults in the guard page and escalates to `#DF` on `TSS.IST1`.
            unsafe {
                asm!(
                    "mov rsp, {bottom}",
                    "xor rbp, rbp",
                    "push rax",
                    "ud2",
                    bottom = in(reg) stack_bottom,
                    options(noreturn),
                );
            }
        }
        other => {
            println!("FATAL: unknown MALRYNTH_FAULT_CASE '{other}'");
            println!("{BOOT_FAIL_MARKER}");
            halt_forever();
        }
    }

    println!("FATAL: fault-test '{case_name}' unexpectedly survived without faulting!");
    println!("{BOOT_FAIL_MARKER}");
    halt_forever();
}
