//! Malrynth Boot (`malboot`) — the UEFI loader.
//!
//! # Responsibility
//!
//! `malboot` is the only Malrynth component permitted to call UEFI boot services. It:
//!
//! 1. reads the kernel ELF image from the EFI System Partition,
//! 2. places it at the fixed physical address the kernel was linked for,
//! 3. discovers the framebuffer and the ACPI RSDP,
//! 4. allocates the [`BootInfo`] handoff block in memory that survives the handoff,
//! 5. calls `ExitBootServices`, taking ownership of the machine from the firmware,
//! 6. normalises the final UEFI memory map into the Malrynth memory-region format,
//! 7. enters the kernel and never returns.
//!
//! # Boundary
//!
//! Everything firmware-shaped stops here. The kernel never sees a UEFI type, a UEFI
//! calling convention, or a UEFI memory-type number — only [`malrynth_abi`]. That is what
//! makes UEFI a *supported boot environment* rather than part of Malrynth's architecture,
//! and it is what will let a non-UEFI boot path be added later without touching the kernel.
//!
//! # Ordering constraint
//!
//! All allocation must happen **before** `ExitBootServices`. After that call, no firmware
//! service exists, so the `BootInfo` block and the memory-region array are allocated in
//! advance and only *filled in* afterwards.

#![no_main]
#![no_std]
#![forbid(unsafe_op_in_unsafe_fn)]

extern crate alloc;

use alloc::vec::Vec;
use core::mem::size_of;
use malboot::{
    MEMORY_MAP_HEADROOM, MemoryMapError, RawMemoryRegion, elf, memory_map_fits,
    normalise_memory_regions,
};
use malrynth_abi::{
    BOOT_ABI_VERSION, BOOT_MAGIC, BOOTSTRAP_IDENTITY_LIMIT, BootInfo, Framebuffer,
    KERNEL_BOOTSTRAP_MAX_SPAN, KERNEL_PHYS_BASE, KERNEL_VIRT_BASE, KernelEntry, KernelSegment,
    MAX_FIRMWARE_MEMORY_REGIONS, MAX_KERNEL_SEGMENTS, MemoryKind, MemoryRegion, PixelFormat,
};
use uefi::boot::{self, AllocateType, MemoryType};
use uefi::mem::memory_map::MemoryMap;
use uefi::prelude::*;
use uefi::proto::console::gop::{GraphicsOutput, PixelFormat as GopFormat};
use uefi::{Status, cstr16};

/// Where the kernel image is expected on the EFI System Partition.
const KERNEL_PATH: &uefi::CStr16 = cstr16!("\\malrynth\\kernel.elf");

/// Upper bound on `PT_LOAD` segments.
const MAX_LOAD_SEGMENTS: usize = MAX_KERNEL_SEGMENTS;
/// Upper bound on the physical kernel span before Malrynth-owned page tables exist.
const MAX_KERNEL_PHYS_SPAN: u64 = 4 * 1024 * 1024;

/// Upper bound on normalised memory regions handed to the kernel.
///
/// Sourced directly from [`malrynth_abi::MAX_FIRMWARE_MEMORY_REGIONS`] (`512`) so `malboot`
/// and `memory_boot` never drift. A map that does not fit is **refused, never truncated**: a
/// short region array would tell the kernel that physical memory it cannot see does not exist.
const MAX_MEMORY_REGIONS: usize = MAX_FIRMWARE_MEMORY_REGIONS;

#[entry]
fn main() -> Status {
    uefi::helpers::init().expect("UEFI helper initialisation failed");

    uefi::println!("Malrynth Boot v{} (UEFI x86_64)", env!("CARGO_PKG_VERSION"));

    match boot_malrynth() {
        // `Infallible` is uninhabited: this arm is unreachable by construction.
        Ok(never) => match never {},
        Err(status) => {
            uefi::println!("malboot: FATAL: {status:?}");
            uefi::println!("MALRYNTH_M0_BOOT_FAIL");
            status
        }
    }
}

