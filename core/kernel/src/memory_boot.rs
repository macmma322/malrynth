//! Early-boot binding from the loader ABI to M1A physical ownership, M1B virtual memory, and
//! the explicitly mapped GOP diagnostic framebuffer.

use crate::println;
use core::mem::{align_of, size_of};
use malrynth_abi::{
    BOOTSTRAP_IDENTITY_LIMIT, BootInfo, MAX_FIRMWARE_MEMORY_REGIONS, MAX_KERNEL_SEGMENTS,
    MemoryKind, MemoryRegion,
};
use malrynth_kernel::acpi::{
    AcpiError, AcpiPhysicalReader, MAX_ACPI_TABLE_BYTES, MAX_MADT_IO_APICS, MadtTopology,
    discover_madt_phys_with_scratch, parse_madt_bytes, parse_rsdp, read_validated_sdt,
    validate_firmware_table_ownership, validate_mmio_aperture_non_ram,
};
use malrynth_kernel::framebuffer::{
    FramebufferError, MappedFramebuffer, PhysicalFramebuffer, ReservedFramebuffer,
};
use malrynth_kernel::memory::{
    Accounting, AddressSpace, BitmapAllocator, CanonicalRegion, DOUBLE_FAULT_STACK_BASE,
    DOUBLE_FAULT_STACK_SIZE, DirectMapTable, FrameRange, FrameSource, KERNEL_HEAP_BASE,
    KERNEL_HEAP_INITIAL_SIZE, KERNEL_STACK_GUARD_SIZE, KERNEL_STACK_SIZE, KERNEL_STACK_WINDOW_BASE,
    MAX_RAW_REGIONS, MMIO_WINDOW_LIMIT, MapError, MappingPermissions, OwnershipKind, PAGE_SIZE,
    PageTable, PageTableMemory, PagingError, PhysicalAddress, PhysicalAliasRun, PhysicalFrame,
    RawRegion, ValidatedSegment, VirtualAddress, canonicalize, metadata_frames_required,
    select_metadata_range_below, validate_kernel_segments,
};

const MAX_FIRMWARE_REGIONS: usize = MAX_FIRMWARE_MEMORY_REGIONS;
const MAX_ENDPOINTS: usize = MAX_RAW_REGIONS * 2;
const MAX_CANONICAL_REGIONS: usize = MAX_ENDPOINTS;
const MAX_ALIAS_RUNS: usize = 1024;
const SELF_CHECK_FRAMES: usize = 32;
const BOOTSTRAP_LIMIT_FRAME: u64 = BOOTSTRAP_IDENTITY_LIMIT / PAGE_SIZE;

const EMPTY_RAW: RawRegion = RawRegion {
    start: 0,
    len: 0,
    kind: OwnershipKind::Reserved,
};
const EMPTY_CANONICAL: CanonicalRegion = CanonicalRegion {
    frames: FrameRange {
        start: PhysicalFrame::from_number(0),
        end: PhysicalFrame::from_number(0),
    },
    kind: OwnershipKind::Reserved,
};

static mut RAW_REGIONS: [RawRegion; MAX_RAW_REGIONS] = [EMPTY_RAW; MAX_RAW_REGIONS];
static mut ENDPOINTS: [u64; MAX_ENDPOINTS] = [0; MAX_ENDPOINTS];
static mut CANONICAL_REGIONS: [CanonicalRegion; MAX_CANONICAL_REGIONS] =
    [EMPTY_CANONICAL; MAX_CANONICAL_REGIONS];
static mut ALIAS_RUNS: [PhysicalAliasRun; MAX_ALIAS_RUNS] =
    [PhysicalAliasRun::EMPTY; MAX_ALIAS_RUNS];
static mut DIRECT_MAP: DirectMapTable = DirectMapTable::new();

#[derive(Clone, Copy, Debug)]
pub(crate) enum BootMemoryError {
    BadRegionCount,
    BadRegionPointer,
    BadRegionKind,
    RegionBytesOverflow,
    BootstrapIdentityExceeded,
    BootInfoOwnershipConflict,
    Map(MapError),
    MetadataAddressOverflow,
    MetadataWordOverflow,
    SelfCheckAllocation,
    SelfCheckReserved,
    SelfCheckDuplicate,
    SelfCheckFree,
    SelfCheckAccounting,
    Paging(PagingError),
    MissingDirectMapForBootInfo,
    MissingWritableDirectMapForMetadata,
    OutOfFramesForStackOrHeap,
    Acpi(AcpiError),
}

