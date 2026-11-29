//! x86-64 architecture support, physical-to-higher-half trampoline, and paging primitives.
//!
//! This module is one of the narrow, audited boundaries where `unsafe` is permitted by
//! [`docs/security/UNSAFE-RUST-POLICY.md`]. Everything here wraps raw CPU instructions,
//! control registers, or the early boot transition.

use core::arch::{asm, global_asm};

// Physical entry stub (`.text.boot`) + 9-page bootstrap table arena (`.bss.boot`).
// Entered under UEFI's identity map at KERNEL_PHYS_BASE (`0x1000_0000`) with `rdi = boot_info_phys`.
// Builds minimal 4-level bootstrap page tables (0..4 GiB identity via 2 MiB pages, and
// 0xFFFF_FFFF_8000_0000..+2 MiB -> `__kernel_phys_base` via 4 KiB pages), enables NXE + WP,
// loads CR3, and jumps to higher-half `kernel_main(boot_info_phys)`.
global_asm!(
    r#"
    .section .text.boot, "ax", @progbits
    .global _start
_start:
    cli
    cld
    mov r12, rdi

    /* Zero the 9 bootstrap page-table pages (36864 bytes = 4608 qwords). */
    lea rdi, [rip + __boot_pml4]
    mov ecx, 4608
    xor eax, eax
    rep stosq

    /* boot_pml4[0] = boot_pdpt_low | P | W */
    lea rdi, [rip + __boot_pml4]
    lea rax, [rip + __boot_pdpt_low]
    or rax, 0x3
    mov [rdi], rax

    /* boot_pml4[511] = boot_pdpt_high | P | W */
    lea rax, [rip + __boot_pdpt_high]
    or rax, 0x3
    mov [rdi + 511 * 8], rax

    /* boot_pdpt_low[0..4] = boot_pd_low[0..4] | P | W */
    lea rdi, [rip + __boot_pdpt_low]
    lea rax, [rip + __boot_pd_low]
    or rax, 0x3
    mov ecx, 4
1:
    mov [rdi], rax
    add rax, 4096
    add rdi, 8
    loop 1b

    /* Identity map 0..4 GiB with 2 MiB pages (P | W | PS = 0x83). */
    lea rdi, [rip + __boot_pd_low]
    mov rax, 0x83
    mov ecx, 2048
2:
    mov [rdi], rax
    add rax, 0x200000
    add rdi, 8
    loop 2b

    /* boot_pdpt_high[510] = boot_pd_high | P | W; boot_pd_high[0] = boot_pt_high | P | W */
    lea rdi, [rip + __boot_pdpt_high]
    lea rax, [rip + __boot_pd_high]
    or rax, 0x3
    mov [rdi + 510 * 8], rax

    lea rdi, [rip + __boot_pd_high]
    lea rax, [rip + __boot_pt_high]
    or rax, 0x3
    mov [rdi], rax

    /* Map 0xFFFF_FFFF_8000_0000..+2 MiB -> __kernel_phys_base..+2 MiB (4 KiB pages, P | W). */
    lea rdi, [rip + __boot_pt_high]
    lea rax, [rip + __kernel_phys_base]
    or rax, 0x3
    mov ecx, 512
3:
    mov [rdi], rax
    add rax, 4096
    add rdi, 8
    loop 3b

    /* Enable IA32_EFER.NXE (bit 11) before loading tables with NX bits. */
    mov ecx, 0xC0000080
    rdmsr
    or eax, (1 << 11)
    wrmsr

    /* Enable CR0.WP (bit 16) so ring-0 respects read-only kernel mappings. */
    mov rax, cr0
    or rax, (1 << 16)
    mov cr0, rax

    /* Activate bootstrap page tables and jump to higher-half kernel_main(boot_info_phys). */
    lea rax, [rip + __boot_pml4]
    mov cr3, rax

    mov rdi, r12
    movabs rax, offset kernel_main
    jmp rax

    .section .bss.boot, "aw", @nobits
    .balign 4096
__boot_pml4:
    .skip 4096
__boot_pdpt_low:
    .skip 4096
__boot_pd_low:
    .skip 4096 * 4
__boot_pdpt_high:
    .skip 4096
__boot_pd_high:
    .skip 4096
__boot_pt_high:
    .skip 4096
    "#
);

