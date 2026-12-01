//! x86-64 architecture support, physical-to-higher-half trampoline, and paging primitives.
//!
//! This module is one of the narrow, audited boundaries where `unsafe` is permitted by
//! [`docs/security/UNSAFE-RUST-POLICY.md`]. Everything here wraps raw CPU instructions,
//! control registers, CPUID queries, or the early boot transition.

use core::arch::{asm, global_asm};

#[cfg(target_feature = "sse")]
compile_error!(
    "Malrynth x86-64 kernel must compile with soft-float / -sse so exception and interrupt \
     handlers cannot emit XMM instructions without saving extended SIMD state."
);

/// M1D Local APIC, legacy 8259A PIC quarantine, timer calibration, and monotonic clock.
pub mod apic;
/// M1C GDT, TSS (`IST1`), 256-entry IDT, exception entry stubs, and fault injection.
pub mod exceptions;
/// M1D MADT-derived I/O APIC routing and live routed-interrupt acceptance.
pub mod ioapic;

// Physical entry stub (`.text.boot`) + 9-page bootstrap table arena + 64 KiB dedicated
// bootstrap stack (`.bss.boot`).
//
// Pre-CR3 guarantees enforced here rather than assumed from firmware:
// 1. Verifies 4-level paging (`CR4.LA57 == 0`) and `CPUID.80000001H:EDX.NX == 1` before
//    writing `IA32_EFER` or `CR3` (halting deterministically if violated).
// 2. Builds minimal 4-level bootstrap page tables (`0..4 GiB` identity via 2 MiB pages, and
//    `0xFFFF_FFFF_8000_0000..+2 MiB` -> `__kernel_phys_base` via 4 KiB pages).
// 3. Switches `RSP` onto a Malrynth-owned 64 KiB `.bss.boot` stack below 4 GiB immediately
//    after loading `CR3`, so firmware stacks placed above 4 GiB on >= 4 GiB RAM machines never
//    page-fault on entry to `kernel_main`.
global_asm!(
    r#"
    .section .text.boot, "ax", @progbits
    .global _start
_start:
    cli
    cld
    mov r12, rdi

    /* Refuse 5-level paging (CR4.LA57, bit 12) before installing a 4-level PML4. */
    mov rax, cr4
    test rax, (1 << 12)
    jnz .Lboot_cpu_unsupported

    /* Verify CPUID extended leaf >= 0x80000001 and NX support (EDX bit 20). */
    mov eax, 0x80000000
    cpuid
    cmp eax, 0x80000001
    jb .Lboot_cpu_unsupported
    mov eax, 0x80000001
    cpuid
    test edx, (1 << 20)
    jz .Lboot_cpu_unsupported

    /* Zero the 16 bootstrap stack pages + 9 bootstrap page-table pages (25 * 4096 = 12800 qwords). */
    lea rdi, [rip + __boot_stack_bottom]
    mov ecx, 12800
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

    /* Clear CR4.PGE (bit 7) so loading CR3 flushes any inherited UEFI global (G=1) TLB entries,
     * then activate bootstrap page tables and immediately switch onto the owned <4 GiB bootstrap
     * stack with SysV AMD64 entry alignment ((RSP + 8) % 16 == 0) and null frame terminator. */
    mov rax, cr4
    btr rax, 7
    mov cr4, rax

    lea rax, [rip + __boot_pml4]
    mov cr3, rax

    lea rsp, [rip + __boot_stack_top]
    sub rsp, 8
    mov qword ptr [rsp], 0
    xor rbp, rbp

    mov rdi, r12
    movabs rax, offset kernel_main
    jmp rax

.Lboot_cpu_unsupported:
    cli
4:
    hlt
    jmp 4b

    .section .bss.boot, "aw", @nobits
    .balign 4096
__boot_stack_bottom:
    .skip 4096 * 16
__boot_stack_top:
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

/// Hardware CPU identification and paging capability snapshot queried via `CPUID`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CpuPagingInfo {
    /// Physical address width in bits (`32..=52`), from `CPUID.80000008H:EAX[7:0]`.
    pub max_phys_bits: u8,
    /// Virtual address width in bits (`48` or `57`), from `CPUID.80000008H:EAX[15:8]`.
    pub max_virt_bits: u8,
    /// Whether `CPUID.80000001H:EDX.NX` (bit 20) is advertised.
    pub nx_supported: bool,
    /// Whether `CPUID.80000001H:EDX.Page1GB` (bit 26) is advertised.
    pub gib_pages_supported: bool,
    /// 12-byte ASCII vendor string (`GenuineIntel`, `AuthenticAMD`, etc.).
    pub vendor: [u8; 12],
    /// Null-padded 48-byte processor brand string if extended leaves `0x80000002..=4` exist.
    pub brand: [u8; 48],
}

