//! The Malrynth kernel — M1A physical ownership & M1B higher-half virtual memory.
//!
//! # Scope of the current stage
//!
//! M1A validates the boot handoff, canonicalizes physical ownership, reserves metadata, and
//! owns physical frames. M1B transitions the kernel to the canonical higher half
//! (`0xFFFF_FFFF_8000_0000`), constructs Malrynth-owned 4-level page tables with strict
//! physical-frame W^X (excluding kernel image and dead loader pages from writable direct-map
//! aliases), guarded kernel stacks, a RAM-only physical direct map (ADR-0006), explicit MMIO
//! mapping, and the initial kernel heap (`alloc`).
//!
//! Interrupts, exceptions (M1C), APIC/timers (M1D), ACPI MADT (M1E), SMP (M1F), user mode,
//! capabilities, IPC, drivers, and graphics remain later stages.

#![no_std]
#![no_main]
#![forbid(unsafe_op_in_unsafe_fn)]
#![deny(missing_docs)]

extern crate alloc;

mod arch;
mod debug;
mod memory_boot;
mod serial;

use alloc::boxed::Box;
use alloc::vec::Vec;
use arch::x86_64::{
    activate_and_switch_stack, flush_tlb_all, halt_forever, invlpg, query_cpu_paging_info,
    read_cr0, read_cr3, read_cr4, read_efer,
};
use core::mem::{MaybeUninit, size_of};
use core::panic::PanicInfo;
use malrynth_abi::{
    BOOTSTRAP_IDENTITY_LIMIT, BootInfo, KERNEL_PHYS_BASE, KERNEL_VIRT_BASE, PixelFormat,
};
use malrynth_kernel::memory::{
    DIRECT_MAP_BASE, KERNEL_STACK_GUARD_SIZE, KERNEL_STACK_WINDOW_BASE, KernelHeap, PhysicalAddress,
};

#[global_allocator]
static KERNEL_HEAP: KernelHeap = KernelHeap::new();

/// Kernel version, sourced from the crate manifest so it cannot drift from Cargo.
const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "-dev");

#[cfg(not(feature = "panic-test"))]
const BOOT_OK_MARKER: &str = "MALRYNTH_M0_BOOT_OK";

const BOOT_FAIL_MARKER: &str = "MALRYNTH_M0_BOOT_FAIL";

static mut POST_VMEM_CTX: MaybeUninit<memory_boot::PreparedVirtualMemory> = MaybeUninit::uninit();

unsafe extern "C" {
    static __bss_start: u8;
    static __bss_end: u8;
    static __kernel_start: u8;
    static __kernel_end: u8;
}