impl core::fmt::Display for BootMemoryError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Map(error) => write!(formatter, "map error: {error:?}"),
            Self::Paging(error) => write!(formatter, "paging error: {error:?}"),
            Self::Acpi(error) => write!(formatter, "ACPI error: {error:?}"),
            other => write!(formatter, "{other:?}"),
        }
    }
}

impl From<MapError> for BootMemoryError {
    fn from(error: MapError) -> Self {
        Self::Map(error)
    }
}

impl From<PagingError> for BootMemoryError {
    fn from(error: PagingError) -> Self {
        Self::Paging(error)
    }
}

impl From<AcpiError> for BootMemoryError {
    fn from(error: AcpiError) -> Self {
        Self::Acpi(error)
    }
}

struct BootstrapFrameSource<'a, 'b> {
    allocator: &'a mut BitmapAllocator<'b>,
}

impl FrameSource for BootstrapFrameSource<'_, '_> {
    fn alloc_frame(&mut self) -> Option<PhysicalFrame> {
        self.allocator.allocate_below(BOOTSTRAP_LIMIT_FRAME)
    }
}

struct IdentityTableMemory;

struct IdentityAcpiReader<'a> {
    canonical: &'a [CanonicalRegion],
}

impl AcpiPhysicalReader for IdentityAcpiReader<'_> {
    fn read_physical(&self, phys_addr: u64, dst: &mut [u8]) -> Result<(), AcpiError> {
        if dst.is_empty() {
            return Ok(());
        }
        let end = phys_addr
            .checked_add(dst.len() as u64)
            .ok_or(AcpiError::InvalidPhysicalAddress)?;
        if end > BOOTSTRAP_IDENTITY_LIMIT {
            return Err(AcpiError::PhysicalReadFailed);
        }
        validate_firmware_table_ownership(phys_addr, dst.len() as u64, self.canonical)?;
        // SAFETY: the bootstrap identity map covers the checked span, ownership validation
        // accepted only firmware-reserved pages, and dst is a valid output slice.
        unsafe {
            core::ptr::copy_nonoverlapping(phys_addr as *const u8, dst.as_mut_ptr(), dst.len());
        }
        Ok(())
    }
}

fn discover_boot_madt(
    rsdp_phys: u64,
    max_phys_bits: u8,
    canonical: &[CanonicalRegion],
) -> Result<MadtTopology, BootMemoryError> {
    if rsdp_phys == 0 {
        return Err(AcpiError::InvalidPhysicalAddress.into());
    }
    let reader = IdentityAcpiReader { canonical };
    let rsdp = parse_rsdp(rsdp_phys, max_phys_bits, &reader)?;
    let mut scratch = [0u8; MAX_ACPI_TABLE_BYTES];
    let madt_phys = discover_madt_phys_with_scratch(&rsdp, max_phys_bits, &reader, &mut scratch)?;
    let (_, madt_bytes) = read_validated_sdt(madt_phys, max_phys_bits, &reader, &mut scratch)?;
    Ok(parse_madt_bytes(madt_bytes, max_phys_bits)?)
}

// SAFETY: before switching `CR3` to the Malrynth-owned tables, `.text.boot` identity-maps
// `0..4 GiB` and `BootstrapFrameSource` constrains every allocated page-table frame `< 4 GiB`.
unsafe impl PageTableMemory for IdentityTableMemory {
    fn table_ref(&self, table_phys: PhysicalAddress) -> &PageTable {
        assert!(
            table_phys.as_u64() + PAGE_SIZE <= BOOTSTRAP_IDENTITY_LIMIT,
            "pre-CR3 table_ref exceeded 4 GiB bootstrap identity map"
        );
        // SAFETY: `< 4 GiB` identity-mapped and exclusively owned 4 KiB-aligned `PageTable`.
        unsafe { &*(table_phys.as_u64() as *const PageTable) }
    }

