//! The Malrynth kernel — M1A physical ownership, M1B higher-half virtual memory, M1C CPU
//! exception handling (`GDT` + `TSS/IST1` + `IDT`), M1D Local APIC / monotonic time / MADT I/O
//! APIC interrupt routing, M1E ACPI RSDP/RSDT/XSDT/MADT topology discovery, and GOP MMIO console.
//!
//! # Scope of the current stage
//!
//! M1A validates the boot handoff, canonicalizes physical ownership, reserves metadata, and
//! owns physical frames. M1B transitions the kernel to the canonical higher half
//! (`0xFFFF_FFFF_8000_0000`), constructs Malrynth-owned 4-level page tables with strict
//! physical-frame W^X across all virtual aliases, guarded kernel stacks, a RAM-only physical
//! direct map (ADR-0006), an explicitly mapped virtual MMIO GOP diagnostic console, uncached
//! `MmioUncached` Local APIC and I/O APIC apertures, and the initial kernel heap (`alloc`).
//! M1C installs a Malrynth-owned GDT, 64-bit TSS with a dedicated guarded `IST1` double-fault
//! stack, and 256-entry IDT with deterministic fault classification. M1D quarantines the legacy
//! 8259A PIC, initializes the Local APIC, calibrates the monotonic TSC clock and Local APIC
//! timer, verifies 15-GPR interrupt preservation, and validates MADT-derived I/O APIC routing.
//! M1E validates ACPI RSDP/RSDT/XSDT/MADT tables with fail-closed bounds, checksum, and
//! non-RAM MMIO aperture ownership checks.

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
    CpuPagingInfo, activate_and_switch_stack, flush_tlb_all, halt_forever, invlpg,
    query_cpu_paging_info, read_cr0, read_cr3, read_cr4, read_efer,
};
use core::mem::{MaybeUninit, size_of};
use core::panic::PanicInfo;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use malrynth_abi::{
    BOOTSTRAP_IDENTITY_LIMIT, BootInfo, KERNEL_PHYS_BASE, KERNEL_VIRT_BASE, PixelFormat,
};
use malrynth_kernel::framebuffer::{
    DiagnosticSnapshot, FatalBannerInfo, MappedFramebuffer, MmioPixelSink, render_boot_diagnostics,
    render_fatal_banner, render_panic_banner,
};
use malrynth_kernel::memory::{
    DIRECT_MAP_BASE, DOUBLE_FAULT_STACK_BASE, KERNEL_STACK_GUARD_SIZE, KERNEL_STACK_WINDOW_BASE,
    KernelHeap, PhysicalAddress,
};

#[global_allocator]
static KERNEL_HEAP: KernelHeap = KernelHeap::new();

/// Kernel version, sourced from the crate manifest so it cannot drift from Cargo.
const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "-dev");

/// Build profile + Boot ABI identity displayed on serial and framebuffer diagnostics.
const BUILD_IDENTITY: &str = if cfg!(debug_assertions) {
    "ABI-V3 DEBUG"
} else {
    "ABI-V3 RELEASE"
};

#[cfg(not(any(feature = "panic-test", feature = "fault-test")))]
const BOOT_OK_MARKER: &str = "MALRYNTH_M0_BOOT_OK";

const BOOT_FAIL_MARKER: &str = "MALRYNTH_M0_BOOT_FAIL";

static mut POST_VMEM_CTX: MaybeUninit<memory_boot::PreparedVirtualMemory> = MaybeUninit::uninit();
static mut BOOT_CPU_INFO: MaybeUninit<CpuPagingInfo> = MaybeUninit::uninit();

/// Post-`CR3` MMIO framebuffer state published ONLY after switching to Malrynth-owned page
/// tables so neither normal rendering nor fatal panic/exception handlers can ever dereference
/// a stale pre-`CR3` identity pointer.
static FB_MMIO_READY: AtomicBool = AtomicBool::new(false);
/// One-shot reentrancy guard ensuring a fatal panic or CPU exception never re-enters
/// framebuffer rendering if a secondary fault occurs.
static FB_FATAL_CLAIMED: AtomicBool = AtomicBool::new(false);
static FB_BASE_PHYS: AtomicU64 = AtomicU64::new(0);
static FB_VIRT_BASE: AtomicU64 = AtomicU64::new(0);
static FB_SIZE: AtomicU64 = AtomicU64::new(0);
static FB_WIDTH: AtomicU32 = AtomicU32::new(0);
static FB_HEIGHT: AtomicU32 = AtomicU32::new(0);
static FB_STRIDE_PX: AtomicU32 = AtomicU32::new(0);
static FB_FORMAT: AtomicU32 = AtomicU32::new(0);