impl CpuPagingInfo {
    /// Returns the vendor identifier as an ASCII `&str` if valid UTF-8.
    #[must_use]
    pub fn vendor_str(&self) -> &str {
        core::str::from_utf8(&self.vendor).unwrap_or("unknown")
    }

    /// Returns the trimmed processor brand string, or empty if unavailable.
    #[must_use]
    pub fn brand_str(&self) -> &str {
        let len = self
            .brand
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(self.brand.len());
        core::str::from_utf8(&self.brand[..len])
            .unwrap_or("")
            .trim()
    }
}

/// Executes `CPUID` with `eax = leaf` and `ecx = subleaf`, preserving `rbx`.
#[must_use]
pub fn cpuid(leaf: u32, subleaf: u32) -> (u32, u32, u32, u32) {
    let (eax, ebx, ecx, edx): (u32, u32, u32, u32);
    // SAFETY: `cpuid` is unprivileged and side-effect free; `rbx` is saved/restored in `r9`.
    unsafe {
        asm!(
            "mov r9, rbx",
            "cpuid",
            "mov {ebx_out:e}, ebx",
            "mov rbx, r9",
            inout("eax") leaf => eax,
            ebx_out = out(reg) ebx,
            inout("ecx") subleaf => ecx,
            out("edx") edx,
            out("r9") _,
            options(nomem, nostack, preserves_flags),
        );
    }
    (eax, ebx, ecx, edx)
}

/// Queries CPU vendor, brand, `MAXPHYADDR`, and paging feature support via `CPUID`.
#[must_use]
pub fn query_cpu_paging_info() -> CpuPagingInfo {
    let (_, ebx, ecx, edx) = cpuid(0, 0);
    let mut vendor = [0u8; 12];
    vendor[0..4].copy_from_slice(&ebx.to_le_bytes());
    vendor[4..8].copy_from_slice(&edx.to_le_bytes());
    vendor[8..12].copy_from_slice(&ecx.to_le_bytes());

    let (max_ext, _, _, _) = cpuid(0x8000_0000, 0);
    let mut nx_supported = false;
    let mut gib_pages_supported = false;
    if max_ext >= 0x8000_0001 {
        let (_, _, _, ext_edx) = cpuid(0x8000_0001, 0);
        nx_supported = (ext_edx & (1 << 20)) != 0;
        gib_pages_supported = (ext_edx & (1 << 26)) != 0;
    }

    let mut brand = [0u8; 48];
    if max_ext >= 0x8000_0004 {
        for (idx, leaf) in (0x8000_0002..=0x8000_0004).enumerate() {
            let (a, b, c, d) = cpuid(leaf, 0);
            let base = idx * 16;
            brand[base..base + 4].copy_from_slice(&a.to_le_bytes());
            brand[base + 4..base + 8].copy_from_slice(&b.to_le_bytes());
            brand[base + 8..base + 12].copy_from_slice(&c.to_le_bytes());
            brand[base + 12..base + 16].copy_from_slice(&d.to_le_bytes());
        }
    }

    // Per Intel SDM Vol. 3A §4.1.4, if CPUID.80000008H is absent, MAXPHYADDR defaults to 36
    // (or 40 when PAE/IA-32e is active; clamping to 36..=52 fails conservatively).
    let (mut max_phys_bits, mut max_virt_bits) = (36u8, 48u8);
    if max_ext >= 0x8000_0008 {
        let (addr_eax, _, _, _) = cpuid(0x8000_0008, 0);
        let phys = (addr_eax & 0xFF) as u8;
        let virt = ((addr_eax >> 8) & 0xFF) as u8;
        if (32..=52).contains(&phys) {
            max_phys_bits = phys;
        }
        if (48..=57).contains(&virt) {
            max_virt_bits = virt;
        }
    }

    CpuPagingInfo {
        max_phys_bits,
        max_virt_bits,
        nx_supported,
        gib_pages_supported,
        vendor,
        brand,
    }
}