/// Writes a byte to an x86 I/O port.
///
/// # Safety
///
/// The caller must ensure that `port` is a valid I/O port for this platform and that
/// writing `value` to it is architecturally meaningful and free of side effects the caller
/// has not accounted for. Port I/O can reconfigure or disable hardware.
#[inline]
pub unsafe fn outb(port: u16, value: u8) {
    // SAFETY: `out` with a `u8` operand is well-defined for any port number; the caller
    // has taken responsibility for the port being the intended device (see fn contract).
    unsafe {
        asm!(
            "out dx, al",
            in("dx") port,
            in("al") value,
            options(nomem, nostack, preserves_flags),
        );
    }
}

/// Reads a byte from an x86 I/O port.
///
/// # Safety
///
/// The caller must ensure `port` is a valid I/O port and that reading it has no unintended
/// side effects; some device registers mutate state on read.
#[inline]
pub unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    // SAFETY: `in` with a `u8` operand is well-defined for any port number; the caller has
    // taken responsibility for the port being the intended device (see fn contract).
    unsafe {
        asm!(
            "in al, dx",
            out("al") value,
            in("dx") port,
            options(nomem, nostack, preserves_flags),
        );
    }
    value
}

/// Atomically activates a new 4-level page-table root (`CR3`), switches `RSP` to a
/// 16-byte-aligned guarded kernel stack top, clears `RBP` as the root frame terminator, and
/// jumps to `entry(arg)` without accessing the prior stack between changing `CR3` and `RSP`.
///
/// # Safety
///
/// - `pml4_phys` must be a 4 KiB-aligned physical address of a valid 4-level page table that
///   maps the currently executing higher-half instruction stream, static globals, and the
///   target stack at `stack_top`.
/// - `stack_top` must be 16-byte aligned and point to the exclusive top of a writable mapped
///   stack large enough for `entry`, and `entry` must never return.
pub unsafe fn activate_and_switch_stack(
    pml4_phys: u64,
    stack_top: u64,
    entry: unsafe extern "sysv64" fn(u64) -> !,
    arg: u64,
) -> ! {
    // SAFETY: switching `CR3` before any stack write ensures zero accesses to the unmapped
    // lower-half UEFI stack; subtracting 8 from `stack_top` and writing a null return
    // address operates solely on the newly mapped guarded higher-half stack.
    unsafe {
        asm!(
            "mov cr3, rdi",
            "sub rsi, 8",
            "mov qword ptr [rsi], 0",
            "mov rsp, rsi",
            "xor rbp, rbp",
            "mov rdi, rcx",
            "jmp rdx",
            in("rdi") pml4_phys,
            in("rsi") stack_top,
            in("rdx") entry,
            in("rcx") arg,
            options(noreturn),
        );
    }
}

/// Reads the current `CR3` register value.
#[inline]
#[must_use]
pub fn read_cr3() -> u64 {
    let value: u64;
    // SAFETY: reading CR3 at CPL 0 has no side effects.
    unsafe {
        asm!("mov {}, cr3", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

/// Disables maskable interrupts on the current CPU.
///
/// # Safety
///
/// Disabling interrupts affects global system state. The caller must ensure that no code
/// depending on interrupt delivery (timers, preemption) is running concurrently.
#[inline]
pub unsafe fn disable_interrupts() {
    // SAFETY: `cli` is always encodable at CPL 0, which is where the kernel runs. The
    // caller has accepted the global consequences per the fn contract.
    unsafe {
        asm!("cli", options(nomem, nostack));
    }
}

/// Halts this CPU permanently with interrupts disabled and never returns.
pub fn halt_forever() -> ! {
    // SAFETY: the function's entire purpose is to stop this CPU; there is no subsequent
    // code whose correctness could depend on interrupts remaining enabled.
    unsafe { disable_interrupts() };
    loop {
        // SAFETY: `hlt` at CPL 0 merely parks the CPU until the next interrupt. It has no
        // memory effects and cannot violate any Rust invariant.
        unsafe {
            asm!("hlt", options(nomem, nostack, preserves_flags));
        }
    }
}