/// Loads and enters the kernel. Returns only on failure.
fn boot_malrynth() -> Result<core::convert::Infallible, Status> {
    // ---- 0. Verify CPU paging prerequisites before ExitBootServices ---------------
    verify_cpu_paging_contract()?;

    // ---- 1. Read the kernel image from the ESP ------------------------------------
    let kernel_bytes = read_kernel_image()?;
    if kernel_bytes.len() > elf::MAX_KERNEL_FILE_SIZE {
        uefi::println!(
            "malboot: kernel.elf exceeds the {} MiB file limit",
            elf::MAX_KERNEL_FILE_SIZE / (1024 * 1024)
        );
        return Err(Status::LOAD_ERROR);
    }
    uefi::println!("malboot: kernel.elf loaded, {} bytes", kernel_bytes.len());

    // ---- 2. Parse and place the kernel --------------------------------------------
    let image = elf::ElfImage::parse(&kernel_bytes).map_err(|e| {
        uefi::println!("malboot: ELF rejected: {e:?}");
        Status::LOAD_ERROR
    })?;

    let mut segments = [elf::LoadSegment {
        vaddr: 0,
        paddr: 0,
        file_offset: 0,
        file_size: 0,
        mem_size: 0,
        flags: 0,
    }; MAX_LOAD_SEGMENTS];
    let segment_count = image.load_segments(&mut segments).map_err(|e| {
        uefi::println!("malboot: bad program headers: {e:?}");
        Status::LOAD_ERROR
    })?;
    let segments = &segments[..segment_count];

    let (low, high) = elf::image_phys_extent(segments).map_err(|error| {
        uefi::println!("malboot: invalid kernel physical extent: {error:?}");
        Status::LOAD_ERROR
    })?;
    if low != KERNEL_PHYS_BASE {
        uefi::println!(
            "malboot: kernel physical base {low:#x}, expected {KERNEL_PHYS_BASE:#x} -- \
             loader and kernel disagree"
        );
        return Err(Status::LOAD_ERROR);
    }
    if high > BOOTSTRAP_IDENTITY_LIMIT {
        uefi::println!(
            "malboot: kernel physical end {high:#x} exceeds bootstrap 4 GiB limit {BOOTSTRAP_IDENTITY_LIMIT:#x}"
        );
        return Err(Status::LOAD_ERROR);
    }
    if high
        .checked_sub(low)
        .is_none_or(|span| span > MAX_KERNEL_PHYS_SPAN)
    {
        uefi::println!(
            "malboot: kernel physical span exceeds {} MiB limit",
            MAX_KERNEL_PHYS_SPAN / (1024 * 1024)
        );
        return Err(Status::LOAD_ERROR);
    }
    let mut high_phys_base: Option<u64> = None;
    for seg in segments {
        if seg.vaddr >= KERNEL_VIRT_BASE {
            let v_end = seg
                .vaddr
                .checked_add(seg.mem_size)
                .ok_or(Status::LOAD_ERROR)?;
            if v_end > KERNEL_VIRT_BASE + KERNEL_BOOTSTRAP_MAX_SPAN {
                uefi::println!(
                    "malboot: higher-half segment {:#x}..{v_end:#x} exceeds 2 MiB bootstrap window",
                    seg.vaddr
                );
                return Err(Status::LOAD_ERROR);
            }
            let virt_off = seg.vaddr - KERNEL_VIRT_BASE;
            let inferred_base = seg.paddr.checked_sub(virt_off).ok_or(Status::LOAD_ERROR)?;
            match high_phys_base {
                None => high_phys_base = Some(inferred_base),
                Some(expected) if expected == inferred_base => {}
                Some(_) => {
                    uefi::println!(
                        "malboot: higher-half segment {:#x} violates linear bootstrap delta",
                        seg.vaddr
                    );
                    return Err(Status::LOAD_ERROR);
                }
            }
        } else if seg.vaddr != seg.paddr {
            uefi::println!(
                "malboot: pre-higher-half bootstrap segment must be identity-mapped (vaddr {:#x}, paddr {:#x})",
                seg.vaddr,
                seg.paddr
            );
            return Err(Status::LOAD_ERROR);
        }
    }
    if high_phys_base.is_none() {
        uefi::println!("malboot: kernel ELF contains no higher-half PT_LOAD segments");
        return Err(Status::LOAD_ERROR);
    }
    let entry_phys = elf::entry_phys_address(segments, image.entry).map_err(|e| {
        uefi::println!("malboot: invalid entry point {:#x}: {e:?}", image.entry);
        Status::LOAD_ERROR
    })?;
    if image.entry >= KERNEL_VIRT_BASE || entry_phys != image.entry {
        uefi::println!(
            "malboot: entry must be an identity-mapped bootstrap address (vaddr {:#x}, phys {entry_phys:#x})",
            image.entry
        );
        return Err(Status::LOAD_ERROR);
    }

    let image_size = high - low;
    let page_count = pages_for(image_size);

    // Allocate the exact physical span requested by the kernel ELF using `LOADER_CODE` so UEFI
    // never merges adjacent `LOADER_DATA` `BootInfo` allocations into the kernel descriptor.
    boot::allocate_pages(
        AllocateType::Address(low),
        MemoryType::LOADER_CODE,
        page_count,
    )
    .map_err(|e| {
        uefi::println!(
            "malboot: firmware refused {page_count} pages at {low:#x}: {:?}",
            e.status()
        );
        e.status()
    })?;

    // SAFETY: the firmware just granted exclusive ownership of `page_count` pages starting
    // at `low`, and every segment lies inside `[low, high)` by construction of
    // `image_phys_extent`. The destination cannot overlap `kernel_bytes`, which the firmware
    // allocated separately.
    unsafe {
        core::ptr::write_bytes(low as *mut u8, 0, page_count * 4096);
        for segment in segments {
            let src = image
                .segment_bytes(segment)
                .map_err(|_| Status::LOAD_ERROR)?;
            core::ptr::copy_nonoverlapping(src.as_ptr(), segment.paddr as *mut u8, src.len());
            // Bytes between file_size and mem_size (.bss) are already zero from above.
        }
    }
    uefi::println!(
        "malboot: kernel placed at phys {low:#x}..{high:#x} ({} KiB), entry phys {entry_phys:#x} (vaddr {:#x})",
        image_size / 1024,
        image.entry
    );

    // ---- 3. Discover firmware-provided facts --------------------------------------
    let framebuffer = discover_framebuffer();
    let rsdp = find_acpi_rsdp();

    // ---- 4. Pre-allocate the handoff block (must precede ExitBootServices) ---------
    let regions_ptr = allocate_zeroed::<MemoryRegion>(MAX_MEMORY_REGIONS)?;
    let info_ptr = allocate_zeroed::<BootInfo>(1)?;

    let system_table = uefi::table::system_table_raw().map_or(0, |p| p.as_ptr() as u64);

    // ---- 4b. Pre-flight the memory map WHILE THE CONSOLE STILL EXISTS -------------
    // The handoff array is fixed size, so an oversized firmware map must be refused. It has
    // to be refused *here*: after ExitBootServices there is no console, so a refusal there
    // could not be printed, could not emit the failure marker, and would leave the boot to
    // be diagnosed as an unexplained timeout.
    //
    // The count seen now is not the count seen at ExitBootServices -- reading the map
    // allocates, and freeing that allocation and exiting boot services both perturb the map
    // again -- so the verdict is taken with headroom. See `malboot::MEMORY_MAP_HEADROOM`.
    let preflight = boot::memory_map(MemoryType::LOADER_DATA).map_err(|e| {
        uefi::println!("malboot: cannot read memory map: {:?}", e.status());
        e.status()
    })?;
    let observed = preflight.len();
    drop(preflight);
    if let Err(error) = memory_map_fits(observed, MAX_MEMORY_REGIONS, MEMORY_MAP_HEADROOM) {
        uefi::println!(
            "malboot: {} -- {observed} descriptors, capacity {MAX_MEMORY_REGIONS}, \
             {MEMORY_MAP_HEADROOM} reserved for churn",
            error.describe()
        );
        return Err(Status::BUFFER_TOO_SMALL);
    }

    uefi::println!("malboot: exiting boot services");

    // ---- 5. Point of no return ----------------------------------------------------
    // After this call no UEFI service exists: no allocation, no console, no `println!`.
    // Everything below operates only on memory allocated above.
    //
    // SAFETY: all firmware-owned resources this loader opened have been dropped, and no
    // further boot service is invoked after this point.
    let memory_map = unsafe { boot::exit_boot_services(Some(MemoryType::LOADER_DATA)) };

    // ---- 6. Normalise the memory map ----------------------------------------------
    // SAFETY: `regions_ptr` was allocated for MAX_MEMORY_REGIONS entries and zeroed; it
    // lives in LOADER_DATA, which survives ExitBootServices.
    let regions = unsafe { core::slice::from_raw_parts_mut(regions_ptr, MAX_MEMORY_REGIONS) };
    let (region_count, usable_bytes) = match normalise_memory_map(&memory_map, regions, low, high) {
        Ok(normalised) => normalised,
        // Unreachable in practice: 4b already proved the map fits with MEMORY_MAP_HEADROOM
        // descriptors to spare, and the arithmetic cases require a firmware map that
        // describes impossible addresses.
        //
        // It is handled rather than propagated because propagating is actively wrong here.
        // `?` would unwind to `main`, which would `println!` to a console that no longer
        // exists and then return a Status to firmware that is no longer there. Halting is
        // the only defined action left. It is deliberately NOT a fall-through into the
        // kernel: entering with a short region array is the exact failure this refuses.
        Err(_) => halt_forever(),
    };

    // ---- 7. Fill the handoff block and enter the kernel ---------------------------
    let mut abi_segments = [KernelSegment::EMPTY; MAX_KERNEL_SEGMENTS];
    for (idx, seg) in segments.iter().enumerate() {
        abi_segments[idx] = KernelSegment {
            virt_addr: seg.vaddr,
            phys_addr: seg.paddr,
            mem_size: seg.mem_size,
            flags: seg.flags,
            _reserved: 0,
        };
    }

    let info = BootInfo {
        magic: BOOT_MAGIC,
        abi_version: BOOT_ABI_VERSION,
        struct_size: size_of::<BootInfo>() as u32,
        regions_phys: regions_ptr as u64,
        regions_len: region_count as u64,
        usable_bytes,
        framebuffer_present: u32::from(framebuffer.is_some()),
        _pad0: 0,
        framebuffer: framebuffer.unwrap_or(Framebuffer {
            base_phys: 0,
            size: 0,
            width: 0,
            height: 0,
            stride_px: 0,
            format: PixelFormat::None.into(),
        }),
        kernel_phys_base: low,
        kernel_size: image_size,
        uefi_system_table_phys: system_table,
        acpi_rsdp_phys: rsdp,
        kernel_virt_base: KERNEL_VIRT_BASE,
        kernel_segment_count: segments.len() as u32,
        _pad1: 0,
        kernel_segments: abi_segments,
    };

    // SAFETY: `info_ptr` is a valid, zeroed, correctly aligned allocation for one
    // `BootInfo` in LOADER_DATA memory, which outlives this loader.
    unsafe { core::ptr::write(info_ptr, info) };

    // SAFETY: `entry_phys` is the placed physical address of the ELF entry point inside a
    // verified executable `PT_LOAD` segment, and the kernel declares `KernelEntry`.
    let entry: KernelEntry = unsafe { core::mem::transmute(entry_phys as *const ()) };
    // SAFETY: `info_ptr` points to a fully initialized `< 4 GiB` `BootInfo` block in surviving
    // `LOADER_DATA` memory after `ExitBootServices`, on the single bootstrap CPU.
    unsafe { entry(info_ptr as u64) }
}

