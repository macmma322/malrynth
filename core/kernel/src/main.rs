//! The Malrynth kernel — M1A physical-memory ownership.
//!
//! # Scope of the current stage
//!
//! M1A proves that the kernel can validate the handoff, canonicalize physical ownership, reserve
//! allocator metadata, run deterministic frame allocation self-checks, and report diagnostics.
//!
//! There is deliberately no page-table owner, interrupt handling, scheduler, process model,
//! filesystem, network stack, or graphics here. Those are later M1–M6 stages.
//!
//! # State on entry
//!
//! * Long mode (64-bit), CPL 0, interrupts disabled by the loader.
//! * Identity-mapped address space inherited from UEFI; the kernel runs at the physical
//!   address it was linked for. M1 replaces this with page tables Malrynth builds itself.
//! * `ExitBootServices` has been called; no firmware boot services remain callable.
//! * `rdi` holds a `*const BootInfo` per the SysV AMD64 calling convention.

#![no_std]
#![no_main]
#![forbid(unsafe_op_in_unsafe_fn)]
#![deny(missing_docs)]

mod arch;
mod debug;
mod memory_boot;
mod serial;

use arch::x86_64::halt_forever;
use core::panic::PanicInfo;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use malrynth_abi::{BootInfo, KERNEL_PHYS_BASE, PixelFormat};
use malrynth_kernel::framebuffer::{
    DiagnosticSnapshot, MmioPixelSink, ValidatedFramebuffer, render_boot_diagnostics,
    render_panic_banner,
};

/// Kernel version, sourced from the crate manifest so it cannot drift from Cargo.
const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "-dev");

/// Emitted on the success path and asserted verbatim by the boot smoke test.
///
/// The test must never pass merely because QEMU exited. It passes only if this exact
/// string is observed on the serial console.
///
/// Gated out under `panic-test`, where the kernel is expected to panic and must never be
/// able to emit a success marker even by accident.
#[cfg(not(feature = "panic-test"))]
const BOOT_OK_MARKER: &str = "MALRYNTH_M0_BOOT_OK";

/// Emitted on any fault path so the smoke test can fail fast rather than wait for timeout.
const BOOT_FAIL_MARKER: &str = "MALRYNTH_M0_BOOT_FAIL";

unsafe extern "C" {
    /// Start of `.bss`, provided by the linker script.
    static __bss_start: u8;
    /// End of `.bss`, provided by the linker script.
    static __bss_end: u8;
    /// Start of the kernel image, provided by the linker script.
    static __kernel_start: u8;
    /// End of the kernel image, provided by the linker script.
    static __kernel_end: u8;
}

/// Atomic early-boot framebuffer diagnostic state so the panic handler can safely render
/// a panic banner without locking or allocating.
static FB_READY: AtomicBool = AtomicBool::new(false);
static FB_BASE_PHYS: AtomicU64 = AtomicU64::new(0);
static FB_SIZE: AtomicU64 = AtomicU64::new(0);
static FB_WIDTH: AtomicU32 = AtomicU32::new(0);
static FB_HEIGHT: AtomicU32 = AtomicU32::new(0);
static FB_STRIDE_PX: AtomicU32 = AtomicU32::new(0);
static FB_FORMAT: AtomicU32 = AtomicU32::new(0);

fn publish_panic_framebuffer(fb: ValidatedFramebuffer) {
    let format_code = match fb.format() {
        PixelFormat::None => 0,
        PixelFormat::Bgrx8888 => 1,
        PixelFormat::Rgbx8888 => 2,
    };
    FB_BASE_PHYS.store(fb.base_phys(), Ordering::Relaxed);
    FB_SIZE.store(fb.size(), Ordering::Relaxed);
    FB_WIDTH.store(fb.width(), Ordering::Relaxed);
    FB_HEIGHT.store(fb.height(), Ordering::Relaxed);
    FB_STRIDE_PX.store(fb.stride_px(), Ordering::Relaxed);
    FB_FORMAT.store(format_code, Ordering::Relaxed);
    FB_READY.store(true, Ordering::Release);
}