/// Hardware APIC and TSC capabilities queried via `CPUID` for M1D.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CpuInterruptTimeInfo {
    /// Maximum basic `CPUID` leaf (`CPUID.00H:EAX`).
    pub max_basic_leaf: u32,
    /// Maximum extended `CPUID` leaf (`CPUID.80000000H:EAX`).
    pub max_extended_leaf: u32,
    /// Initial 8-bit Local APIC ID (`CPUID.01H:EBX[31:24]`).
    pub initial_apic_id: u8,
    /// `CPUID.01H:EDX[9]`: On-chip Local APIC present.
    pub apic_supported: bool,
    /// `CPUID.01H:ECX[21]`: x2APIC MSR mode supported.
    pub x2apic_supported: bool,
    /// `CPUID.01H:ECX[24]`: `IA32_TSC_DEADLINE` timer mode supported.
    pub tsc_deadline_supported: bool,
    /// `CPUID.01H:EDX[4]`: Time Stamp Counter (`RDTSC`) supported.
    pub tsc_supported: bool,
    /// `CPUID.80000001H:EDX[27]`: `RDTSCP` supported.
    pub rdtscp_supported: bool,
    /// `CPUID.80000007H:EDX[8]`: Invariant TSC supported.
    pub tsc_invariant: bool,
    /// `CPUID.01H:ECX[31]`: Running under a hypervisor (`Hypervisor Present` bit).
    pub hypervisor_present: bool,
}

/// Queries CPU APIC and TSC/timer capabilities via `CPUID`.
#[must_use]
pub fn query_cpu_interrupt_time_info() -> CpuInterruptTimeInfo {
    let (max_basic_leaf, _, _, _) = cpuid(0, 0);
    let mut initial_apic_id = 0u8;
    let mut apic_supported = false;
    let mut x2apic_supported = false;
    let mut tsc_deadline_supported = false;
    let mut tsc_supported = false;
    let mut hypervisor_present = false;

    if max_basic_leaf >= 1 {
        let (_, ebx, ecx, edx) = cpuid(1, 0);
        initial_apic_id = (ebx >> 24) as u8;
        tsc_supported = (edx & (1 << 4)) != 0;
        apic_supported = (edx & (1 << 9)) != 0;
        x2apic_supported = (ecx & (1 << 21)) != 0;
        tsc_deadline_supported = (ecx & (1 << 24)) != 0;
        hypervisor_present = (ecx & (1 << 31)) != 0;
    }

    let (max_extended_leaf, _, _, _) = cpuid(0x8000_0000, 0);
    let mut rdtscp_supported = false;
    if max_extended_leaf >= 0x8000_0001 {
        let (_, _, _, ext_edx) = cpuid(0x8000_0001, 0);
        rdtscp_supported = (ext_edx & (1 << 27)) != 0;
    }
    let mut tsc_invariant = false;
    if max_extended_leaf >= 0x8000_0007 {
        let (_, _, _, apm_edx) = cpuid(0x8000_0007, 0);
        tsc_invariant = (apm_edx & (1 << 8)) != 0;
    }

    CpuInterruptTimeInfo {
        max_basic_leaf,
        max_extended_leaf,
        initial_apic_id,
        apic_supported,
        x2apic_supported,
        tsc_deadline_supported,
        tsc_supported,
        rdtscp_supported,
        tsc_invariant,
        hypervisor_present,
    }
}

/// Reads a 64-bit Model-Specific Register (`RDMSR`).
///
/// # Safety
///
/// Caller must ensure `msr` is architecturally implemented on the running CPU so `rdmsr` does not
/// raise `#GP(0)`.
#[inline]
#[must_use]
pub unsafe fn rdmsr(msr: u32) -> u64 {
    let (low, high): (u32, u32);
    // SAFETY: caller verified `msr` is valid at CPL 0.
    unsafe {
        asm!(
            "rdmsr",
            in("ecx") msr,
            out("eax") low,
            out("edx") high,
            options(nomem, nostack, preserves_flags),
        );
    }
    (u64::from(high) << 32) | u64::from(low)
}

/// Writes a 64-bit Model-Specific Register (`WRMSR`).
///
/// # Safety
///
/// Caller must ensure `msr` and `value` form an architecturally valid configuration at CPL 0.
#[inline]
pub unsafe fn wrmsr(msr: u32, value: u64) {
    let low = value as u32;
    let high = (value >> 32) as u32;
    // SAFETY: caller verified `msr` and `value` are valid at CPL 0.
    unsafe {
        asm!(
            "wrmsr",
            in("ecx") msr,
            in("eax") low,
            in("edx") high,
            options(nomem, nostack, preserves_flags),
        );
    }
}