fn publish_post_cr3_framebuffer(mapped: MappedFramebuffer) {
    let geom = mapped.geometry();
    let format_code = match geom.format() {
        PixelFormat::None => 0,
        PixelFormat::Bgrx8888 => 1,
        PixelFormat::Rgbx8888 => 2,
    };
    FB_BASE_PHYS.store(mapped.base_phys(), Ordering::Relaxed);
    FB_VIRT_BASE.store(mapped.virt_base(), Ordering::Relaxed);
    FB_SIZE.store(geom.size(), Ordering::Relaxed);
    FB_WIDTH.store(geom.width(), Ordering::Relaxed);
    FB_HEIGHT.store(geom.height(), Ordering::Relaxed);
    FB_STRIDE_PX.store(geom.stride_px(), Ordering::Relaxed);
    FB_FORMAT.store(format_code, Ordering::Relaxed);
    FB_MMIO_READY.store(true, Ordering::Release);
}

/// Renders a fatal error banner on GOP MMIO (when active), emits [`BOOT_FAIL_MARKER`], and halts.
fn fatal_post_cr3_halt(title: &str, detail: &str) -> ! {
    try_render_fatal_banner(FatalBannerInfo { title, detail });
    println!("{BOOT_FAIL_MARKER}");
    halt_forever();
}

/// Claims exclusive one-shot fatal framebuffer access and returns the active [`MappedFramebuffer`]
/// if MMIO mapping succeeded after `CR3` activation and no prior fatal render occurred.
pub(crate) fn claim_fatal_framebuffer() -> Option<MappedFramebuffer> {
    if !FB_MMIO_READY.load(Ordering::Acquire) {
        return None;
    }
    if FB_FATAL_CLAIMED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return None;
    }
    let format = match FB_FORMAT.load(Ordering::Relaxed) {
        1 => PixelFormat::Bgrx8888,
        2 => PixelFormat::Rgbx8888,
        _ => return None,
    };
    MappedFramebuffer::from_published_mmio(
        FB_BASE_PHYS.load(Ordering::Relaxed),
        FB_VIRT_BASE.load(Ordering::Relaxed),
        FB_SIZE.load(Ordering::Relaxed),
        FB_WIDTH.load(Ordering::Relaxed),
        FB_HEIGHT.load(Ordering::Relaxed),
        FB_STRIDE_PX.load(Ordering::Relaxed),
        format,
    )
    .ok()
}