fn load_panic_framebuffer() -> Option<ValidatedFramebuffer> {
    if !FB_READY.load(Ordering::Acquire) {
        return None;
    }
    let format = match FB_FORMAT.load(Ordering::Relaxed) {
        1 => PixelFormat::Bgrx8888,
        2 => PixelFormat::Rgbx8888,
        _ => return None,
    };
    ValidatedFramebuffer::validate_raw(&malrynth_abi::Framebuffer {
        base_phys: FB_BASE_PHYS.load(Ordering::Relaxed),
        size: FB_SIZE.load(Ordering::Relaxed),
        width: FB_WIDTH.load(Ordering::Relaxed),
        height: FB_HEIGHT.load(Ordering::Relaxed),
        stride_px: FB_STRIDE_PX.load(Ordering::Relaxed),
        format,
    })
    .ok()
}

/// The Malrynth kernel entry point.
///
/// Placed in `.text.entry` so the linker script can guarantee it sits at the very start of
/// the text segment, keeping the entry address stable and easy to verify in a disassembly.
///
/// # Safety
///
/// Called exactly once by Malrynth Boot with a valid `BootInfo` pointer, on a single CPU,
/// with interrupts disabled. It never returns.
#[unsafe(no_mangle)]
#[unsafe(link_section = ".text.entry")]
pub unsafe extern "sysv64" fn _start(boot_info: *const BootInfo) -> ! {
    // The loader does not zero .bss, so the kernel must do it before touching any static.
    // SAFETY: single-threaded entry; the symbols come from the linker script and bound a
    // region that belongs exclusively to this image.
    unsafe { zero_bss() };

    // SAFETY: first code to touch the UART, on the single early-boot execution context.
    unsafe { serial::init() };

    println!();
    println!("MALRYNTH KERNEL");
    println!("version: {VERSION}");
    println!("arch: x86_64");
    println!("boot: UEFI");
    println!();

    // Refuse to proceed on a handoff we do not understand. A silent mismatch here would
    // produce a kernel reading arbitrary memory as structured data.
    if boot_info.is_null() {
        println!("FATAL: boot info pointer is null");
        println!("{BOOT_FAIL_MARKER}");
        halt_forever();
    }

    // SAFETY: the loader allocated this block in BootInfo-typed memory that survives
    // ExitBootServices, and guarantees it outlives the kernel. Non-null was just checked.
    let info = unsafe { &*boot_info };

    if !info.is_valid() {
        println!(
            "FATAL: boot info rejected (magic={:#018x} version={} size={})",
            info.magic, info.abi_version, info.struct_size
        );
        println!("{BOOT_FAIL_MARKER}");
        halt_forever();
    }

    // The kernel is not relocatable at M0; if the loader placed it elsewhere, every
    // absolute address in this image is wrong and continuing would corrupt memory.
    if info.kernel_phys_base != KERNEL_PHYS_BASE {
        println!(
            "FATAL: kernel loaded at {:#018x}, linked for {KERNEL_PHYS_BASE:#018x}",
            info.kernel_phys_base
        );
        println!("{BOOT_FAIL_MARKER}");
        halt_forever();
    }

    let memory_state = match memory_boot::initialize(info) {
        Ok(state) => state,
        Err(error) => {
            println!("FATAL: physical-memory initialization rejected: {error}");
            println!("{BOOT_FAIL_MARKER}");
            halt_forever();
        }
    };
    report_framebuffer(info);
    match memory_state.framebuffer {
        Ok(fb) => {
            let snapshot = DiagnosticSnapshot {
                version: VERSION,
                stage: "M1A (PHYSICAL MEMORY)",
                represented_frames: memory_state.accounting.total_represented,
                allocatable_frames: memory_state.accounting.allocatable,
                reserved_frames: memory_state.accounting.reserved,
                free_frames: memory_state.accounting.free,
                acpi_rsdp_phys: info.acpi_rsdp_phys,
            };
            // SAFETY: `memory_boot::initialize` proved `[fb.base_phys, fb.base_phys + fb.size)`
            // is exclusively reserved as `OwnershipKind::Framebuffer`, and early boot runs on
            // one CPU under UEFI's identity mapping with no other writer.
            let mut sink = unsafe { MmioPixelSink::new(fb) };
            render_boot_diagnostics(fb, &mut sink, &snapshot);
            publish_panic_framebuffer(fb);
            let fmt_name = match fb.format() {
                PixelFormat::Bgrx8888 => "BGRX8888",
                PixelFormat::Rgbx8888 => "RGBX8888",
                PixelFormat::None => "none",
            };
            println!(
                "framebuffer diagnostics: active ({}x{}, {})",
                fb.width(),
                fb.height(),
                fmt_name
            );
        }
        Err(reason) => {
            println!("framebuffer diagnostics: inactive ({reason})");
        }
    }

    // The loader calls ExitBootServices before entering the kernel, so reaching this point
    // at all is the proof. It is reported here because the kernel owns the console.
    println!("boot services exited");

    report_image_extent(info);

    println!("kernel entered successfully");

    // The panic path is a correctness-critical path that is never exercised by a healthy
    // boot, so it is tested deliberately rather than assumed to work. Enabled only by the
    // `panic-test` cargo feature, which is never set for a shipped kernel.
    #[cfg(feature = "panic-test")]
    {
        println!();
        println!("panic-test: deliberately panicking to exercise the panic path");
        provoke_panic();
    }

    // M0 terminates here by design. M1 replaces this with physical memory management,
    // paging, exceptions, interrupts, timers and SMP bring-up.
    #[cfg(not(feature = "panic-test"))]
    {
        println!();
        println!("{BOOT_OK_MARKER}");
        halt_forever();
    }
}