/// Reads `\malrynth\kernel.elf` from the volume this loader was booted from.
fn read_kernel_image() -> Result<Vec<u8>, Status> {
    let fs = boot::get_image_file_system(boot::image_handle()).map_err(|e| {
        uefi::println!("malboot: cannot open boot filesystem: {:?}", e.status());
        e.status()
    })?;

    uefi::fs::FileSystem::new(fs)
        .read(uefi::fs::Path::new(KERNEL_PATH))
        .map_err(|e| {
            uefi::println!("malboot: cannot read {KERNEL_PATH}: {e:?}");
            Status::NOT_FOUND
        })
}

/// Allocates `count` zeroed, aligned `T` in `< 4 GiB` memory that survives `ExitBootServices`
/// and remains visible in the kernel `.boot` physical trampoline identity map.
fn allocate_zeroed<T>(count: usize) -> Result<*mut T, Status> {
    let bytes = size_of::<T>()
        .checked_mul(count)
        .ok_or(Status::INVALID_PARAMETER)?;
    let pages = pages_for(bytes as u64);
    let ptr = boot::allocate_pages(
        AllocateType::MaxAddress(0xFFFF_FFFF),
        MemoryType::LOADER_DATA,
        pages,
    )
    .map_err(|e| {
        uefi::println!(
            "malboot: allocation of {bytes} bytes failed: {:?}",
            e.status()
        );
        e.status()
    })?;

    // SAFETY: the firmware granted at least `bytes` bytes at `ptr`. Page allocations are
    // 4096-byte aligned, which satisfies the alignment of every type used here.
    unsafe {
        core::ptr::write_bytes(ptr.as_ptr(), 0, pages * 4096);
    }
    Ok(ptr.as_ptr().cast())
}