    fn table_mut(&mut self, table_phys: PhysicalAddress) -> &mut PageTable {
        assert!(
            table_phys.as_u64() + PAGE_SIZE <= BOOTSTRAP_IDENTITY_LIMIT,
            "pre-CR3 table_mut exceeded 4 GiB bootstrap identity map"
        );
        // SAFETY: `< 4 GiB` identity-mapped and exclusively owned 4 KiB-aligned `PageTable`.
        unsafe { &mut *(table_phys.as_u64() as *mut PageTable) }
    }
}

/// Result of M1A + M1B + M1C setup ready to activate `CR3` and guarded stacks.
pub(crate) struct PreparedVirtualMemory {
    pub(crate) pml4_phys: PhysicalAddress,
    pub(crate) stack_top: u64,
    pub(crate) ist1_stack_top: u64,
    pub(crate) heap_base: u64,
    pub(crate) heap_size: u64,
    pub(crate) boot_info_phys: u64,
    pub(crate) boot_info_virt: u64,
    pub(crate) canonical_count: usize,
    pub(crate) metadata_start: u64,
    pub(crate) one_bitmap_bytes: usize,
    pub(crate) bitmap_words: usize,
    pub(crate) direct_map: &'static DirectMapTable,
    pub(crate) framebuffer: Result<MappedFramebuffer, FramebufferError>,
    pub(crate) xapic_mmio_virt: Option<u64>,
    pub(crate) io_apic_mmio_virt: [Option<u64>; MAX_MADT_IO_APICS],
    pub(crate) boot_madt: MadtTopology,
    pub(crate) m1a_accounting: Accounting,
    pub(crate) m1b_accounting: Accounting,
    pub(crate) leaf_count: usize,
    pub(crate) segment_count: usize,
    pub(crate) max_phys_bits: u8,
}