/// Reports the framebuffer, if the loader discovered one.
///
/// Early diagnostics validate and render a fixed-grid status view after M1A reservation;
/// full graphics and composition belong to M6.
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

/// Reports where the kernel image actually landed, for size budgeting and symbolisation.
fn report_image_extent(info: &BootInfo) {
    // Only the addresses of these linker-defined symbols are taken, never their contents,
    // so no unsafe is required: `&raw const` does not read the (nonexistent) value.
    let (start, end) = (
        (&raw const __kernel_start) as u64,
        (&raw const __kernel_end) as u64,
    );
    println!(
        "kernel image: {:#018x}..{:#018x} ({} KiB, {} KiB loaded)",
        start,
        end,
        (end - start) / 1024,
        info.kernel_size / 1024
    );
}

/// Calls through two frames so the test backtrace has something to walk.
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
    // SAFETY: the linker script places `__bss_start`/`__bss_end` around a contiguous
    // region owned solely by this image. Writing zeroes over it is the defined
    // initialisation of `.bss`, and no static has been read yet per the fn contract.
    unsafe {
        let start = (&raw const __bss_start) as *mut u8;
        let end = &raw const __bss_end;
        let len = end as usize - start as usize;
        core::ptr::write_bytes(start, 0, len);
    }
}

/// Kernel panic handler.
///
/// Prints the panic location and message to serial, emits the failure marker so CI fails
/// immediately rather than on timeout, and halts. It must not allocate, must not unwind,
/// and must not itself panic.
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

    if let Some(fb) = load_panic_framebuffer() {
        let loc = info.location().map(|l| (l.file(), l.line(), l.column()));
        // SAFETY: published only after exclusive framebuffer reservation succeeded; early boot
        // is single-CPU and halts immediately after panic output.
        let mut sink = unsafe { MmioPixelSink::new(fb) };
        render_panic_banner(fb, &mut sink, loc);
    }

    // Captured at handler entry, before any printing perturbs the stack, so the trace
    // reflects the panic site rather than the panic handler's own frames.
    debug::print(&backtrace);

    println!("{BOOT_FAIL_MARKER}");
    halt_forever();
}