/// Higher-half kernel entry point jumped to by the physical `.text.boot` trampoline.
///
/// # Safety
///
/// Called once by `.text.boot` with `boot_info_phys` pointing to a `BootInfo` block inside
/// bootstrap-identity-mapped memory, on a single CPU, with interrupts disabled.
#[unsafe(no_mangle)]
#[unsafe(link_section = ".text.entry")]
pub unsafe extern "sysv64" fn kernel_main(boot_info_phys: u64) -> ! {
    // SAFETY: single-threaded entry; linker symbols bound `.bss` in the higher half.
    unsafe { zero_bss() };

    // SAFETY: first code to touch COM1, single-threaded early boot.
    unsafe { serial::init() };

    let cpu = query_cpu_paging_info();

    println!();
    println!("MALRYNTH KERNEL");
    println!("version: {VERSION}");
    println!("arch: x86_64");
    println!("boot: UEFI (higher-half)");
    println!(
        "cpu: {} {} (phys_bits={}, virt_bits={}, nx={})",
        cpu.vendor_str(),
        cpu.brand_str(),
        cpu.max_phys_bits,
        cpu.max_virt_bits,
        cpu.nx_supported
    );
    println!();

    if !cpu.nx_supported || (read_cr4() & (1 << 12)) != 0 {
        println!(
            "FATAL: CPU paging contract violated (nx_supported={}, cr4={:#018x})",
            cpu.nx_supported,
            read_cr4()
        );
        println!("{BOOT_FAIL_MARKER}");
        halt_forever();
    }

    if boot_info_phys == 0
        || !boot_info_phys.is_multiple_of(8)
        || boot_info_phys
            .checked_add(size_of::<BootInfo>() as u64)
            .is_none_or(|end| end > BOOTSTRAP_IDENTITY_LIMIT)
    {
        println!(
            "FATAL: boot info physical pointer invalid or above 4 GiB: {boot_info_phys:#018x}"
        );
        println!("{BOOT_FAIL_MARKER}");
        halt_forever();
    }

    // SAFETY: `.text.boot` identity-maps `0..4 GiB` during bootstrap, `boot_info_phys..+640`
    // was verified strictly below `BOOTSTRAP_IDENTITY_LIMIT`, and `malboot` allocated `BootInfo`
    // in `LOADER_DATA` surviving `ExitBootServices`.
    let info = unsafe { &*(boot_info_phys as *const BootInfo) };

    if !info.is_valid() {
        println!(
            "FATAL: boot info rejected (magic={:#018x} version={} size={})",
            info.magic, info.abi_version, info.struct_size
        );
        println!("{BOOT_FAIL_MARKER}");
        halt_forever();
    }

    if info.kernel_phys_base != KERNEL_PHYS_BASE || info.kernel_virt_base != KERNEL_VIRT_BASE {
        println!(
            "FATAL: kernel placement mismatch (phys={:#018x}, virt={:#018x})",
            info.kernel_phys_base, info.kernel_virt_base
        );
        println!("{BOOT_FAIL_MARKER}");
        halt_forever();
    }

    let prepared = match memory_boot::initialize(info, boot_info_phys, cpu.max_phys_bits) {
        Ok(state) => state,
        Err(error) => {
            println!("FATAL: memory initialization rejected: {error}");
            println!("{BOOT_FAIL_MARKER}");
            halt_forever();
        }
    };

    let pml4_phys = prepared.pml4_phys.as_u64();
    let stack_top = prepared.stack_top;

    // SAFETY: single-core early boot; `POST_VMEM_CTX` is in higher-half `.bss` and written
    // once before switching `CR3` and `RSP`.
    let ctx_ptr = unsafe {
        let slot = &raw mut POST_VMEM_CTX;
        (*slot).write(prepared);
        slot as u64
    };

    // Atomically switch CR3 and RSP to Malrynth-owned 4-level page tables and guarded
    // higher-half kernel stack with zero stack accesses in between.
    // SAFETY: `pml4_phys` maps all higher-half kernel segments, read-only `BootInfo`, writable
    // allocator metadata, the guarded stack ending at `stack_top`, and the initial heap.
    unsafe {
        activate_and_switch_stack(pml4_phys, stack_top, post_vmem_main, ctx_ptr);
    }
}