pub(crate) fn initialize(
    info: &BootInfo,
    boot_info_phys: u64,
    max_phys_bits: u8,
) -> Result<PreparedVirtualMemory, BootMemoryError> {
    let boot_info_end = boot_info_phys
        .checked_add(size_of::<BootInfo>() as u64)
        .ok_or(BootMemoryError::BootstrapIdentityExceeded)?;
    if boot_info_end > BOOTSTRAP_IDENTITY_LIMIT {
        return Err(BootMemoryError::BootstrapIdentityExceeded);
    }

    let firmware_count =
        usize::try_from(info.regions_len).map_err(|_| BootMemoryError::BadRegionCount)?;
    if firmware_count == 0 || firmware_count > MAX_FIRMWARE_REGIONS {
        return Err(BootMemoryError::BadRegionCount);
    }
    if info.regions_phys == 0
        || !(info.regions_phys as usize).is_multiple_of(align_of::<MemoryRegion>())
    {
        return Err(BootMemoryError::BadRegionPointer);
    }
    let region_bytes = firmware_count
        .checked_mul(size_of::<MemoryRegion>())
        .ok_or(BootMemoryError::RegionBytesOverflow)?;
    let regions_end = info
        .regions_phys
        .checked_add(region_bytes as u64)
        .ok_or(BootMemoryError::RegionBytesOverflow)?;
    if regions_end > BOOTSTRAP_IDENTITY_LIMIT {
        return Err(BootMemoryError::BootstrapIdentityExceeded);
    }

    // SAFETY: `info.regions_phys..regions_end` was verified non-null, aligned, non-overflowing,
    // and strictly within `.text.boot`'s `0..4 GiB` identity map.
    let firmware = unsafe {
        core::slice::from_raw_parts(info.regions_phys as *const MemoryRegion, firmware_count)
    };

    // SAFETY: early boot runs on one CPU before interrupts; these fixed .bss arrays have
    // no other references.
    let raw = unsafe {
        core::slice::from_raw_parts_mut((&raw mut RAW_REGIONS).cast::<RawRegion>(), MAX_RAW_REGIONS)
    };
    let mut raw_count = 0usize;
    for region in firmware {
        let kind = MemoryKind::try_from(region.kind).map_err(|_| BootMemoryError::BadRegionKind)?;
        raw[raw_count] = RawRegion {
            start: region.start_phys,
            len: region.len,
            kind: match kind {
                MemoryKind::Usable => OwnershipKind::Usable,
                MemoryKind::Reserved => OwnershipKind::Reserved,
                MemoryKind::KernelImage => OwnershipKind::KernelImage,
                MemoryKind::BootInfo => OwnershipKind::BootInfo,
                MemoryKind::UefiRuntime => OwnershipKind::UefiRuntime,
                MemoryKind::AcpiReclaimable => OwnershipKind::AcpiReclaimable,
            },
        };
        raw_count += 1;
    }

    raw[raw_count] = RawRegion {
        start: 0,
        len: 4096,
        kind: OwnershipKind::Reserved,
    };
    raw_count += 1;
    raw[raw_count] = RawRegion {
        start: boot_info_phys,
        len: size_of::<BootInfo>() as u64,
        kind: OwnershipKind::BootInfo,
    };
    raw_count += 1;
    raw[raw_count] = RawRegion {
        start: info.regions_phys,
        len: region_bytes as u64,
        kind: OwnershipKind::BootInfo,
    };
    raw_count += 1;
    raw[raw_count] = RawRegion {
        start: info.kernel_phys_base,
        len: info.kernel_size,
        kind: OwnershipKind::KernelImage,
    };
    raw_count += 1;

    let (endpoints, canonical, alias_runs, direct_map) = early_buffers();
    let mut canonical_count = canonicalize(&raw[..raw_count], endpoints, canonical)?;

    // Parse MADT and validate both `IA32_APIC_BASE` and every MADT-reported I/O APIC MMIO page
    // *before* inserting `Reserved` overrides so malformed firmware tables cannot reclassify RAM,
    // `BootInfo`, or `KernelImage` pages as uncached MMIO. The GOP framebuffer is not in this map
    // yet, so a malformed GOP range cannot affect either step.
    let boot_madt = discover_boot_madt(
        info.acpi_rsdp_phys,
        max_phys_bits,
        &canonical[..canonical_count],
    )?;
    let xapic_phys = crate::arch::x86_64::apic::probe_xapic_mmio_phys(max_phys_bits);
    if let Some(apic_phys_base) = xapic_phys {
        validate_mmio_aperture_non_ram(
            apic_phys_base,
            max_phys_bits,
            &canonical[..canonical_count],
        )?;
    }
    for io_apic in boot_madt.io_apics() {
        validate_mmio_aperture_non_ram(
            io_apic.mmio_phys,
            max_phys_bits,
            &canonical[..canonical_count],
        )?;
        if xapic_phys == Some(io_apic.mmio_phys) {
            return Err(AcpiError::DuplicateOrConflictingEntry.into());
        }
    }

    // Reserve slots for `xapic_phys` (0..=1), `boot_madt.io_apics()` (0..=8), `Framebuffer` (+1),
    // AND `AllocatorMetadata` (+1).
    let extra_regions = usize::from(xapic_phys.is_some()) + boot_madt.io_apics().len() + 2;
    if raw_count + extra_regions > MAX_RAW_REGIONS {
        return Err(BootMemoryError::BadRegionCount);
    }
    let device_mmio_start = raw_count;
    if let Some(apic_phys_base) = xapic_phys {
        raw[raw_count] = RawRegion {
            start: apic_phys_base,
            len: PAGE_SIZE,
            kind: OwnershipKind::Reserved,
        };
        raw_count += 1;
    }
    for io_apic in boot_madt.io_apics() {
        raw[raw_count] = RawRegion {
            start: io_apic.mmio_phys,
            len: PAGE_SIZE,
            kind: OwnershipKind::Reserved,
        };
        raw_count += 1;
    }
    // `canonical` still excludes the framebuffer, so this is a real check of what it would cover.
    // A refused framebuffer is dropped here and boot continues on serial only.
    let admitted_framebuffer = PhysicalFramebuffer::admit(
        info,
        &canonical[..canonical_count],
        &raw[device_mmio_start..raw_count],
    );
    if let Ok(framebuffer) = admitted_framebuffer {
        raw[raw_count] = RawRegion {
            start: framebuffer.page_start_phys(),
            len: framebuffer.mapped_page_bytes(),
            kind: OwnershipKind::Framebuffer,
        };
        raw_count += 1;
    }
    canonical_count = canonicalize(&raw[..raw_count], endpoints, canonical)?;
    let managed_frames = canonical[..canonical_count]
        .iter()
        .filter(|region| region.kind == OwnershipKind::Usable)
        .try_fold(0u64, |total, region| total.checked_add(region.frames.len()))
        .ok_or(MapError::NoUsableMemory)?;
    let metadata_frames = metadata_frames_required(managed_frames)?;
    let metadata = select_metadata_range_below(
        &canonical[..canonical_count],
        metadata_frames,
        BOOTSTRAP_LIMIT_FRAME,
    )?;
    let metadata_start = metadata
        .start
        .start_address()
        .ok_or(BootMemoryError::MetadataAddressOverflow)?
        .as_u64();
    let metadata_len = metadata_frames
        .checked_mul(4096)
        .ok_or(BootMemoryError::MetadataAddressOverflow)?;
    if metadata_start
        .checked_add(metadata_len)
        .is_none_or(|end| end > BOOTSTRAP_IDENTITY_LIMIT)
    {
        return Err(BootMemoryError::BootstrapIdentityExceeded);
    }

    raw[raw_count] = RawRegion {
        start: metadata_start,
        len: metadata_len,
        kind: OwnershipKind::AllocatorMetadata,
    };
    raw_count += 1;
    canonical_count = canonicalize(&raw[..raw_count], endpoints, canonical)?;

    let final_managed_frames = canonical[..canonical_count]
        .iter()
        .filter(|region| region.kind == OwnershipKind::Usable)
        .try_fold(0u64, |total, region| total.checked_add(region.frames.len()))
        .ok_or(MapError::NoUsableMemory)?;
    let words_u64 = final_managed_frames.div_ceil(64);
    let words = usize::try_from(words_u64).map_err(|_| BootMemoryError::MetadataWordOverflow)?;
    let one_bitmap_bytes = words
        .checked_mul(size_of::<u64>())
        .ok_or(BootMemoryError::MetadataWordOverflow)?;
    let total_bitmap_bytes = one_bitmap_bytes
        .checked_mul(2)
        .ok_or(BootMemoryError::MetadataWordOverflow)?;
    if total_bitmap_bytes as u64 > metadata_len {
        return Err(BootMemoryError::MetadataWordOverflow);
    }

    // SAFETY: canonicalization selected this `< 4 GiB` identity-mapped, page-aligned usable RAM
    // and reserved it as AllocatorMetadata before any allocator became active.
    let (available, allocated) = unsafe {
        core::ptr::write_bytes(metadata_start as *mut u8, 0, metadata_len as usize);
        let available = core::slice::from_raw_parts_mut(metadata_start as *mut u64, words);
        let allocated = core::slice::from_raw_parts_mut(
            (metadata_start as usize + one_bitmap_bytes) as *mut u64,
            words,
        );
        (available, allocated)
    };
    let mut allocator = BitmapAllocator::new(&canonical[..canonical_count], available, allocated)?;
    let baseline = allocator.accounting();

    let mut sample = [PhysicalFrame::from_number(0); SELF_CHECK_FRAMES];
    for index in 0..SELF_CHECK_FRAMES {
        let frame = allocator
            .allocate()
            .ok_or(BootMemoryError::SelfCheckAllocation)?;
        if allocator.is_reserved(frame) {
            return Err(BootMemoryError::SelfCheckReserved);
        }
        if sample[..index].contains(&frame) {
            return Err(BootMemoryError::SelfCheckDuplicate);
        }
        sample[index] = frame;
    }
    for frame in sample {
        allocator
            .free(frame)
            .map_err(|_| BootMemoryError::SelfCheckFree)?;
    }
    if allocator.accounting() != baseline {
        return Err(BootMemoryError::SelfCheckAccounting);
    }

    println!("M1A physical memory:");
    println!("  raw descriptors: {firmware_count} (complete)");
    println!("  canonical ranges: {canonical_count}");
    println!(
        "  metadata: {:#018x}..{:#018x} ({} frames, {} bytes bitmap payload)",
        metadata_start,
        metadata_start + metadata_len,
        metadata_frames,
        total_bitmap_bytes
    );
    println!(
        "  frames: represented={} allocatable={} reserved={} allocated={} free={}",
        baseline.total_represented,
        baseline.allocatable,
        baseline.reserved,
        baseline.allocated,
        baseline.free
    );
    println!("  allocator self-check: {SELF_CHECK_FRAMES} unique frames, accounting restored");
    println!("MALRYNTH_M1A_MEMORY_OK");

    // ---- M1B: Build Malrynth-owned 4-level page tables ------------------------------------
    let canonical_slice = &canonical[..canonical_count];
    if !is_boot_info_exclusively_owned(
        boot_info_phys,
        size_of::<BootInfo>() as u64,
        canonical_slice,
    ) {
        return Err(BootMemoryError::BootInfoOwnershipConflict);
    }

    direct_map.populate_from_canonical(canonical_slice)?;
    direct_map.include_read_only_span(boot_info_phys, size_of::<BootInfo>() as u64)?;
    let boot_info_virt = direct_map
        .phys_to_virt(PhysicalAddress::new(boot_info_phys))
        .ok_or(BootMemoryError::MissingDirectMapForBootInfo)?
        .as_u64();

    let mut table_mem = IdentityTableMemory;
    let mut space = {
        let mut frame_src = BootstrapFrameSource {
            allocator: &mut allocator,
        };
        AddressSpace::new_with_phys_bits(&mut frame_src, &mut table_mem, max_phys_bits)?
    };

    // 1. Validate and map higher-half kernel PT_LOAD segments with strict W^X permissions.
    let seg_count = usize::try_from(info.kernel_segment_count)
        .map_err(|_| PagingError::InvalidKernelSegment)?;
    if seg_count == 0 || seg_count > info.kernel_segments.len() {
        return Err(PagingError::InvalidKernelSegment.into());
    }
    let mut validated_segments = [ValidatedSegment::EMPTY; MAX_KERNEL_SEGMENTS];
    let mapped_segments = validate_kernel_segments(
        &info.kernel_segments[..seg_count],
        info.kernel_phys_base,
        info.kernel_size,
        &mut validated_segments,
    )?;
    for seg in &validated_segments[..mapped_segments] {
        let mut frame_src = BootstrapFrameSource {
            allocator: &mut allocator,
        };
        space.map_range(
            seg.virt_start,
            seg.phys_start,
            seg.byte_len,
            seg.perms,
            &mut frame_src,
            &mut table_mem,
        )?;
    }

    // 2. Map RAM-only physical direct map (ADR-0006; excludes KernelImage, Framebuffer, & dead loader pages).
    {
        let mut frame_src = BootstrapFrameSource {
            allocator: &mut allocator,
        };
        space.map_direct_ram(direct_map, &mut frame_src, &mut table_mem)?;
    }

    // 3. Map guarded higher-half kernel stack (guard below and above left unmapped).
    let stack_base = KERNEL_STACK_WINDOW_BASE + KERNEL_STACK_GUARD_SIZE;
    let stack_pages = KERNEL_STACK_SIZE / PAGE_SIZE;
    for page_idx in 0..stack_pages {
        let frame = allocator
            .allocate_below(BOOTSTRAP_LIMIT_FRAME)
            .ok_or(BootMemoryError::OutOfFramesForStackOrHeap)?;
        let phys = frame
            .start_address()
            .ok_or(PagingError::InvalidPhysicalAddress)?;
        let virt = VirtualAddress::new(stack_base + page_idx * PAGE_SIZE)
            .ok_or(PagingError::InvalidVirtualAddress)?;
        let mut frame_src = BootstrapFrameSource {
            allocator: &mut allocator,
        };
        space.map_4k(
            virt,
            phys,
            MappingPermissions::ReadWrite,
            &mut frame_src,
            &mut table_mem,
        )?;
    }
    let stack_top = stack_base + KERNEL_STACK_SIZE;

    // 3b. Map dedicated M1C guarded double-fault stack (`IST1`, 16 KiB, flanked by unmapped guard pages).
    let ist1_pages = DOUBLE_FAULT_STACK_SIZE / PAGE_SIZE;
    for page_idx in 0..ist1_pages {
        let frame = allocator
            .allocate_below(BOOTSTRAP_LIMIT_FRAME)
            .ok_or(BootMemoryError::OutOfFramesForStackOrHeap)?;
        let phys = frame
            .start_address()
            .ok_or(PagingError::InvalidPhysicalAddress)?;
        let virt = VirtualAddress::new(DOUBLE_FAULT_STACK_BASE + page_idx * PAGE_SIZE)
            .ok_or(PagingError::InvalidVirtualAddress)?;
        let mut frame_src = BootstrapFrameSource {
            allocator: &mut allocator,
        };
        space.map_4k(
            virt,
            phys,
            MappingPermissions::ReadWrite,
            &mut frame_src,
            &mut table_mem,
        )?;
    }
    let ist1_stack_top = DOUBLE_FAULT_STACK_BASE + DOUBLE_FAULT_STACK_SIZE;

    // 4. Map bounded initial kernel heap (with 4 KiB unmapped guard pages before and after).
    let heap_base = KERNEL_HEAP_BASE + PAGE_SIZE;
    let heap_pages = KERNEL_HEAP_INITIAL_SIZE / PAGE_SIZE;
    for page_idx in 0..heap_pages {
        let frame = allocator
            .allocate_below(BOOTSTRAP_LIMIT_FRAME)
            .ok_or(BootMemoryError::OutOfFramesForStackOrHeap)?;
        let phys = frame
            .start_address()
            .ok_or(PagingError::InvalidPhysicalAddress)?;
        let virt = VirtualAddress::new(heap_base + page_idx * PAGE_SIZE)
            .ok_or(PagingError::InvalidVirtualAddress)?;
        let mut frame_src = BootstrapFrameSource {
            allocator: &mut allocator,
        };
        space.map_4k(
            virt,
            phys,
            MappingPermissions::ReadWrite,
            &mut frame_src,
            &mut table_mem,
        )?;
    }

    // 5. Map mandatory MMIO before the optional framebuffer, so the framebuffer cannot starve it of
    //    page-table frames. I/O APIC pages follow below the Local APIC page.
    //
    // 5a. Map 4 KiB Local APIC register frame (`IA32_APIC_BASE`) as `MmioUncached` at the top of
    //     the Explicit MMIO Window (`0xFFFF_EFFF_FFFF_F000`), disjoint from RAM and GOP MMIO.
    let xapic_mmio_virt = if let Some(apic_phys_base) = xapic_phys {
        let lapic_virt = VirtualAddress::new(MMIO_WINDOW_LIMIT - PAGE_SIZE)
            .ok_or(PagingError::InvalidVirtualAddress)?;
        let mut frame_src = BootstrapFrameSource {
            allocator: &mut allocator,
        };
        space.map_4k(
            lapic_virt,
            PhysicalAddress::new(apic_phys_base),
            MappingPermissions::MmioUncached,
            &mut frame_src,
            &mut table_mem,
        )?;
        Some(lapic_virt.as_u64())
    } else {
        None
    };

    let mut io_apic_mmio_virt = [None; MAX_MADT_IO_APICS];
    for (index, io_apic) in boot_madt.io_apics().iter().enumerate() {
        let page_offset = (index as u64) + if xapic_phys.is_some() { 2 } else { 1 };
        let virt_raw = MMIO_WINDOW_LIMIT
            .checked_sub(PAGE_SIZE * page_offset)
            .ok_or(PagingError::InvalidVirtualAddress)?;
        let virt = VirtualAddress::new(virt_raw).ok_or(PagingError::InvalidVirtualAddress)?;
        let mut frame_src = BootstrapFrameSource {
            allocator: &mut allocator,
        };
        space.map_4k(
            virt,
            PhysicalAddress::new(io_apic.mmio_phys),
            MappingPermissions::MmioUncached,
            &mut frame_src,
            &mut table_mem,
        )?;
        io_apic_mmio_virt[index] = Some(virt.as_u64());
    }

    // 6. Map the admitted GOP framebuffer into the disjoint Explicit MMIO Window. A missing,
    //    refused, or unmappable framebuffer yields `Err(FramebufferError)` and boot continues on
    //    serial, as on headless servers and `-vga none` QEMU runs.
    let framebuffer = admitted_framebuffer
        .and_then(|_| ReservedFramebuffer::validate(info, canonical_slice))
        .and_then(|reserved| {
            let mut frame_src = BootstrapFrameSource {
                allocator: &mut allocator,
            };
            MappedFramebuffer::map_into_mmio(
                reserved,
                &mut space,
                direct_map,
                &mut frame_src,
                &mut table_mem,
            )
        });

    // 7. Audit all page-table invariants (hierarchical W^X, MAXPHYADDR, empty lower half, AND
    //    cross-alias physical-frame permissions & cache consistency) before CR3 switch.
    let leaf_count = space.audit_invariants_with_scratch(&table_mem, true, alias_runs)?;
    let m1b_accounting = allocator.accounting();

    Ok(PreparedVirtualMemory {
        pml4_phys: space.root_phys(),
        stack_top,
        ist1_stack_top,
        heap_base,
        heap_size: KERNEL_HEAP_INITIAL_SIZE,
        boot_info_phys,
        boot_info_virt,
        canonical_count,
        metadata_start,
        one_bitmap_bytes,
        bitmap_words: words,
        direct_map,
        framebuffer,
        xapic_mmio_virt,
        io_apic_mmio_virt,
        boot_madt,
        m1a_accounting: baseline,
        m1b_accounting,
        leaf_count,
        segment_count: mapped_segments,
        max_phys_bits,
    })
}