/// Number of 4 KiB pages required to hold `bytes`.
const fn pages_for(bytes: u64) -> usize {
    bytes.div_ceil(4096) as usize
}

/// Converts the final UEFI memory map into Malrynth memory regions.
///
/// Runs **after** `ExitBootServices`, so it must not allocate, log, or call any service.
/// Returns the number of regions written and the total usable byte count.
///
/// The error is deliberately a `MemoryMapError` rather than a `Status`: a `Status` implies it
/// can be handed back to firmware, and by the time this runs there is no firmware to hand it
/// to. The caller has exactly one defined response, and it is not to return.
fn normalise_memory_map(
    memory_map: &impl MemoryMap,
    out: &mut [MemoryRegion],
    kernel_start: u64,
    kernel_end: u64,
) -> Result<(usize, u64), MemoryMapError> {
    let regions = memory_map.entries().map(|descriptor| {
        let start = descriptor.phys_start;
        let kind = match descriptor.ty {
            MemoryType::CONVENTIONAL => MemoryKind::Usable,
            MemoryType::BOOT_SERVICES_CODE | MemoryType::BOOT_SERVICES_DATA => MemoryKind::Reserved,
            MemoryType::LOADER_CODE | MemoryType::LOADER_DATA => MemoryKind::BootInfo,
            MemoryType::RUNTIME_SERVICES_CODE | MemoryType::RUNTIME_SERVICES_DATA => {
                MemoryKind::UefiRuntime
            }
            MemoryType::ACPI_RECLAIM => MemoryKind::AcpiReclaimable,
            _ => MemoryKind::Reserved,
        };
        RawMemoryRegion {
            start_phys: start,
            page_count: descriptor.page_count,
            kind,
        }
    });
    normalise_memory_regions(regions, out, kernel_start, kernel_end)
}