/// Renders a fatal error banner if the post-`CR3` MMIO framebuffer is active and unclaimed.
pub(crate) fn try_render_fatal_banner(info: FatalBannerInfo<'_>) {
    if let Some(mapped) = claim_fatal_framebuffer() {
        // SAFETY: `mapped` was published after `CR3` switched to `pml4_phys` and `FB_FATAL_CLAIMED`
        // guarantees single-writer non-reentrant access before halting.
        let mut sink = unsafe { MmioPixelSink::from_mapped(mapped) };
        render_fatal_banner(mapped.geometry(), &mut sink, info);
    }
}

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
    // SAFETY: single-core early boot; written once before `post_vmem_main` reads it.
    unsafe {
        (&raw mut BOOT_CPU_INFO).write(MaybeUninit::new(cpu));
    }

    println!();
    println!("MALRYNTH KERNEL");
    println!("version: {VERSION} ({BUILD_IDENTITY})");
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

    // Read only the integer header fields before constructing a reference to the full wire
    // structure. The wire representation contains integer codes rather than Rust enums, so
    // malformed bytes cannot become invalid typed values during this validation step.
    //
    // SAFETY: `boot_info_phys..boot_info_phys + size_of::<BootInfo>()` was verified non-null,
    // 8-byte aligned, and strictly below `BOOTSTRAP_IDENTITY_LIMIT` (`4 GiB`), which `.text.boot`
    // identity-mapped before jumping to `kernel_main`.
    if let Err((magic, abi_version, struct_size)) =
        unsafe { BootInfo::validate_raw_header(boot_info_phys as *const u8) }
    {
        println!(
            "FATAL: boot info rejected (magic={:#018x} version={} size={})",
            magic, abi_version, struct_size
        );
        println!("{BOOT_FAIL_MARKER}");
        halt_forever();
    }

    // SAFETY: `.text.boot` identity-maps `0..4 GiB` during bootstrap, the validated header
    // range is strictly below `BOOTSTRAP_IDENTITY_LIMIT`, and `malboot` allocated the block in
    // `LOADER_DATA` surviving `ExitBootServices`.
    let info = unsafe { &*(boot_info_phys as *const BootInfo) };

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

    // SAFETY: `pml4_phys` maps all higher-half kernel segments, read-only `BootInfo`, writable
    // allocator metadata, the guarded stack ending at `stack_top`, the initial heap, and any
    // validated MMIO framebuffer.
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
    // Install the owned descriptors before heap, allocator, or diagnostic work can fault after
    // the CR3 switch. The tables and guarded IST1 stack were mapped by M1B preparation.
    println!("M1C: installing descriptor tables");
    // SAFETY: `CR3` has activated `ctx.pml4_phys` with `ctx.stack_top` (`64 KiB` guarded stack)
    // and `ctx.ist1_stack_top` (`16 KiB` guarded double-fault stack) mapped `RW-` + `NX`, on the
    // single bootstrap CPU with interrupts disabled.
    let exc_tables = match unsafe {
        arch::x86_64::exceptions::initialize_and_verify(ctx.stack_top, ctx.ist1_stack_top)
    } {
        Ok(tables) => tables,
        Err(error) => {
            println!("FATAL: M1C exception initialization failed: {error}");
            println!("{BOOT_FAIL_MARKER}");
            halt_forever();
        }
    };
    // SAFETY: `BOOT_CPU_INFO` was initialized once in `kernel_main` before switching `CR3`.
    let cpu_ptr = &raw const BOOT_CPU_INFO;
    let cpu = unsafe { (*cpu_ptr).assume_init_ref() };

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

    // Publish post-CR3 MMIO framebuffer state now that `ctx.pml4_phys` is active, so any panic
    // from this point onward can render a fatal banner safely through the MMIO window.
    if let Ok(mapped) = ctx.framebuffer {
        publish_post_cr3_framebuffer(mapped);
    }

    // SAFETY: `ctx.heap_base..ctx.heap_base + ctx.heap_size` was mapped `RW-` + `NX` inside
    // `KERNEL_HEAP_BASE` with flanking unmapped guard pages before `CR3` switched.
    if !unsafe { KERNEL_HEAP.init(ctx.heap_base as *mut u8, ctx.heap_size as usize) } {
        println!("FATAL: kernel heap initialization failed");
        println!("{BOOT_FAIL_MARKER}");
        halt_forever();
    }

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

    // Also verify ADR-0006 Invariant #2 & #5 live: if a framebuffer exists, its physical base
    // MUST fail closed in `direct_map.phys_to_virt`!
    if let Ok(mapped) = ctx.framebuffer
        && ctx
            .direct_map
            .phys_to_virt(PhysicalAddress::new(mapped.base_phys()))
            .is_some()
    {
        println!("FATAL: framebuffer physical range exposed in RAM direct map");
        println!("{BOOT_FAIL_MARKER}");
        halt_forever();
    }

    // SAFETY: `ctx.boot_info_virt` is mapped `ReadOnly` (`R--`, `NX`) in `direct_map`.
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
        "  frames after M1B+IST1 tables: free={} (allocated={} for tables/stacks/heap)",
        ctx.m1b_accounting.free,
        ctx.m1a_accounting.free - ctx.m1b_accounting.free
    );
    println!("MALRYNTH_M1B_VMEM_OK");

    println!("M1C exception handling:");
    println!(
        "  gdt={:#018x} tss={:#018x} idt={:#018x} (256 gates)",
        exc_tables.gdt_base, exc_tables.tss_base, exc_tables.idt_base
    );
    println!(
        "  ist1 double-fault stack: {:#018x}..{:#018x} (guarded)",
        DOUBLE_FAULT_STACK_BASE, exc_tables.ist1_stack_top
    );
    println!("  self-test: #BP (int3 -> iretq) 15-GPR + RIP + RSP preservation verified");
    println!("MALRYNTH_M1C_EXCEPTIONS_OK");

    // Mask firmware's I/O APIC entries before Local APIC validation opens the first IRQ window.
    // SAFETY: memory_boot mapped every MADT-discovered I/O APIC page as distinct uncached MMIO in
    // the active page tables, this is the only CPU, `RFLAGS.IF == 0`, and no route exists yet.
    if let Err(error) =
        unsafe { arch::x86_64::ioapic::mask_all_entries(&ctx.boot_madt, ctx.io_apic_mmio_virt) }
    {
        println!("FATAL: M1D I/O APIC masking failed: {error}");
        fatal_post_cr3_halt(
            "M1D I/O APIC MASKING FAILED",
            "INVALID MADT GSI/IOAPIC TOPOLOGY - SEE SERIAL",
        );
    }

    // SAFETY: M1C has installed the 256-entry IDT and guarded stacks, `RFLAGS.IF == 0`, every
    // I/O APIC entry is masked, and `ctx.xapic_mmio_virt` maps the 4 KiB `IA32_APIC_BASE` frame
    // `MmioUncached` disjoint from RAM.
    let m1d_time = match unsafe {
        arch::x86_64::apic::initialize_and_verify(
            ctx.max_phys_bits,
            ctx.xapic_mmio_virt,
            &ctx.boot_madt,
        )
    } {
        Ok(state) => state,
        Err(error) => {
            println!("FATAL: M1D local APIC / timer initialization failed: {error}");
            fatal_post_cr3_halt(
                "M1D LOCAL APIC / TIMER QUALIFICATION FAILED",
                "UNSUPPORTED OR INVALID INTERRUPT/TIMER HARDWARE - SEE SERIAL",
            );
        }
    };

    if let malrynth_kernel::interrupts::ApicOperatingMode::XApicMmio { phys_base } = m1d_time.mode
        && ctx
            .direct_map
            .phys_to_virt(PhysicalAddress::new(phys_base))
            .is_some()
    {
        println!("FATAL: Local APIC MMIO page exposed in RAM direct map");
        fatal_post_cr3_halt(
            "M1B/M1D DIRECT-MAP INVARIANT VIOLATION",
            "LOCAL APIC MMIO PAGE EXPOSED IN WB RAM DIRECT MAP",
        );
    }

    println!("M1D local APIC & monotonic time:");
    match m1d_time.mode {
        malrynth_kernel::interrupts::ApicOperatingMode::XApicMmio { phys_base } => {
            println!(
                "  lapic: mode=xAPIC phys={phys_base:#018x} mmio={:#018x} id={} ver={:#04x} max_lvt={} bsp={}",
                m1d_time.mmio_virt,
                m1d_time.apic_id,
                m1d_time.apic_version,
                m1d_time.max_lvt_entry,
                m1d_time.is_bsp
            );
        }
        malrynth_kernel::interrupts::ApicOperatingMode::X2ApicMsr => {
            println!(
                "  lapic: mode=x2APIC-MSR id={} ver={:#04x} max_lvt={} bsp={}",
                m1d_time.apic_id, m1d_time.apic_version, m1d_time.max_lvt_entry, m1d_time.is_bsp
            );
        }
    }
    println!(
        "  vectors: pic8259=0x20..0x2f(masked) timer=0x30 ioapic=0x31 error=0xfe spurious=0xff(EOI-iff-ISR)"
    );
    println!(
        "  clock: source={} tsc_hz={:?} lapic_timer_hz={:?} invariant_tsc={} spread_ppm={}",
        m1d_time.calibration.source.as_str(),
        m1d_time.calibration.tsc_hz,
        m1d_time.calibration.lapic_timer_hz,
        m1d_time.tsc_invariant,
        m1d_time.calibration.spread_ppm
    );
    println!(
        "  clock reference: lapic_source={} enumerated_lapic_hz={:?} pit_tsc_hz={:?} pit_lapic_hz={:?}",
        m1d_time.calibration.lapic_source.as_str(),
        m1d_time.calibration.enumerated_lapic_hz,
        m1d_time.calibration.pit_tsc_hz,
        m1d_time.calibration.pit_lapic_hz
    );
    println!(
        "  timer validation: delivered_irqs={} gpr15_irq_preserved=true eoi_isr_clear=true measured_ns={:?} nominal_ns={}",
        m1d_time.delivered_timer_irqs,
        m1d_time.measured_window_nanos,
        m1d_time.expected_window_nanos
    );
    println!("MALRYNTH_M1D_LOCAL_TIMER_OK");

    // Verify post-CR3 ACPI & I/O APIC direct-map invariants against `ctx.boot_madt` (already
    // validated pre-CR3 against `AcpiReclaimable | Reserved` firmware ownership without re-parsing
    // tables that may reside in `EFI_ACPI_MEMORY_NVS`).
    if ctx
        .direct_map
        .phys_to_virt_writable(PhysicalAddress::new(info.acpi_rsdp_phys))
        .is_some()
    {
        println!("FATAL: ACPI RSDP page exposed as writable in RAM direct map");
        fatal_post_cr3_halt(
            "M1B/M1E DIRECT-MAP INVARIANT VIOLATION",
            "ACPI RSDP PAGE EXPOSED AS WRITABLE IN DIRECT MAP",
        );
    }
    if ctx
        .direct_map
        .phys_to_virt(PhysicalAddress::new(info.acpi_rsdp_phys))
        .is_some()
    {
        let mut sig = [0u8; 8];
        for (idx, slot) in sig.iter_mut().enumerate() {
            let Some(byte_virt) = ctx
                .direct_map
                .phys_to_virt(PhysicalAddress::new(info.acpi_rsdp_phys + idx as u64))
            else {
                println!("FATAL: partial direct-map coverage across ACPI RSDP signature");
                fatal_post_cr3_halt(
                    "M1E ACPI DIRECT-MAP VERIFICATION FAILED",
                    "PARTIAL DIRECT-MAP COVERAGE ACROSS ACPI RSDP SIGNATURE",
                );
            };
            // SAFETY: `byte_virt` belongs to a validated `ReadOnly` (`R--`, `NX`) direct-map span.
            *slot = unsafe { (byte_virt.as_u64() as *const u8).read_volatile() };
        }
        if &sig != b"RSD PTR " {
            println!("FATAL: post-CR3 read-only direct-map RSDP signature mismatch");
            fatal_post_cr3_halt(
                "M1E ACPI DIRECT-MAP VERIFICATION FAILED",
                "POST-CR3 READ-ONLY RSDP SIGNATURE MISMATCH",
            );
        }
    }

    let madt = &ctx.boot_madt;
    for io_apic in madt.io_apics() {
        if ctx
            .direct_map
            .phys_to_virt(PhysicalAddress::new(io_apic.mmio_phys))
            .is_some()
        {
            println!(
                "FATAL: I/O APIC MMIO page {:#018x} exposed in RAM direct map",
                io_apic.mmio_phys
            );
            fatal_post_cr3_halt(
                "M1B/M1D DIRECT-MAP INVARIANT VIOLATION",
                "IOAPIC MMIO PAGE EXPOSED IN WB RAM DIRECT MAP",
            );
        }
    }

    println!("M1E ACPI MADT topology (validated, read-only firmware mapping):");
    println!(
        "  rsdp={:#018x} lapic={:#018x} legacy_pic={} local_apics={} io_apics={} source_overrides={} local_nmis={} skipped_unknown={}",
        info.acpi_rsdp_phys,
        madt.local_apic_phys,
        madt.has_legacy_8259_pic,
        madt.local_apics().len(),
        madt.io_apics().len(),
        madt.source_overrides().len(),
        madt.local_nmis().len(),
        madt.skipped_unknown_records
    );
    // SAFETY: memory_boot mapped every MADT-discovered I/O APIC page as uncached MMIO before
    // CR3, the IDT and Local APIC are active, and the routing routine masks all other entries.
    if let Err(error) = unsafe {
        arch::x86_64::ioapic::initialize_and_verify(madt, ctx.io_apic_mmio_virt, m1d_time.apic_id)
    } {
        println!("FATAL: M1D I/O APIC routing failed: {error}");
        fatal_post_cr3_halt(
            "M1D I/O APIC ROUTING QUALIFICATION FAILED",
            "INVALID MADT GSI/IOAPIC TOPOLOGY OR ROUTED IRQ TIMEOUT - SEE SERIAL",
        );
    }
    println!("MALRYNTH_M1D_IOAPIC_OK");
    println!("MALRYNTH_M1E_MADT_OK");

    report_framebuffer(info);
    match ctx.framebuffer {
        Ok(mapped) => {
            let geom = mapped.geometry();
            let snapshot = DiagnosticSnapshot {
                version: VERSION,
                build_identity: BUILD_IDENTITY,
                stage: "M1D + M1E (VMEM + EXC + LAPIC/IOAPIC + MADT)",
                cpu_vendor: cpu.vendor_str(),
                cpu_brand: cpu.brand_str(),
                max_phys_bits: cpu.max_phys_bits,
                represented_frames: ctx.m1b_accounting.total_represented,
                allocatable_frames: ctx.m1b_accounting.allocatable,
                reserved_frames: ctx.m1b_accounting.reserved,
                allocated_frames: ctx.m1b_accounting.allocated,
                free_frames: ctx.m1b_accounting.free,
                pml4_phys: ctx.pml4_phys.as_u64(),
                direct_map_ranges: ctx.direct_map.ranges().len(),
                heap_base: ctx.heap_base,
                heap_total_bytes: heap_after.total_bytes,
                heap_used_bytes: heap_after.used_bytes,
                fb_phys_base: mapped.base_phys(),
                fb_virt_base: mapped.virt_base(),
                exception_status: "ACTIVE (IDT 256 + LAPIC 0x30 + IOAPIC 0x31 + MADT OK)",
                final_result: if cfg!(feature = "panic-test") {
                    "PANIC-TEST INJECTION NEXT"
                } else if cfg!(feature = "fault-test") {
                    "FAULT-TEST INJECTION NEXT"
                } else {
                    "MALRYNTH_M0_BOOT_OK (M0 + M1A..M1E)"
                },
            };
            // SAFETY: `CR3` has switched to `ctx.pml4_phys`, where `mapped` was mapped `RW-` MMIO
            // disjoint from RAM, on a single CPU before interrupts.
            let mut sink = unsafe { MmioPixelSink::from_mapped(mapped) };
            render_boot_diagnostics(geom, &mut sink, &snapshot);
            println!(
                "framebuffer diagnostics: active ({}x{}, {}, phys {:#018x} -> mmio {:#018x})",
                geom.width(),
                geom.height(),
                geom.format_name(),
                mapped.base_phys(),
                mapped.virt_base()
            );
        }
        Err(reason) => {
            println!("framebuffer diagnostics: inactive ({reason})");
        }
    }

    println!("boot services exited");
    report_image_extent(info);
    println!("kernel entered successfully");

    #[cfg(feature = "panic-test")]
    {
        println!();
        println!("panic-test: deliberately panicking to exercise the panic path");
        provoke_panic();
    }

    #[cfg(all(not(feature = "panic-test"), feature = "fault-test"))]
    {
        println!();
        let fault_case = option_env!("MALRYNTH_FAULT_CASE").unwrap_or("unmapped");
        arch::x86_64::exceptions::trigger_fault_case(fault_case, info);
    }

    #[cfg(not(any(feature = "panic-test", feature = "fault-test")))]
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
    let format = match PixelFormat::try_from(fb.format) {
        Ok(PixelFormat::Bgrx8888) => "BGRX8888",
        Ok(PixelFormat::Rgbx8888) => "RGBX8888",
        Ok(PixelFormat::None) => "none",
        Err(()) => {
            println!(
                "framebuffer rejected (invalid pixel format code {})",
                fb.format
            );
            return;
        }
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

static PANIC_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    if PANIC_IN_PROGRESS.swap(true, Ordering::AcqRel) {
        println!();
        println!("KERNEL PANIC (NESTED)");
        println!("{BOOT_FAIL_MARKER}");
        halt_forever();
    }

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

    let backtrace = debug::capture();

    if let Some(mapped) = claim_fatal_framebuffer() {
        let loc = info.location().map(|l| (l.file(), l.line(), l.column()));
        // SAFETY: `mapped` was published after `CR3` switched to `pml4_phys` and
        // `claim_fatal_framebuffer` guarantees one-shot non-reentrant access.
        let mut sink = unsafe { MmioPixelSink::from_mapped(mapped) };
        render_panic_banner(mapped.geometry(), &mut sink, loc);
    }

    debug::print(&backtrace);

    println!("{BOOT_FAIL_MARKER}");
    halt_forever();
}