fn is_boot_info_exclusively_owned(
    base_phys: u64,
    byte_len: u64,
    canonical: &[CanonicalRegion],
) -> bool {
    let Some(end_phys) = base_phys.checked_add(byte_len) else {
        return false;
    };
    let Some(start_aligned) = PhysicalAddress::new(base_phys).align_down(PAGE_SIZE) else {
        return false;
    };
    let Some(end_aligned) = PhysicalAddress::new(end_phys).checked_align_up(PAGE_SIZE) else {
        return false;
    };
    let Some(start_frame) = PhysicalFrame::from_address(start_aligned) else {
        return false;
    };
    let Some(end_frame) = PhysicalFrame::from_address(end_aligned) else {
        return false;
    };
    let mut cursor = start_frame.number();
    for region in canonical {
        if region.frames.end.number() <= cursor {
            continue;
        }
        if region.frames.start.number() > cursor || region.kind != OwnershipKind::BootInfo {
            return false;
        }
        if region.frames.end.number() >= end_frame.number() {
            return true;
        }
        cursor = region.frames.end.number();
    }
    false
}

/// Reconstructs [`BitmapAllocator`] against the RAM-only direct map *after* `CR3` has switched.
///
/// # Safety
///
/// Must be called once after `CR3` has been switched to `ctx.pml4_phys`.
pub(crate) unsafe fn bind_post_vmem_allocator(
    ctx: &PreparedVirtualMemory,
) -> Result<BitmapAllocator<'static>, BootMemoryError> {
    let dm_avail_addr = ctx
        .direct_map
        .phys_to_virt_writable(PhysicalAddress::new(ctx.metadata_start))
        .ok_or(BootMemoryError::MissingWritableDirectMapForMetadata)?
        .as_u64();
    let dm_alloc_addr = dm_avail_addr + ctx.one_bitmap_bytes as u64;
    // SAFETY: `CR3` already activates `ctx.pml4_phys`, where `AllocatorMetadata` is mapped `RW-`.
    let (dm_available, dm_allocated) = unsafe {
        (
            core::slice::from_raw_parts_mut(dm_avail_addr as *mut u64, ctx.bitmap_words),
            core::slice::from_raw_parts_mut(dm_alloc_addr as *mut u64, ctx.bitmap_words),
        )
    };
    // SAFETY: `CANONICAL_REGIONS` sits in higher-half `.bss` and is immutable after `initialize()`.
    let canonical_slice = unsafe {
        core::slice::from_raw_parts(
            (&raw const CANONICAL_REGIONS).cast::<CanonicalRegion>(),
            ctx.canonical_count,
        )
    };
    Ok(BitmapAllocator::from_existing(
        canonical_slice,
        dm_available,
        dm_allocated,
        ctx.m1b_accounting,
    )?)
}

fn early_buffers() -> (
    &'static mut [u64],
    &'static mut [CanonicalRegion],
    &'static mut [PhysicalAliasRun],
    &'static mut DirectMapTable,
) {
    // SAFETY: called once during single-core early boot; no aliases exist.
    unsafe {
        let dm_ptr = &raw mut DIRECT_MAP;
        (
            core::slice::from_raw_parts_mut((&raw mut ENDPOINTS).cast::<u64>(), MAX_ENDPOINTS),
            core::slice::from_raw_parts_mut(
                (&raw mut CANONICAL_REGIONS).cast::<CanonicalRegion>(),
                MAX_CANONICAL_REGIONS,
            ),
            core::slice::from_raw_parts_mut(
                (&raw mut ALIAS_RUNS).cast::<PhysicalAliasRun>(),
                MAX_ALIAS_RUNS,
            ),
            &mut *dm_ptr,
        )
    }
}