/// Stops this CPU permanently.
///
/// The only defined response to a failure discovered after `ExitBootServices`: there is no
/// console to report on and no firmware to return to. Interrupts are masked first so that a
/// pending interrupt cannot resume execution into a kernel that was never entered.
fn halt_forever() -> ! {
    loop {
        // SAFETY: `cli` and `hlt` are valid at CPL 0, which is where the loader runs, and
        // neither touches memory. Halting is the intended terminal state.
        unsafe {
            core::arch::asm!("cli", "hlt", options(nomem, nostack, preserves_flags));
        }
    }
}

/// Queries the Graphics Output Protocol for a linear framebuffer.
///
/// Returns `None` if no GOP is present, which is a legitimate configuration (a headless
/// server, or QEMU with `-display none`). M0 reports the framebuffer and never draws to it.
fn discover_framebuffer() -> Option<Framebuffer> {
    let handle = boot::get_handle_for_protocol::<GraphicsOutput>().ok()?;
    let mut gop = boot::open_protocol_exclusive::<GraphicsOutput>(handle).ok()?;

    let mode = gop.current_mode_info();
    let (width, height) = mode.resolution();
    let format = match mode.pixel_format() {
        GopFormat::Bgr => PixelFormat::Bgrx8888,
        GopFormat::Rgb => PixelFormat::Rgbx8888,
        // BitMask and BltOnly have no linear layout Malrynth can describe yet.
        _ => return None,
    };

    let mut fb = gop.frame_buffer();
    Some(Framebuffer {
        base_phys: fb.as_mut_ptr() as u64,
        size: fb.size() as u64,
        width: width as u32,
        height: height as u32,
        stride_px: mode.stride() as u32,
        format: format.into(),
    })
}