/// Continues kernel boot after switching to Malrynth-owned page tables and guarded stack.
///
/// # Safety
///
/// Called once via [`activate_and_switch_stack`] with `ctx_ptr` pointing to initialized
/// `POST_VMEM_CTX`.
unsafe extern "sysv64" fn post_vmem_main(ctx_ptr: u64) -> ! {
    // SAFETY: `ctx_ptr` points to the statically allocated `POST_VMEM_CTX` initialized above,
    // and only this single-core function accesses it.
    let ctx = unsafe { &mut *(ctx_ptr as *mut memory_boot::PreparedVirtualMemory) };

    // Explicitly verify hardware memory-protection control bits:
    // - CR0.WP (bit 16) must be set so ring-0 cannot write to read-only kernel pages.
    // - IA32_EFER.NXE (bit 11) must be set so NO_EXECUTE PTE bits are active.
    // - CR4.LA57 (bit 12) must be clear (4-level paging).
    // - CR3 must point to the Malrynth-owned PML4 root.
    let cr0 = read_cr0();
    let cr4 = read_cr4();
    let efer = read_efer();
    if (cr0 & (1 << 16)) == 0 || (efer & (1 << 11)) == 0 || (cr4 & (1 << 12)) != 0 {
        println!(
            "FATAL: hardware protection registers invalid (cr0={cr0:#018x}, cr4={cr4:#018x}, efer={efer:#018x})"
        );
        println!("{BOOT_FAIL_MARKER}");
        halt_forever();
    }
    if (read_cr3() & !0xFFF) != ctx.pml4_phys.as_u64() {
        println!("FATAL: active CR3 does not match Malrynth PML4");
        println!("{BOOT_FAIL_MARKER}");
        halt_forever();
    }
    invlpg(ctx.heap_base);
    flush_tlb_all();

    // SAFETY: `ctx.heap_base..ctx.heap_base + ctx.heap_size` was mapped `RW-` + `NX` inside
    // `KERNEL_HEAP_BASE` with flanking unmapped guard pages before `CR3` switched.
    if !unsafe { KERNEL_HEAP.init(ctx.heap_base as *mut u8, ctx.heap_size as usize) } {
        println!("FATAL: kernel heap initialization failed");
        println!("{BOOT_FAIL_MARKER}");
        halt_forever();
    }

    // Exercise `extern crate alloc` (including ZST and aligned heap blocks) and verify heap invariants.
    let heap_baseline = KERNEL_HEAP.stats();
    {
        let _zst_box = Box::new(());
        let mut zst_vec: Vec<()> = Vec::with_capacity(8);
        zst_vec.push(());
        let boxed = Box::new(0x4D41_4C52_594E_5448u64);
        let mut vec = Vec::with_capacity(16);
        for value in 0..16u64 {
            vec.push(value.wrapping_mul(3) ^ *boxed);
        }
        if zst_vec.len() != 1 || vec.len() != 16 || vec[0] != *boxed {
            println!("FATAL: kernel alloc self-check mismatch");
            println!("{BOOT_FAIL_MARKER}");
            halt_forever();
        }
    }
    let heap_after = KERNEL_HEAP.stats();
    if heap_after.used_bytes != heap_baseline.used_bytes
        || heap_after.active_allocations != 0
        || heap_after.rejected_deallocs != 0
        || KERNEL_HEAP.verify_invariants().is_err()
    {
        println!("FATAL: kernel heap accounting or free-list invariants failed after drop");
        println!("{BOOT_FAIL_MARKER}");
        halt_forever();
    }

    // Rebind the physical frame allocator through the now-active RAM direct map.
    // SAFETY: `CR3` has already switched to `ctx.pml4_phys`, mapping `AllocatorMetadata` RW-.
    let mut allocator = match unsafe { memory_boot::bind_post_vmem_allocator(ctx) } {
        Ok(allocator) => allocator,
        Err(error) => {
            println!("FATAL: post-CR3 physical allocator rebind failed: {error}");
            println!("{BOOT_FAIL_MARKER}");
            halt_forever();
        }
    };
    let Some(test_frame) = allocator.allocate() else {
        println!("FATAL: post-CR3 physical frame allocation failed");
        println!("{BOOT_FAIL_MARKER}");
        halt_forever();
    };
    if allocator.free(test_frame).is_err() || allocator.accounting() != ctx.m1b_accounting {
        println!("FATAL: post-CR3 physical frame free/accounting failed");
        println!("{BOOT_FAIL_MARKER}");
        halt_forever();
    }

    // Verify ADR-0006 + B1 physical W^X invariants:
    // - Frame 0 (`Reserved`) must fail closed in the RAM direct map.
    // - `KERNEL_PHYS_BASE` (`KernelImage`) must fail closed in the RAM direct map so `.text`
    //   and `.rodata` have zero direct-map aliases.
    // - `BootInfo` must be read-only (`phys_to_virt_writable` returns `None`).
    if ctx
        .direct_map
        .phys_to_virt(PhysicalAddress::new(0))
        .is_some()
        || ctx
            .direct_map
            .phys_to_virt(PhysicalAddress::new(KERNEL_PHYS_BASE))
            .is_some()
        || ctx
            .direct_map
            .phys_to_virt_writable(PhysicalAddress::new(ctx.boot_info_phys))
            .is_some()
    {
        println!("FATAL: direct-map exclusion or read-only handoff invariant violated");
        println!("{BOOT_FAIL_MARKER}");
        halt_forever();
    }

    // SAFETY: `ctx.boot_info_virt` was resolved through `direct_map` as `ReadOnly` (`R--`, `NX`)
    // and remains mapped read-only after dropping UEFI's identity map.
    let info = unsafe { &*(ctx.boot_info_virt as *const BootInfo) };

    println!("M1B virtual memory:");
    println!(
        "  pml4={:#018x} segments={} leaves={} max_phys_bits={} wx=cross-alias-verified",
        ctx.pml4_phys.as_u64(),
        ctx.segment_count,
        ctx.leaf_count,
        ctx.max_phys_bits
    );
    println!("  controls: cr0.wp=1 efer.nxe=1 cr4.la57=0 kernel-direct-alias=absent");
    println!(
        "  direct-map: base={:#018x} ranges={} (RAM-only, ADR-0006)",
        DIRECT_MAP_BASE,
        ctx.direct_map.ranges().len()
    );
    println!(
        "  guarded stack: {:#018x}..{:#018x} (guard={} KiB)",
        KERNEL_STACK_WINDOW_BASE + KERNEL_STACK_GUARD_SIZE,
        ctx.stack_top,
        KERNEL_STACK_GUARD_SIZE / 1024
    );
    println!(
        "  kernel heap: {:#018x}..{:#018x} ({} KiB, alloc + invariants ok)",
        ctx.heap_base,
        ctx.heap_base + ctx.heap_size,
        ctx.heap_size / 1024
    );
    println!(
        "  frames after M1B tables: free={} (allocated={} for tables/stack/heap)",
        ctx.m1b_accounting.free,
        ctx.m1a_accounting.free - ctx.m1b_accounting.free
    );
    println!("MALRYNTH_M1B_VMEM_OK");

    report_framebuffer(info);
    println!("boot services exited");
    report_image_extent(info);
    println!("kernel entered successfully");

    #[cfg(feature = "panic-test")]
    {
        println!();
        println!("panic-test: deliberately panicking to exercise the panic path");
        provoke_panic();
    }

    #[cfg(not(feature = "panic-test"))]
    {
        println!();
        println!("{BOOT_OK_MARKER}");
        halt_forever();
    }
}