/// Reads the 64-bit Time Stamp Counter serialized with `LFENCE` (`LFENCE; RDTSC`).
///
/// # Safety
///
/// Caller must ensure `CPUID.01H:EDX.TSC` (and `SSE2`/`LFENCE`, architectural on all x86-64 CPUs)
/// is supported.
#[inline]
#[must_use]
pub unsafe fn rdtsc_serialized() -> u64 {
    let (low, high): (u32, u32);
    // SAFETY: `lfence` + `rdtsc` are unprivileged read-only x86-64 instructions when TSC exists.
    unsafe {
        asm!(
            "lfence",
            "rdtsc",
            out("eax") low,
            out("edx") high,
            options(nomem, nostack, preserves_flags),
        );
    }
    (u64::from(high) << 32) | u64::from(low)
}

/// Reads the current `RFLAGS` register.
#[inline]
#[must_use]
pub fn read_rflags() -> u64 {
    let flags: u64;
    // SAFETY: pushing/popping RFLAGS on the current kernel stack has no side effects.
    unsafe {
        asm!(
            "pushfq",
            "pop {}",
            out(reg) flags,
            options(nomem, preserves_flags),
        );
    }
    flags
}

/// Executes `fn_body` with maskable interrupts disabled (`IF == 0`), restoring the prior `IF` bit
/// on return.
#[inline]
pub fn without_interrupts<R>(fn_body: impl FnOnce() -> R) -> R {
    let saved = read_rflags();
    // SAFETY: `without_interrupts` restores `IF` below if it was previously set.
    unsafe { disable_interrupts() };
    let result = fn_body();
    if (saved & (1 << 9)) != 0 {
        // SAFETY: `IF` was previously enabled in this context, meaning IDT + stacks are active.
        unsafe {
            asm!("sti", options(nomem, nostack, preserves_flags));
        }
    }
    result
}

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

/// Atomically activates a new 4-level page-table root (`CR3`), flushes any inherited global
/// TLB entries (`CR4.PGE`), switches `RSP` to a 16-byte-aligned guarded kernel stack top,
/// clears `RBP` as the root frame terminator, and jumps to `entry(arg)` without accessing the
/// prior stack between changing `CR3` and `RSP`.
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
    // SAFETY: clearing `CR4.PGE` (bit 7) before reloading `CR3` guarantees no stale global TLB
    // translations from UEFI survive; switching `CR3` before writing the null return sentinel
    // onto `stack_top - 8` touches only the newly mapped guarded higher-half stack.
    unsafe {
        asm!(
            "mov rax, cr4",
            "btr rax, 7",
            "mov cr4, rax",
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

/// Reads the current `CR0` control register value.
#[inline]
#[must_use]
pub fn read_cr0() -> u64 {
    let value: u64;
    // SAFETY: reading CR0 at CPL 0 has no side effects.
    unsafe {
        asm!("mov {}, cr0", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

/// Reads the current `CR2` page-fault linear address register value.
#[inline]
#[must_use]
pub fn read_cr2() -> u64 {
    let value: u64;
    // SAFETY: reading CR2 at CPL 0 has no side effects.
    unsafe {
        asm!("mov {}, cr2", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

/// Reads the current `CR3` page-table root register value.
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

/// Reads the current `CR4` control register value.
#[inline]
#[must_use]
pub fn read_cr4() -> u64 {
    let value: u64;
    // SAFETY: reading CR4 at CPL 0 has no side effects.
    unsafe {
        asm!("mov {}, cr4", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

/// Reads the `IA32_EFER` MSR (`0xC000_0080`).
#[inline]
#[must_use]
pub fn read_efer() -> u64 {
    let (low, high): (u32, u32);
    // SAFETY: `IA32_EFER` is architectural on all x86-64 CPUs in long mode at CPL 0.
    unsafe {
        asm!(
            "rdmsr",
            in("ecx") 0xC000_0080u32,
            out("eax") low,
            out("edx") high,
            options(nomem, nostack, preserves_flags),
        );
    }
    (u64::from(high) << 32) | u64::from(low)
}

/// Invalidates TLB entries for the single page containing `virt_addr`.
#[inline]
pub fn invlpg(virt_addr: u64) {
    // SAFETY: `invlpg` is valid for any virtual address operand at CPL 0 and only flushes
    // cached address translations without mutating architectural memory state.
    unsafe {
        asm!("invlpg [{}]", in(reg) virt_addr, options(nostack, preserves_flags));
    }
}

/// Flushes all non-global TLB entries on the current CPU by reloading `CR3`.
#[inline]
pub fn flush_tlb_all() {
    // SAFETY: writing back the active `CR3` value preserves the current address space while
    // invalidating cached TLB translations on this CPU.
    unsafe {
        let cr3 = read_cr3();
        asm!("mov cr3, {}", in(reg) cr3, options(nostack, preserves_flags));
    }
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