fn cpuid_leaf(leaf: u32) -> (u32, u32, u32, u32) {
    let (eax, ebx, ecx, edx): (u32, u32, u32, u32);
    // SAFETY: `cpuid` is deterministic CPU identification; `rbx` is preserved via `r9`
    // because LLVM reserves `rbx` across inline assembly on x86-64.
    unsafe {
        core::arch::asm!(
            "mov r9, rbx",
            "cpuid",
            "mov {ebx_out:e}, ebx",
            "mov rbx, r9",
            inout("eax") leaf => eax,
            ebx_out = out(reg) ebx,
            inout("ecx") 0u32 => ecx,
            out("edx") edx,
            out("r9") _,
            options(nomem, nostack, preserves_flags),
        );
    }
    (eax, ebx, ecx, edx)
}

/// Verifies that the CPU supports NX (`IA32_EFER.NXE`) and is currently in 4-level paging
/// (`CR4.LA57 == 0`) rather than 5-level paging before `ExitBootServices`, while a refusal
/// can still be printed cleanly to the UEFI console.
fn verify_cpu_paging_contract() -> Result<(), Status> {
    let cr4: u64;
    // SAFETY: reading `CR4` at CPL 0 has no side effects.
    unsafe {
        core::arch::asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
    }
    if (cr4 & (1 << 12)) != 0 {
        uefi::println!(
            "malboot: firmware entered in 5-level paging (CR4.LA57=1); M1B requires 4-level paging"
        );
        return Err(Status::UNSUPPORTED);
    }

    let (max_ext, _, _, _) = cpuid_leaf(0x8000_0000);
    if max_ext < 0x8000_0001 {
        uefi::println!("malboot: CPU lacks extended CPUID leaf 0x80000001 required for NX check");
        return Err(Status::UNSUPPORTED);
    }
    let (_, _, _, ext_edx) = cpuid_leaf(0x8000_0001);
    if (ext_edx & (1 << 20)) == 0 {
        uefi::println!("malboot: CPU lacks NX (Execute-Disable) capability required by M1B W^X");
        return Err(Status::UNSUPPORTED);
    }
    Ok(())
}

/// Locates the ACPI 2.0+ RSDP in the UEFI configuration table.
///
/// M0 records the address and does not parse it; ACPI enumeration is M4. Capturing it now
/// costs nothing and avoids needing the firmware alive later to find it.
fn find_acpi_rsdp() -> u64 {
    uefi::system::with_config_table(|entries| {
        entries
            .iter()
            .find(|entry| entry.guid == uefi::table::cfg::ConfigTableEntry::ACPI2_GUID)
            .map_or(0, |entry| entry.address as u64)
    })
}