/// Reports the framebuffer, if the loader discovered one.
fn report_framebuffer(info: &BootInfo) {
    if info.framebuffer_present == 0 {
        println!("framebuffer NOT PRESENT");
        return;
    }

    let fb = &info.framebuffer;
    let format = match fb.format {
        PixelFormat::Bgrx8888 => "BGRX8888",
        PixelFormat::Rgbx8888 => "RGBX8888",
        PixelFormat::None => "none",
    };
    println!(
        "framebuffer discovered ({}x{}, stride {} px, {}, {:#018x})",
        fb.width, fb.height, fb.stride_px, format, fb.base_phys
    );
}

/// Reports where the kernel image sits in virtual and physical memory.
fn report_image_extent(info: &BootInfo) {
    let (start, end) = (
        (&raw const __kernel_start) as u64,
        (&raw const __kernel_end) as u64,
    );
    println!(
        "kernel image: virt {:#018x}..{:#018x} ({} KiB), phys {:#018x} ({} KiB loaded)",
        start,
        end,
        (end - start) / 1024,
        info.kernel_phys_base,
        info.kernel_size / 1024
    );
}

#[cfg(feature = "panic-test")]
#[inline(never)]
fn provoke_panic() -> ! {
    #[inline(never)]
    fn inner() -> ! {
        panic!("panic-test: this panic is intentional");
    }
    inner()
}

/// Zeroes the `.bss` section.
///
/// # Safety
///
/// Must be called exactly once, before any static is read, on the single early-boot CPU.
unsafe fn zero_bss() {
    // SAFETY: linker symbols `__bss_start`/`__bss_end` bound `.bss` in the higher half.
    unsafe {
        let start = (&raw const __bss_start) as *mut u8;
        let end = &raw const __bss_end;
        let len = end as usize - start as usize;
        core::ptr::write_bytes(start, 0, len);
    }
}

#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    let backtrace = debug::capture();

    println!();
    println!("KERNEL PANIC");
    if let Some(location) = info.location() {
        println!(
            "  at {}:{}:{}",
            location.file(),
            location.line(),
            location.column()
        );
    }
    println!("  {}", info.message());

    debug::print(&backtrace);

    println!("{BOOT_FAIL_MARKER}");
    halt_forever();
}
