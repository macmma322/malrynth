//! Hardware-independent 4-level page-table model, hierarchical W^X enforcement, cross-alias
//! physical permission auditing, segment validation, and RAM-only direct map.
//!
//! Designed per ADR-0004 (`AddressSpace` per-root isolation), ADR-0006 (RAM-only physical
//! direct map), and ADR-0007 (`PROPOSED` higher-half virtual address space layout). All mapping
//! logic, hierarchical effective permission computation, physical cross-alias checks, segment
//! page-sharing validation, and direct-map exclusion rules are unit-tested on the host.

use super::{
    CanonicalRegion, LARGE_PAGE_SIZE, OwnershipKind, PAGE_SIZE, PhysicalAddress, PhysicalFrame,
    VirtualAddress,
};
use malrynth_abi::{
    BOOTSTRAP_IDENTITY_LIMIT, KERNEL_BOOTSTRAP_MAX_SPAN, KERNEL_VIRT_BASE, KernelSegment,
    MAX_KERNEL_SEGMENTS,
};

/// Base of the RAM-only physical direct map (`PML4[256..384]`, 64 TiB window).
pub const DIRECT_MAP_BASE: u64 = 0xFFFF_8000_0000_0000;
/// Exclusive upper bound of the RAM-only physical direct map.
pub const DIRECT_MAP_LIMIT: u64 = 0xFFFF_C000_0000_0000;

/// Base of the kernel heap window (`PML4[384..448]`).
pub const KERNEL_HEAP_BASE: u64 = 0xFFFF_C000_0000_0000;
/// Initial M1B mapped heap size (1 MiB, flanked by unmapped guard pages).
pub const KERNEL_HEAP_INITIAL_SIZE: u64 = 1024 * 1024;

/// Base of the guarded kernel stack window (`PML4[448..464]`).
pub const KERNEL_STACK_WINDOW_BASE: u64 = 0xFFFF_E000_0000_0000;
/// Guard page bytes below and above each kernel stack.
pub const KERNEL_STACK_GUARD_SIZE: u64 = 4 * PAGE_SIZE;
/// Mapped boot kernel stack bytes (64 KiB).
pub const KERNEL_STACK_SIZE: u64 = 64 * 1024;
/// Base of the dedicated M1C guarded double-fault IST stack (`RW-`, `NX`).
pub const DOUBLE_FAULT_STACK_BASE: u64 =
    KERNEL_STACK_WINDOW_BASE + KERNEL_STACK_GUARD_SIZE * 2 + KERNEL_STACK_SIZE;
/// Mapped dedicated M1C double-fault stack bytes (16 KiB, flanked by guard pages).
pub const DOUBLE_FAULT_STACK_SIZE: u64 = 16 * 1024;

/// Base of the explicit MMIO window (`PML4[464..480]`).
pub const MMIO_WINDOW_BASE: u64 = 0xFFFF_E800_0000_0000;
/// Exclusive upper bound of the explicit MMIO window (8 TiB).
pub const MMIO_WINDOW_LIMIT: u64 = 0xFFFF_F000_0000_0000;

/// Base of the higher-half kernel image (`PML4[511]`, top 2 GiB).
pub const KERNEL_IMAGE_BASE: u64 = 0xFFFF_FFFF_8000_0000;

/// Architectural maximum physical address width in x86-64 PTEs (`52` bits).
pub const ARCH_MAX_PHYS_BITS: u8 = 52;

const ENTRY_COUNT: usize = 512;
const ADDR_MASK: u64 = 0x000F_FFFF_FFFF_F000;
const GIB_PAGE_SIZE: u64 = 1 << 30;

/// x86-64 4-level page-table entry flags.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PageFlags(u64);

impl PageFlags {
    /// Entry is valid for translation.
    pub const PRESENT: Self = Self(1 << 0);
    /// Page or table allows writes.
    pub const WRITABLE: Self = Self(1 << 1);
    /// Page is accessible from CPL 3 user mode.
    pub const USER: Self = Self(1 << 2);
    /// Page-level write-through caching.
    pub const WRITE_THROUGH: Self = Self(1 << 3);
    /// Page-level cache disable (uncacheable).
    pub const CACHE_DISABLE: Self = Self(1 << 4);
    /// Marks a 2 MiB PD (or 1 GiB PDPT) entry as a leaf mapping.
    pub const HUGE_PAGE: Self = Self(1 << 7);
    /// Global TLB entry across CR3 reloads.
    pub const GLOBAL: Self = Self(1 << 8);
    /// Disables instruction fetch (`IA32_EFER.NXE` must be set).
    pub const NO_EXECUTE: Self = Self(1 << 63);

    /// Empty flags.
    #[must_use]
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Constructs flags from raw bits.
    #[must_use]
    pub const fn from_bits(bits: u64) -> Self {
        Self(bits)
    }

    /// Returns raw flag bits.
    #[must_use]
    pub const fn bits(self) -> u64 {
        self.0
    }

    /// Bitwise union.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns whether all bits in `other` are set.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Validates the W^X invariant for a single raw present leaf entry.
    #[must_use]
    pub const fn is_wx_valid(self) -> bool {
        if !self.contains(Self::PRESENT) {
            return true;
        }
        !(self.contains(Self::WRITABLE) && !self.contains(Self::NO_EXECUTE))
    }
}

/// Cache-attribute classification of a mapped leaf page.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CacheMode {
    /// Normal write-back RAM (`PWT=0, PCD=0`).
    WriteBack,
    /// Write-through (`PWT=1, PCD=0`), used for conservative linear framebuffer MMIO.
    WriteThrough,
    /// Cache-disabled (`PCD=1`), used for strict uncached device MMIO.
    Uncached,
}

impl CacheMode {
    #[must_use]
    const fn from_leaf_flags(flags: PageFlags) -> Self {
        if flags.contains(PageFlags::CACHE_DISABLE) {
            Self::Uncached
        } else if flags.contains(PageFlags::WRITE_THROUGH) {
            Self::WriteThrough
        } else {
            Self::WriteBack
        }
    }
}

/// Effective x86-64 leaf permissions after combining parent table flags (`PML4`..`PT`).
///
/// On x86-64:
/// - `writable` holds iff EVERY level (`PML4E`, `PDPTE`, `PDE`, `PTE`) sets `WRITABLE`.
/// - `user` holds iff EVERY level sets `USER`.
/// - `executable` holds iff NO level sets `NO_EXECUTE`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EffectivePermissions {
    /// Effective write permission (`W` set at every paging level).
    pub writable: bool,
    /// Effective instruction-fetch permission (`NX` clear at every paging level).
    pub executable: bool,
    /// Effective CPL-3 accessibility (`U` set at every paging level).
    pub user: bool,
    /// Effective leaf cache mode (`WB`, `WT`, or `UC`).
    pub cache: CacheMode,
}

impl EffectivePermissions {
    /// Computes effective hierarchical permissions across ancestor flags and `leaf_flags`.
    #[must_use]
    pub const fn from_hierarchy(
        ancestors_writable: bool,
        ancestors_user: bool,
        ancestors_nx: bool,
        leaf_flags: PageFlags,
    ) -> Self {
        let writable = ancestors_writable && leaf_flags.contains(PageFlags::WRITABLE);
        let user = ancestors_user && leaf_flags.contains(PageFlags::USER);
        let executable = !(ancestors_nx || leaf_flags.contains(PageFlags::NO_EXECUTE));
        Self {
            writable,
            executable,
            user,
            cache: CacheMode::from_leaf_flags(leaf_flags),
        }
    }

    /// Returns whether this effective permission set obeys W^X.
    #[must_use]
    pub const fn is_wx_valid(self) -> bool {
        !(self.writable && self.executable)
    }
}

/// Semantic mapping permissions that make W^X unrepresentable for ordinary mappings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MappingPermissions {
    /// Read-only, non-executable (`R--`, WB).
    ReadOnly,
    /// Read-write, non-executable (`RW-`, WB).
    ReadWrite,
    /// Read-only, executable (`R-X`, WB).
    ReadExecute,
    /// Explicit device/MMIO mapping (`RW-`, `NX`, cache-disabled + write-through).
    MmioUncached,
    /// Explicit linear framebuffer MMIO mapping (`RW-`, `NX`, write-through safe default).
    FramebufferMmio,
}

impl MappingPermissions {
    /// Converts semantic permissions to hardware [`PageFlags`].
    #[must_use]
    pub const fn to_flags(self) -> PageFlags {
        match self {
            Self::ReadOnly => PageFlags::PRESENT.union(PageFlags::NO_EXECUTE),
            Self::ReadWrite => PageFlags::PRESENT
                .union(PageFlags::WRITABLE)
                .union(PageFlags::NO_EXECUTE),
            Self::ReadExecute => PageFlags::PRESENT,
            Self::MmioUncached => PageFlags::PRESENT
                .union(PageFlags::WRITABLE)
                .union(PageFlags::WRITE_THROUGH)
                .union(PageFlags::CACHE_DISABLE)
                .union(PageFlags::NO_EXECUTE),
            Self::FramebufferMmio => PageFlags::PRESENT
                .union(PageFlags::WRITABLE)
                .union(PageFlags::WRITE_THROUGH)
                .union(PageFlags::NO_EXECUTE),
        }
    }

    /// Expected [`EffectivePermissions`] for this request so parent-table masking is caught.
    #[must_use]
    pub const fn expected_effective(self) -> EffectivePermissions {
        match self {
            Self::ReadOnly => EffectivePermissions {
                writable: false,
                executable: false,
                user: false,
                cache: CacheMode::WriteBack,
            },
            Self::ReadWrite => EffectivePermissions {
                writable: true,
                executable: false,
                user: false,
                cache: CacheMode::WriteBack,
            },
            Self::ReadExecute => EffectivePermissions {
                writable: false,
                executable: true,
                user: false,
                cache: CacheMode::WriteBack,
            },
            Self::MmioUncached => EffectivePermissions {
                writable: true,
                executable: false,
                user: false,
                cache: CacheMode::Uncached,
            },
            Self::FramebufferMmio => EffectivePermissions {
                writable: true,
                executable: false,
                user: false,
                cache: CacheMode::WriteThrough,
            },
        }
    }

    /// Maps ELF `PF_R` / `PF_W` / `PF_X` bits to strict W^X permissions.
    pub const fn from_elf_flags(elf_flags: u32) -> Result<Self, PagingError> {
        const PF_X: u32 = 1;
        const PF_W: u32 = 2;
        let writable = (elf_flags & PF_W) != 0;
        let executable = (elf_flags & PF_X) != 0;
        match (writable, executable) {
            (true, true) => Err(PagingError::WriteExecuteForbidden),
            (false, true) => Ok(Self::ReadExecute),
            (true, false) => Ok(Self::ReadWrite),
            (false, false) => Ok(Self::ReadOnly),
        }
    }
}

/// Page-table construction, segment validation, and cross-alias audit errors.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PagingError {
    /// Requested mapping attempted simultaneous Write and Execute permissions.
    WriteExecuteForbidden,
    /// Two virtual aliases map the same physical frame with one executable and one writable.
    WriteExecuteAlias,
    /// Two virtual aliases map the same physical frame with conflicting read-only vs writable rights.
    WritableReadOnlyAlias,
    /// Two virtual aliases map the same physical frame with different cacheability attributes (ADR-0006).
    CacheAttributeAlias,
    /// Two virtual aliases map the same physical frame with conflicting user/supervisor privilege.
    PrivilegeAlias,
    /// Existing parent page-table entry flags mask out requested leaf permissions (`W` cleared or `NX` set).
    IncompatibleParentFlags,
    /// Kernel ELF segments are empty, exceed bounds, misalign offsets, or share a page with conflicting flags.
    InvalidKernelSegment,
    /// Address is not aligned to the requested page size (4 KiB or 2 MiB).
    UnalignedAddress,
    /// Address is non-canonical or overflows the target virtual window.
    InvalidVirtualAddress,
    /// Physical address exceeds CPU `MAXPHYADDR` / 52-bit hardware physical limit or overflows.
    InvalidPhysicalAddress,
    /// Virtual page is already mapped cleanly or conflicts with a huge page.
    AlreadyMapped,
    /// Target page is not currently mapped.
    NotMapped,
    /// Physical frame allocator or scratch buffer is exhausted.
    OutOfFrames,
    /// A present leaf page violated lower-half isolation or structural invariants during audit.
    AuditFailed,
}

/// One coalesced contiguous leaf mapping run used by the cross-alias physical permission auditor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PhysicalAliasRun {
    /// Virtual start address of this contiguous leaf run.
    pub virt_start: u64,
    /// Inclusive physical start address, page-aligned.
    pub phys_start: u64,
    /// Exclusive physical end address, page-aligned.
    pub phys_end: u64,
    /// Hierarchical effective permissions of every page in this run.
    pub eff: EffectivePermissions,
}

impl PhysicalAliasRun {
    /// Empty sentinel for static scratch arrays.
    pub const EMPTY: Self = Self {
        virt_start: 0,
        phys_start: 0,
        phys_end: 0,
        eff: EffectivePermissions {
            writable: false,
            executable: false,
            user: false,
            cache: CacheMode::WriteBack,
        },
    };
}

/// One validated, page-aligned higher-half kernel segment mapping plan.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ValidatedSegment {
    /// Page-aligned higher-half virtual start address.
    pub virt_start: VirtualAddress,
    /// Page-aligned physical start address.
    pub phys_start: PhysicalAddress,
    /// Page-aligned byte length (`> 0`).
    pub byte_len: u64,
    /// Strict W^X permissions for this segment.
    pub perms: MappingPermissions,
}

impl ValidatedSegment {
    /// Empty sentinel.
    pub const EMPTY: Self = Self {
        virt_start: VirtualAddress::new_truncate(KERNEL_IMAGE_BASE),
        phys_start: PhysicalAddress::new(0),
        byte_len: 0,
        perms: MappingPermissions::ReadOnly,
    };
}

/// Validates all loader-reported `KernelSegment` descriptors, checking:
/// 1. W^X flags on every segment (including physical `.boot`/`.boot.bss` trampoline segments).
/// 2. Congruent 4 KiB intra-page offsets (`(virt_addr & 0xFFF) == (phys_addr & 0xFFF)`).
/// 3. Physical bounds within `[kernel_phys_base, kernel_phys_base + kernel_size)` and `< 4 GiB`.
/// 4. Higher-half bounds within `[KERNEL_VIRT_BASE, KERNEL_VIRT_BASE + KERNEL_BOOTSTRAP_MAX_SPAN)`.
/// 5. Disjointness between temporary physical bootstrap frames and higher-half kernel frames.
/// 6. No shared 4 KiB physical or virtual page between segments with different permissions;
///    same-permission adjacent/shared pages are coalesced cleanly.
pub fn validate_kernel_segments(
    segments: &[KernelSegment],
    kernel_phys_base: u64,
    kernel_size: u64,
    out: &mut [ValidatedSegment; MAX_KERNEL_SEGMENTS],
) -> Result<usize, PagingError> {
    if segments.is_empty() || segments.len() > MAX_KERNEL_SEGMENTS || kernel_size == 0 {
        return Err(PagingError::InvalidKernelSegment);
    }
    let kernel_phys_end = kernel_phys_base
        .checked_add(kernel_size)
        .ok_or(PagingError::InvalidKernelSegment)?;
    if kernel_phys_end > BOOTSTRAP_IDENTITY_LIMIT {
        return Err(PagingError::InvalidPhysicalAddress);
    }

    let mut boot_phys_ranges = [(0u64, 0u64); MAX_KERNEL_SEGMENTS];
    let mut boot_count = 0usize;
    let mut high_phys_base: Option<u64> = None;
    let mut count = 0usize;

    for seg in segments {
        if seg.mem_size == 0 {
            return Err(PagingError::InvalidKernelSegment);
        }
        let perms = MappingPermissions::from_elf_flags(seg.flags)?;
        if (seg.virt_addr & 0xFFF) != (seg.phys_addr & 0xFFF) {
            return Err(PagingError::InvalidKernelSegment);
        }
        let phys_end_raw = seg
            .phys_addr
            .checked_add(seg.mem_size)
            .ok_or(PagingError::InvalidKernelSegment)?;
        if seg.phys_addr < kernel_phys_base || phys_end_raw > kernel_phys_end {
            return Err(PagingError::InvalidKernelSegment);
        }
        let phys_start = PhysicalAddress::new(seg.phys_addr)
            .align_down(PAGE_SIZE)
            .ok_or(PagingError::UnalignedAddress)?;
        let phys_end = PhysicalAddress::new(phys_end_raw)
            .checked_align_up(PAGE_SIZE)
            .ok_or(PagingError::InvalidPhysicalAddress)?;

        if seg.virt_addr < KERNEL_VIRT_BASE {
            if seg.virt_addr != seg.phys_addr {
                return Err(PagingError::InvalidKernelSegment);
            }
            // Temporary identity-mapped `.boot` / `.boot.bss` segment: record its physical pages
            // so we prove no higher-half segment aliases temporary bootstrap pages, and omit from
            // `out` so temporary boot mappings do not survive CR3 switch.
            boot_phys_ranges[boot_count] = (phys_start.as_u64(), phys_end.as_u64());
            boot_count += 1;
            continue;
        }

        let virt_off = seg.virt_addr - KERNEL_VIRT_BASE;
        let inferred_high_base = seg
            .phys_addr
            .checked_sub(virt_off)
            .ok_or(PagingError::InvalidKernelSegment)?;
        match high_phys_base {
            None => high_phys_base = Some(inferred_high_base),
            Some(expected) if expected == inferred_high_base => {}
            Some(_) => return Err(PagingError::InvalidKernelSegment),
        }

        let virt_end_raw = seg
            .virt_addr
            .checked_add(seg.mem_size)
            .ok_or(PagingError::InvalidVirtualAddress)?;
        if virt_end_raw > KERNEL_VIRT_BASE + KERNEL_BOOTSTRAP_MAX_SPAN {
            return Err(PagingError::InvalidVirtualAddress);
        }
        let virt_start = VirtualAddress::new(seg.virt_addr)
            .and_then(|v| v.align_down(PAGE_SIZE))
            .ok_or(PagingError::InvalidVirtualAddress)?;
        let virt_end = VirtualAddress::new(virt_end_raw)
            .and_then(|v| v.checked_align_up(PAGE_SIZE))
            .ok_or(PagingError::InvalidVirtualAddress)?;
        let byte_len = virt_end.as_u64() - virt_start.as_u64();
        if byte_len != (phys_end.as_u64() - phys_start.as_u64()) {
            return Err(PagingError::InvalidKernelSegment);
        }

        let mut merged_into_existing = false;
        for existing in &mut out[..count] {
            let ex_v_start = existing.virt_start.as_u64();
            let ex_v_end = ex_v_start + existing.byte_len;
            let ex_p_start = existing.phys_start.as_u64();
            let ex_p_end = ex_p_start + existing.byte_len;

            let v_overlaps = virt_start.as_u64() < ex_v_end && ex_v_start < virt_end.as_u64();
            let p_overlaps = phys_start.as_u64() < ex_p_end && ex_p_start < phys_end.as_u64();
            if v_overlaps || p_overlaps {
                if existing.perms != perms {
                    return Err(PagingError::InvalidKernelSegment);
                }
                // Same-permission contiguous/page-sharing segments coalesce only if their
                // virtual-to-physical delta is identical.
                let ex_delta = ex_v_start.wrapping_sub(ex_p_start);
                let cur_delta = virt_start.as_u64().wrapping_sub(phys_start.as_u64());
                if ex_delta != cur_delta {
                    return Err(PagingError::InvalidKernelSegment);
                }
                let new_v_start = ex_v_start.min(virt_start.as_u64());
                let new_v_end = ex_v_end.max(virt_end.as_u64());
                let new_p_start = ex_p_start.min(phys_start.as_u64());
                existing.virt_start =
                    VirtualAddress::new(new_v_start).ok_or(PagingError::InvalidVirtualAddress)?;
                existing.phys_start = PhysicalAddress::new(new_p_start);
                existing.byte_len = new_v_end - new_v_start;
                merged_into_existing = true;
                break;
            }
        }

        if !merged_into_existing {
            out[count] = ValidatedSegment {
                virt_start,
                phys_start,
                byte_len,
                perms,
            };
            count += 1;
        }
    }

    if count == 0 {
        return Err(PagingError::InvalidKernelSegment);
    }

    // Ensure no higher-half segment shares any physical page with a temporary `.boot` segment.
    for seg in &out[..count] {
        let p_start = seg.phys_start.as_u64();
        let p_end = p_start + seg.byte_len;
        for &(b_start, b_end) in &boot_phys_ranges[..boot_count] {
            if p_start < b_end && b_start < p_end {
                return Err(PagingError::InvalidKernelSegment);
            }
        }
    }

    Ok(count)
}

/// One hardware 4 KiB page-table page (512 x 64-bit entries).
#[repr(C, align(4096))]
#[derive(Clone, Copy)]
pub struct PageTable {
    /// Raw 64-bit page-table entries.
    pub entries: [u64; ENTRY_COUNT],
}

impl Default for PageTable {
    fn default() -> Self {
        Self::new()
    }
}

impl PageTable {
    /// Returns a zeroed page table.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: [0; ENTRY_COUNT],
        }
    }

    /// Zeroes all 512 entries.
    pub fn zero(&mut self) {
        self.entries.fill(0);
    }
}

/// Extracts the physical address field from a raw page-table entry.
#[must_use]
pub const fn entry_addr(entry: u64) -> PhysicalAddress {
    PhysicalAddress::new(entry & ADDR_MASK)
}

/// Extracts [`PageFlags`] from a raw page-table entry.
#[must_use]
pub const fn entry_flags(entry: u64) -> PageFlags {
    PageFlags::from_bits(entry & !ADDR_MASK)
}

/// Encodes a physical frame/table address and flags into a raw 64-bit entry, enforcing
/// `max_phys_bits` (`32..=52`) so reserved physical-address bits are never set in a PTE.
#[must_use]
pub const fn encode_entry_bounded(
    phys: PhysicalAddress,
    flags: PageFlags,
    max_phys_bits: u8,
) -> Option<u64> {
    if max_phys_bits < 32 || max_phys_bits > ARCH_MAX_PHYS_BITS {
        return None;
    }
    let addr = phys.as_u64();
    if (addr & !ADDR_MASK) != 0 {
        return None;
    }
    let phys_limit = 1u64 << max_phys_bits;
    if addr >= phys_limit {
        return None;
    }
    Some(addr | flags.bits())
}

/// Encodes a physical frame/table address and flags using the 52-bit architectural ceiling.
#[must_use]
pub const fn encode_entry(phys: PhysicalAddress, flags: PageFlags) -> Option<u64> {
    encode_entry_bounded(phys, flags, ARCH_MAX_PHYS_BITS)
}

/// Allocator interface for acquiring zeroed 4 KiB frames for page-table levels.
pub trait FrameSource {
    /// Allocates one 4 KiB physical frame.
    fn alloc_frame(&mut self) -> Option<PhysicalFrame>;
}

/// Memory accessor for reading/writing 4 KiB [`PageTable`] structures by physical address.
///
/// # Safety
///
/// Implementations must ensure that every physical address returned by [`FrameSource`] or
/// stored in a `PageTable` entry resolves to a valid, exclusively mutable 4 KiB `PageTable`
/// without aliasing.
pub unsafe trait PageTableMemory {
    /// Returns a shared reference to the page table at `table_phys`.
    fn table_ref(&self, table_phys: PhysicalAddress) -> &PageTable;
    /// Returns a mutable reference to the page table at `table_phys`.
    fn table_mut(&mut self, table_phys: PhysicalAddress) -> &mut PageTable;
}

/// Maximum number of contiguous RAM ranges tracked in the direct-map lookup table.
pub const MAX_DIRECT_MAP_RANGES: usize = 512;

/// One contiguous physical RAM range covered by the ADR-0006 direct map with explicit permissions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DirectMapRange {
    /// Inclusive physical start address, page-aligned.
    pub phys_start: u64,
    /// Exclusive physical end address, page-aligned.
    pub phys_end: u64,
    /// Strict W^X permission class (`ReadWrite` for allocator/usable RAM; `ReadOnly` for ACPI/BootInfo).
    pub perms: MappingPermissions,
}

impl DirectMapRange {
    /// Empty range sentinel.
    pub const EMPTY: Self = Self {
        phys_start: 0,
        phys_end: 0,
        perms: MappingPermissions::ReadOnly,
    };

    /// Returns whether `phys` lies inside `[phys_start, phys_end)`.
    #[must_use]
    pub const fn contains(self, phys: u64) -> bool {
        phys >= self.phys_start && phys < self.phys_end
    }
}

/// Bounded descriptor of every physical range mapped into [`DIRECT_MAP_BASE`].
#[derive(Clone, Debug)]
pub struct DirectMapTable {
    ranges: [DirectMapRange; MAX_DIRECT_MAP_RANGES],
    len: usize,
}

impl Default for DirectMapTable {
    fn default() -> Self {
        Self::new()
    }
}

impl DirectMapTable {
    /// Empty direct-map table.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            ranges: [DirectMapRange::EMPTY; MAX_DIRECT_MAP_RANGES],
            len: 0,
        }
    }

    /// Maps an M1A [`OwnershipKind`] to its direct-map permission, or `None` if excluded.
    ///
    /// Security invariants (ADR-0006 + B1 physical W^X):
    /// - `KernelImage` is **excluded**: `.text` (`R-X`), `.rodata` (`R--`), and `.data/.bss`
    ///   (`RW-`) are mapped solely in `KERNEL_IMAGE_BASE`, so executable and read-only kernel
    ///   pages never acquire writable direct-map aliases and `.boot` trampoline pages are
    ///   unmapped completely.
    /// - `BootInfo` (`LOADER_CODE`/`LOADER_DATA`) is **excluded** from blanket mapping so dead
    ///   UEFI loader pages do not survive; only the exact `BootInfo` handoff page(s) are
    ///   inserted explicitly as `ReadOnly` via [`Self::include_read_only_span`].
    /// - `AcpiReclaimable` is mapped `ReadOnly` (`R--`, `NX`) so firmware tables cannot be
    ///   accidentally mutated before M1E parses them.
    /// - `Usable` and `AllocatorMetadata` are mapped `ReadWrite` (`RW-`, `NX`).
    /// - `Reserved`, `UefiRuntime`, and `Framebuffer` are **excluded**.
    #[must_use]
    pub const fn direct_map_permissions(kind: OwnershipKind) -> Option<MappingPermissions> {
        match kind {
            OwnershipKind::Usable | OwnershipKind::AllocatorMetadata => {
                Some(MappingPermissions::ReadWrite)
            }
            OwnershipKind::AcpiReclaimable => Some(MappingPermissions::ReadOnly),
            OwnershipKind::KernelImage
            | OwnershipKind::BootInfo
            | OwnershipKind::Reserved
            | OwnershipKind::UefiRuntime
            | OwnershipKind::Framebuffer => None,
        }
    }

    /// Returns whether `kind` enters the automatic RAM direct map at any permission.
    #[must_use]
    pub const fn is_direct_mappable_ram(kind: OwnershipKind) -> bool {
        Self::direct_map_permissions(kind).is_some()
    }

    /// Builds a sorted list of RAM-only direct-map ranges from M1A canonical regions, coalescing
    /// adjacent ranges **only when their [`MappingPermissions`] are identical** so 2 MiB huge
    /// pages never cross a `ReadOnly` / `ReadWrite` boundary.
    pub fn from_canonical(regions: &[CanonicalRegion]) -> Result<Self, PagingError> {
        let mut table = Self::new();
        table.populate_from_canonical(regions)?;
        Ok(table)
    }

    /// Populates `self` in-place from M1A canonical regions without copying a 12 KiB struct on stack.
    pub fn populate_from_canonical(
        &mut self,
        regions: &[CanonicalRegion],
    ) -> Result<(), PagingError> {
        self.len = 0;
        for region in regions {
            let Some(perms) = Self::direct_map_permissions(region.kind) else {
                continue;
            };
            if region.frames.is_empty() {
                continue;
            }
            let Some(start) = region.frames.start.start_address() else {
                return Err(PagingError::InvalidPhysicalAddress);
            };
            let Some(end) = region.frames.end.start_address() else {
                return Err(PagingError::InvalidPhysicalAddress);
            };
            self.insert_sorted_range(start.as_u64(), end.as_u64(), perms)?;
        }
        Ok(())
    }

    /// Explicitly adds a validated `ReadOnly` RAM handoff span (such as the `BootInfo` struct
    /// pages) to the direct map, rejecting overlaps with existing ranges.
    pub fn include_read_only_span(
        &mut self,
        phys_start: u64,
        byte_len: u64,
    ) -> Result<(), PagingError> {
        if byte_len == 0 {
            return Err(PagingError::InvalidPhysicalAddress);
        }
        let aligned_start = PhysicalAddress::new(phys_start)
            .align_down(PAGE_SIZE)
            .ok_or(PagingError::UnalignedAddress)?
            .as_u64();
        let raw_end = phys_start
            .checked_add(byte_len)
            .ok_or(PagingError::InvalidPhysicalAddress)?;
        let aligned_end = PhysicalAddress::new(raw_end)
            .checked_align_up(PAGE_SIZE)
            .ok_or(PagingError::InvalidPhysicalAddress)?
            .as_u64();
        self.insert_sorted_range(aligned_start, aligned_end, MappingPermissions::ReadOnly)
    }

    fn insert_sorted_range(
        &mut self,
        phys_start: u64,
        phys_end: u64,
        perms: MappingPermissions,
    ) -> Result<(), PagingError> {
        if phys_start >= phys_end || !phys_start.is_multiple_of(PAGE_SIZE) {
            return Err(PagingError::UnalignedAddress);
        }
        if phys_end > (DIRECT_MAP_LIMIT - DIRECT_MAP_BASE) {
            return Err(PagingError::InvalidVirtualAddress);
        }
        // Reject any overlap with an existing range.
        for existing in &self.ranges[..self.len] {
            if phys_start < existing.phys_end && existing.phys_start < phys_end {
                return Err(PagingError::AlreadyMapped);
            }
        }
        if self.len == MAX_DIRECT_MAP_RANGES {
            return Err(PagingError::OutOfFrames);
        }

        // Insert in ascending `phys_start` order.
        let pos = self.ranges[..self.len].partition_point(|r| r.phys_start < phys_start);
        self.ranges.copy_within(pos..self.len, pos + 1);
        self.ranges[pos] = DirectMapRange {
            phys_start,
            phys_end,
            perms,
        };
        self.len += 1;

        // Coalesce adjacent neighbors ONLY when permissions match identically.
        let mut write = 0usize;
        for read in 1..self.len {
            let cur = self.ranges[read];
            if self.ranges[write].phys_end == cur.phys_start
                && self.ranges[write].perms == cur.perms
            {
                self.ranges[write].phys_end = cur.phys_end;
            } else {
                write += 1;
                self.ranges[write] = cur;
            }
        }
        self.len = write + 1;
        Ok(())
    }

    /// Returns the active RAM-only direct-map ranges.
    #[must_use]
    pub fn ranges(&self) -> &[DirectMapRange] {
        &self.ranges[..self.len]
    }

    /// Converts a physical address to its direct-map virtual address ONLY if positively
    /// classified in this table (ADR-0006). Returns `None` for kernel image, reserved, MMIO, or holes.
    #[must_use]
    pub fn phys_to_virt(&self, phys: PhysicalAddress) -> Option<VirtualAddress> {
        let addr = phys.as_u64();
        if !self.ranges().iter().any(|r| r.contains(addr)) {
            return None;
        }
        VirtualAddress::new(DIRECT_MAP_BASE.checked_add(addr)?)
    }

    /// Converts a physical address to its direct-map virtual address ONLY if covered by a
    /// `ReadWrite` RAM range (used for mutable structures such as `AllocatorMetadata`).
    #[must_use]
    pub fn phys_to_virt_writable(&self, phys: PhysicalAddress) -> Option<VirtualAddress> {
        let addr = phys.as_u64();
        if !self
            .ranges()
            .iter()
            .any(|r| r.contains(addr) && r.perms == MappingPermissions::ReadWrite)
        {
            return None;
        }
        VirtualAddress::new(DIRECT_MAP_BASE.checked_add(addr)?)
    }
}

/// Hardware-independent 4-level page-table root representing an `AddressSpace` (ADR-0004).
pub struct AddressSpace {
    pml4_phys: PhysicalAddress,
    max_phys_bits: u8,
}

impl AddressSpace {
    /// Allocates and zeroes a new 4-level PML4 root using the 52-bit architectural limit.
    pub fn new<F: FrameSource, M: PageTableMemory>(
        frames: &mut F,
        mem: &mut M,
    ) -> Result<Self, PagingError> {
        Self::new_with_phys_bits(frames, mem, ARCH_MAX_PHYS_BITS)
    }

    /// Allocates and zeroes a new 4-level PML4 root enforcing a CPU-specific `max_phys_bits`
    /// (`32..=52`, queried from `CPUID.80000008H:EAX[7:0]`).
    pub fn new_with_phys_bits<F: FrameSource, M: PageTableMemory>(
        frames: &mut F,
        mem: &mut M,
        max_phys_bits: u8,
    ) -> Result<Self, PagingError> {
        if !(32..=ARCH_MAX_PHYS_BITS).contains(&max_phys_bits) {
            return Err(PagingError::InvalidPhysicalAddress);
        }
        let root_frame = frames.alloc_frame().ok_or(PagingError::OutOfFrames)?;
        let root_phys = root_frame
            .start_address()
            .ok_or(PagingError::InvalidPhysicalAddress)?;
        if root_phys.as_u64() >= (1u64 << max_phys_bits) {
            return Err(PagingError::InvalidPhysicalAddress);
        }
        mem.table_mut(root_phys).zero();
        Ok(Self {
            pml4_phys: root_phys,
            max_phys_bits,
        })
    }

    /// Returns the physical address of the PML4 root suitable for `CR3`.
    #[must_use]
    pub const fn root_phys(&self) -> PhysicalAddress {
        self.pml4_phys
    }

    /// Returns the maximum physical address width enforced on PTEs in this address space.
    #[must_use]
    pub const fn max_phys_bits(&self) -> u8 {
        self.max_phys_bits
    }

    /// Maps one 4 KiB page with strict W^X and parent-flag compatibility enforcement.
    pub fn map_4k<F: FrameSource, M: PageTableMemory>(
        &mut self,
        virt: VirtualAddress,
        phys: PhysicalAddress,
        perms: MappingPermissions,
        frames: &mut F,
        mem: &mut M,
    ) -> Result<(), PagingError> {
        if !virt.as_u64().is_multiple_of(PAGE_SIZE) || !phys.as_u64().is_multiple_of(PAGE_SIZE) {
            return Err(PagingError::UnalignedAddress);
        }
        let leaf_flags = perms.to_flags();
        if !leaf_flags.is_wx_valid() {
            return Err(PagingError::WriteExecuteForbidden);
        }

        let table_flags = PageFlags::PRESENT.union(PageFlags::WRITABLE);
        let pdpt = self.ensure_next_table(
            self.pml4_phys,
            virt.pml4_index(),
            table_flags,
            perms,
            frames,
            mem,
        )?;
        let pd =
            self.ensure_next_table(pdpt, virt.pdpt_index(), table_flags, perms, frames, mem)?;
        let pd_entry = mem.table_ref(pd).entries[virt.pd_index()];
        if entry_flags(pd_entry).contains(PageFlags::PRESENT)
            && entry_flags(pd_entry).contains(PageFlags::HUGE_PAGE)
        {
            return Err(PagingError::AlreadyMapped);
        }
        let pt = self.ensure_next_table(pd, virt.pd_index(), table_flags, perms, frames, mem)?;
        let slot = &mut mem.table_mut(pt).entries[virt.pt_index()];
        if entry_flags(*slot).contains(PageFlags::PRESENT) {
            return Err(PagingError::AlreadyMapped);
        }
        *slot = encode_entry_bounded(phys, leaf_flags, self.max_phys_bits)
            .ok_or(PagingError::InvalidPhysicalAddress)?;
        Ok(())
    }

    /// Maps one 2 MiB huge page with strict W^X and parent-flag compatibility enforcement.
    pub fn map_2m<F: FrameSource, M: PageTableMemory>(
        &mut self,
        virt: VirtualAddress,
        phys: PhysicalAddress,
        perms: MappingPermissions,
        frames: &mut F,
        mem: &mut M,
    ) -> Result<(), PagingError> {
        if !virt.as_u64().is_multiple_of(LARGE_PAGE_SIZE)
            || !phys.as_u64().is_multiple_of(LARGE_PAGE_SIZE)
        {
            return Err(PagingError::UnalignedAddress);
        }
        if phys
            .as_u64()
            .checked_add(LARGE_PAGE_SIZE)
            .is_none_or(|end| end > (1u64 << self.max_phys_bits))
        {
            return Err(PagingError::InvalidPhysicalAddress);
        }
        let leaf_flags = perms.to_flags().union(PageFlags::HUGE_PAGE);
        if !leaf_flags.is_wx_valid() {
            return Err(PagingError::WriteExecuteForbidden);
        }

        let table_flags = PageFlags::PRESENT.union(PageFlags::WRITABLE);
        let pdpt = self.ensure_next_table(
            self.pml4_phys,
            virt.pml4_index(),
            table_flags,
            perms,
            frames,
            mem,
        )?;
        let pd =
            self.ensure_next_table(pdpt, virt.pdpt_index(), table_flags, perms, frames, mem)?;
        let slot = &mut mem.table_mut(pd).entries[virt.pd_index()];
        if entry_flags(*slot).contains(PageFlags::PRESENT) {
            return Err(PagingError::AlreadyMapped);
        }
        *slot = encode_entry_bounded(phys, leaf_flags, self.max_phys_bits)
            .ok_or(PagingError::InvalidPhysicalAddress)?;
        Ok(())
    }

    /// Maps a contiguous physical range using 2 MiB huge pages where aligned and 4 KiB pages at edges.
    pub fn map_range<F: FrameSource, M: PageTableMemory>(
        &mut self,
        virt_start: VirtualAddress,
        phys_start: PhysicalAddress,
        byte_len: u64,
        perms: MappingPermissions,
        frames: &mut F,
        mem: &mut M,
    ) -> Result<(), PagingError> {
        if !virt_start.as_u64().is_multiple_of(PAGE_SIZE)
            || !phys_start.as_u64().is_multiple_of(PAGE_SIZE)
            || !byte_len.is_multiple_of(PAGE_SIZE)
        {
            return Err(PagingError::UnalignedAddress);
        }
        let mut offset = 0u64;
        while offset < byte_len {
            let v = virt_start
                .checked_add(offset)
                .ok_or(PagingError::InvalidVirtualAddress)?;
            let p = phys_start
                .checked_add(offset)
                .ok_or(PagingError::InvalidPhysicalAddress)?;
            let remaining = byte_len - offset;
            if remaining >= LARGE_PAGE_SIZE
                && v.as_u64().is_multiple_of(LARGE_PAGE_SIZE)
                && p.as_u64().is_multiple_of(LARGE_PAGE_SIZE)
            {
                self.map_2m(v, p, perms, frames, mem)?;
                offset += LARGE_PAGE_SIZE;
            } else {
                self.map_4k(v, p, perms, frames, mem)?;
                offset += PAGE_SIZE;
            }
        }
        Ok(())
    }

    /// Translates a virtual address through the 4-level page table, returning `(phys, leaf_flags)`.
    #[must_use]
    pub fn translate<M: PageTableMemory>(
        &self,
        virt: VirtualAddress,
        mem: &M,
    ) -> Option<(PhysicalAddress, PageFlags)> {
        let (phys, leaf_flags, _) = self.translate_effective(virt, mem)?;
        Some((phys, leaf_flags))
    }

    /// Translates a virtual address and computes hierarchical [`EffectivePermissions`] across
    /// `PML4 -> PDPT -> PD -> PT` so parent-entry `WRITABLE` / `NO_EXECUTE` / `USER` masking is
    /// observed identically to x86-64 hardware.
    #[must_use]
    pub fn translate_effective<M: PageTableMemory>(
        &self,
        virt: VirtualAddress,
        mem: &M,
    ) -> Option<(PhysicalAddress, PageFlags, EffectivePermissions)> {
        let pml4e = mem.table_ref(self.pml4_phys).entries[virt.pml4_index()];
        let pml4_f = entry_flags(pml4e);
        if !pml4_f.contains(PageFlags::PRESENT) {
            return None;
        }
        let mut anc_w = pml4_f.contains(PageFlags::WRITABLE);
        let mut anc_u = pml4_f.contains(PageFlags::USER);
        let mut anc_nx = pml4_f.contains(PageFlags::NO_EXECUTE);

        let pdpte = mem.table_ref(entry_addr(pml4e)).entries[virt.pdpt_index()];
        let pdpt_f = entry_flags(pdpte);
        if !pdpt_f.contains(PageFlags::PRESENT) {
            return None;
        }
        if pdpt_f.contains(PageFlags::HUGE_PAGE) {
            let offset = virt.as_u64() & (GIB_PAGE_SIZE - 1);
            let eff = EffectivePermissions::from_hierarchy(anc_w, anc_u, anc_nx, pdpt_f);
            return Some((entry_addr(pdpte).checked_add(offset)?, pdpt_f, eff));
        }
        anc_w &= pdpt_f.contains(PageFlags::WRITABLE);
        anc_u &= pdpt_f.contains(PageFlags::USER);
        anc_nx |= pdpt_f.contains(PageFlags::NO_EXECUTE);

        let pde = mem.table_ref(entry_addr(pdpte)).entries[virt.pd_index()];
        let pd_f = entry_flags(pde);
        if !pd_f.contains(PageFlags::PRESENT) {
            return None;
        }
        if pd_f.contains(PageFlags::HUGE_PAGE) {
            let offset = virt.as_u64() & (LARGE_PAGE_SIZE - 1);
            let eff = EffectivePermissions::from_hierarchy(anc_w, anc_u, anc_nx, pd_f);
            return Some((entry_addr(pde).checked_add(offset)?, pd_f, eff));
        }
        anc_w &= pd_f.contains(PageFlags::WRITABLE);
        anc_u &= pd_f.contains(PageFlags::USER);
        anc_nx |= pd_f.contains(PageFlags::NO_EXECUTE);

        let pte = mem.table_ref(entry_addr(pde)).entries[virt.pt_index()];
        let pt_f = entry_flags(pte);
        if !pt_f.contains(PageFlags::PRESENT) {
            return None;
        }
        let eff = EffectivePermissions::from_hierarchy(anc_w, anc_u, anc_nx, pt_f);
        Some((
            entry_addr(pte).checked_add(virt.page_offset() as u64)?,
            pt_f,
            eff,
        ))
    }

    /// Audits the entire 4-level hierarchy using a stack scratch buffer of 512 coalesced runs.
    pub fn audit_invariants<M: PageTableMemory>(
        &self,
        mem: &M,
        require_empty_lower_half: bool,
    ) -> Result<usize, PagingError> {
        let mut runs = [PhysicalAliasRun::EMPTY; 512];
        self.audit_invariants_with_scratch(mem, require_empty_lower_half, &mut runs)
    }

    /// Full structural, hierarchical W^X, `MAXPHYADDR`, and cross-alias physical-frame auditor:
    /// 1. When `require_empty_lower_half` is set, `PML4[0..256]` must all be unmapped.
    /// 2. Every present intermediate and leaf physical address must lie below `1 << max_phys_bits`.
    /// 3. Neither raw leaf flags nor hierarchical [`EffectivePermissions`] may permit W+X.
    /// 4. Across **all** virtual aliases in the entire 4-level hierarchy (including 4 KiB, 2 MiB,
    ///    and 1 GiB leaves), any two mappings whose physical frame ranges overlap must agree on:
    ///    - `!writable` whenever any alias is `executable` (strict physical-frame W^X),
    ///    - `writable` (read-only physical frames cannot have a writable alias anywhere),
    ///    - `cache` mode (no WB + WT/UC cache aliasing, ADR-0006 Invariant #5),
    ///    - `user` privilege.
    pub fn audit_invariants_with_scratch<M: PageTableMemory>(
        &self,
        mem: &M,
        require_empty_lower_half: bool,
        runs: &mut [PhysicalAliasRun],
    ) -> Result<usize, PagingError> {
        let phys_limit = 1u64 << self.max_phys_bits;
        if self.pml4_phys.as_u64() >= phys_limit {
            return Err(PagingError::InvalidPhysicalAddress);
        }
        let pml4 = mem.table_ref(self.pml4_phys);
        if require_empty_lower_half
            && pml4.entries[..256]
                .iter()
                .any(|&e| entry_flags(e).contains(PageFlags::PRESENT))
        {
            return Err(PagingError::AuditFailed);
        }

        let mut leaf_count = 0usize;
        let mut run_count = 0usize;

        for (i4, &pml4e) in pml4.entries.iter().enumerate() {
            let f4 = entry_flags(pml4e);
            if !f4.contains(PageFlags::PRESENT) {
                continue;
            }
            if f4.contains(PageFlags::HUGE_PAGE) {
                // Architectural rule: PS bit is reserved on PML4 entries.
                return Err(PagingError::AuditFailed);
            }
            let pdpt_phys = entry_addr(pml4e);
            if pdpt_phys.as_u64() >= phys_limit {
                return Err(PagingError::InvalidPhysicalAddress);
            }
            let anc4_w = f4.contains(PageFlags::WRITABLE);
            let anc4_u = f4.contains(PageFlags::USER);
            let anc4_nx = f4.contains(PageFlags::NO_EXECUTE);

            let pdpt = mem.table_ref(pdpt_phys);
            for (i3, &pdpte) in pdpt.entries.iter().enumerate() {
                let f3 = entry_flags(pdpte);
                if !f3.contains(PageFlags::PRESENT) {
                    continue;
                }
                let p3_addr = entry_addr(pdpte).as_u64();
                if f3.contains(PageFlags::HUGE_PAGE) {
                    if !p3_addr.is_multiple_of(GIB_PAGE_SIZE)
                        || p3_addr
                            .checked_add(GIB_PAGE_SIZE)
                            .is_none_or(|end| end > phys_limit)
                    {
                        return Err(PagingError::InvalidPhysicalAddress);
                    }
                    let eff = EffectivePermissions::from_hierarchy(anc4_w, anc4_u, anc4_nx, f3);
                    if !f3.is_wx_valid() || !eff.is_wx_valid() {
                        return Err(PagingError::WriteExecuteForbidden);
                    }
                    let v = compose_canonical_vaddr(i4, i3, 0, 0);
                    push_alias_run(
                        runs,
                        &mut run_count,
                        v,
                        p3_addr,
                        p3_addr + GIB_PAGE_SIZE,
                        eff,
                    )?;
                    leaf_count += 1;
                    continue;
                }
                if p3_addr >= phys_limit {
                    return Err(PagingError::InvalidPhysicalAddress);
                }
                let anc3_w = anc4_w && f3.contains(PageFlags::WRITABLE);
                let anc3_u = anc4_u && f3.contains(PageFlags::USER);
                let anc3_nx = anc4_nx || f3.contains(PageFlags::NO_EXECUTE);

                let pd = mem.table_ref(PhysicalAddress::new(p3_addr));
                for (i2, &pde) in pd.entries.iter().enumerate() {
                    let f2 = entry_flags(pde);
                    if !f2.contains(PageFlags::PRESENT) {
                        continue;
                    }
                    let p2_addr = entry_addr(pde).as_u64();
                    if f2.contains(PageFlags::HUGE_PAGE) {
                        if !p2_addr.is_multiple_of(LARGE_PAGE_SIZE)
                            || p2_addr
                                .checked_add(LARGE_PAGE_SIZE)
                                .is_none_or(|end| end > phys_limit)
                        {
                            return Err(PagingError::InvalidPhysicalAddress);
                        }
                        let eff = EffectivePermissions::from_hierarchy(anc3_w, anc3_u, anc3_nx, f2);
                        if !f2.is_wx_valid() || !eff.is_wx_valid() {
                            return Err(PagingError::WriteExecuteForbidden);
                        }
                        let v = compose_canonical_vaddr(i4, i3, i2, 0);
                        push_alias_run(
                            runs,
                            &mut run_count,
                            v,
                            p2_addr,
                            p2_addr + LARGE_PAGE_SIZE,
                            eff,
                        )?;
                        leaf_count += 1;
                        continue;
                    }
                    if p2_addr >= phys_limit {
                        return Err(PagingError::InvalidPhysicalAddress);
                    }
                    let anc2_w = anc3_w && f2.contains(PageFlags::WRITABLE);
                    let anc2_u = anc3_u && f2.contains(PageFlags::USER);
                    let anc2_nx = anc3_nx || f2.contains(PageFlags::NO_EXECUTE);

                    let pt = mem.table_ref(PhysicalAddress::new(p2_addr));
                    for (i1, &pte) in pt.entries.iter().enumerate() {
                        let f1 = entry_flags(pte);
                        if !f1.contains(PageFlags::PRESENT) {
                            continue;
                        }
                        let p1_addr = entry_addr(pte).as_u64();
                        if p1_addr
                            .checked_add(PAGE_SIZE)
                            .is_none_or(|end| end > phys_limit)
                        {
                            return Err(PagingError::InvalidPhysicalAddress);
                        }
                        let eff = EffectivePermissions::from_hierarchy(anc2_w, anc2_u, anc2_nx, f1);
                        if !f1.is_wx_valid() || !eff.is_wx_valid() {
                            return Err(PagingError::WriteExecuteForbidden);
                        }
                        let v = compose_canonical_vaddr(i4, i3, i2, i1);
                        push_alias_run(runs, &mut run_count, v, p1_addr, p1_addr + PAGE_SIZE, eff)?;
                        leaf_count += 1;
                    }
                }
            }
        }

        // Pairwise check across all coalesced physical mapping runs for cross-alias conflicts.
        for i in 0..run_count {
            let a = runs[i];
            for b in &runs[(i + 1)..run_count] {
                if a.phys_start < b.phys_end && b.phys_start < a.phys_end {
                    if (a.eff.executable && b.eff.writable) || (b.eff.executable && a.eff.writable)
                    {
                        return Err(PagingError::WriteExecuteAlias);
                    }
                    if a.eff.writable != b.eff.writable {
                        return Err(PagingError::WritableReadOnlyAlias);
                    }
                    if a.eff.cache != b.eff.cache {
                        return Err(PagingError::CacheAttributeAlias);
                    }
                    if a.eff.user != b.eff.user {
                        return Err(PagingError::PrivilegeAlias);
                    }
                }
            }
        }

        Ok(leaf_count)
    }

    /// Maps the RAM-only direct map from `direct_map` into [`DIRECT_MAP_BASE`], preserving each
    /// range's explicit [`MappingPermissions`] (`ReadWrite` vs `ReadOnly`) and never crossing
    /// permission boundaries with 2 MiB huge pages.
    pub fn map_direct_ram<F: FrameSource, M: PageTableMemory>(
        &mut self,
        direct_map: &DirectMapTable,
        frames: &mut F,
        mem: &mut M,
    ) -> Result<(), PagingError> {
        for range in direct_map.ranges() {
            let virt = VirtualAddress::new(
                DIRECT_MAP_BASE
                    .checked_add(range.phys_start)
                    .ok_or(PagingError::InvalidVirtualAddress)?,
            )
            .ok_or(PagingError::InvalidVirtualAddress)?;
            let len = range.phys_end - range.phys_start;
            self.map_range(
                virt,
                PhysicalAddress::new(range.phys_start),
                len,
                range.perms,
                frames,
                mem,
            )?;
        }
        Ok(())
    }

    fn ensure_next_table<F: FrameSource, M: PageTableMemory>(
        &self,
        table_phys: PhysicalAddress,
        index: usize,
        table_flags: PageFlags,
        requested_leaf: MappingPermissions,
        frames: &mut F,
        mem: &mut M,
    ) -> Result<PhysicalAddress, PagingError> {
        let existing = mem.table_ref(table_phys).entries[index];
        let existing_flags = entry_flags(existing);
        if existing_flags.contains(PageFlags::PRESENT) {
            if existing_flags.contains(PageFlags::HUGE_PAGE) {
                return Err(PagingError::AlreadyMapped);
            }
            let expected = requested_leaf.expected_effective();
            if expected.writable && !existing_flags.contains(PageFlags::WRITABLE) {
                return Err(PagingError::IncompatibleParentFlags);
            }
            if expected.executable && existing_flags.contains(PageFlags::NO_EXECUTE) {
                return Err(PagingError::IncompatibleParentFlags);
            }
            return Ok(entry_addr(existing));
        }
        let next_frame = frames.alloc_frame().ok_or(PagingError::OutOfFrames)?;
        let next_phys = next_frame
            .start_address()
            .ok_or(PagingError::InvalidPhysicalAddress)?;
        let encoded = encode_entry_bounded(next_phys, table_flags, self.max_phys_bits)
            .ok_or(PagingError::InvalidPhysicalAddress)?;
        mem.table_mut(next_phys).zero();
        mem.table_mut(table_phys).entries[index] = encoded;
        Ok(next_phys)
    }
}

const fn compose_canonical_vaddr(i4: usize, i3: usize, i2: usize, i1: usize) -> u64 {
    let raw = ((i4 as u64) << 39) | ((i3 as u64) << 30) | ((i2 as u64) << 21) | ((i1 as u64) << 12);
    VirtualAddress::new_truncate(raw).as_u64()
}

fn push_alias_run(
    runs: &mut [PhysicalAliasRun],
    run_count: &mut usize,
    virt_start: u64,
    phys_start: u64,
    phys_end: u64,
    eff: EffectivePermissions,
) -> Result<(), PagingError> {
    if *run_count > 0 {
        let prev = &mut runs[*run_count - 1];
        let prev_virt_end = prev.virt_start + (prev.phys_end - prev.phys_start);
        if prev.phys_end == phys_start && prev_virt_end == virt_start && prev.eff == eff {
            prev.phys_end = phys_end;
            return Ok(());
        }
    }
    if *run_count >= runs.len() {
        return Err(PagingError::OutOfFrames);
    }
    runs[*run_count] = PhysicalAliasRun {
        virt_start,
        phys_start,
        phys_end,
        eff,
    };
    *run_count += 1;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::FrameRange;

    extern crate std;
    use std::collections::BTreeMap;
    use std::vec::Vec;

    struct HostFrames {
        next_frame: u64,
    }

    struct HostTables {
        tables: BTreeMap<u64, PageTable>,
    }

    struct HostEnv {
        frames: HostFrames,
        tables: HostTables,
    }

    impl HostEnv {
        fn new() -> Self {
            Self {
                frames: HostFrames { next_frame: 0x100 },
                tables: HostTables {
                    tables: BTreeMap::new(),
                },
            }
        }
    }

    impl FrameSource for HostFrames {
        fn alloc_frame(&mut self) -> Option<PhysicalFrame> {
            let f = PhysicalFrame::from_number(self.next_frame);
            self.next_frame += 1;
            Some(f)
        }
    }

    // SAFETY: host test map owns one disjoint `PageTable` entry per physical frame address.
    unsafe impl PageTableMemory for HostTables {
        fn table_ref(&self, table_phys: PhysicalAddress) -> &PageTable {
            self.tables
                .get(&table_phys.as_u64())
                .expect("missing table")
        }

        fn table_mut(&mut self, table_phys: PhysicalAddress) -> &mut PageTable {
            self.tables.entry(table_phys.as_u64()).or_default()
        }
    }

    #[test]
    fn wx_flags_and_elf_permissions_reject_write_execute() {
        assert!(!PageFlags::PRESENT.union(PageFlags::WRITABLE).is_wx_valid());
        assert!(
            PageFlags::PRESENT
                .union(PageFlags::WRITABLE)
                .union(PageFlags::NO_EXECUTE)
                .is_wx_valid()
        );
        assert!(PageFlags::PRESENT.is_wx_valid());
        assert_eq!(
            MappingPermissions::from_elf_flags(0b111),
            Err(PagingError::WriteExecuteForbidden)
        );
        assert_eq!(
            MappingPermissions::from_elf_flags(0b101),
            Ok(MappingPermissions::ReadExecute)
        );
        assert_eq!(
            MappingPermissions::from_elf_flags(0b110),
            Ok(MappingPermissions::ReadWrite)
        );
        assert_eq!(
            MappingPermissions::from_elf_flags(0b100),
            Ok(MappingPermissions::ReadOnly)
        );
    }

    #[test]
    fn direct_map_excludes_kernel_image_bootinfo_reserved_mmio_and_preserves_ro_acpi_boundary() {
        let regions = [
            CanonicalRegion {
                frames: FrameRange::new(
                    PhysicalFrame::from_number(0),
                    PhysicalFrame::from_number(1),
                )
                .unwrap(),
                kind: OwnershipKind::Reserved,
            },
            CanonicalRegion {
                frames: FrameRange::new(
                    PhysicalFrame::from_number(1),
                    PhysicalFrame::from_number(512),
                )
                .unwrap(),
                kind: OwnershipKind::Usable,
            },
            // Adjacent AcpiReclaimable at frame 512 MUST be ReadOnly and MUST NOT coalesce with
            // Usable (ReadWrite) into a 2 MiB huge page!
            CanonicalRegion {
                frames: FrameRange::new(
                    PhysicalFrame::from_number(512),
                    PhysicalFrame::from_number(520),
                )
                .unwrap(),
                kind: OwnershipKind::AcpiReclaimable,
            },
            // KernelImage MUST be completely excluded from DirectMapTable so executable/rodata
            // kernel pages never receive writable direct-map aliases.
            CanonicalRegion {
                frames: FrameRange::new(
                    PhysicalFrame::from_number(1024),
                    PhysicalFrame::from_number(1040),
                )
                .unwrap(),
                kind: OwnershipKind::KernelImage,
            },
            // Dead loader BootInfo region excluded unless explicitly added via `include_read_only_span`.
            CanonicalRegion {
                frames: FrameRange::new(
                    PhysicalFrame::from_number(1040),
                    PhysicalFrame::from_number(1050),
                )
                .unwrap(),
                kind: OwnershipKind::BootInfo,
            },
            CanonicalRegion {
                frames: FrameRange::new(
                    PhysicalFrame::from_number(1050),
                    PhysicalFrame::from_number(1056),
                )
                .unwrap(),
                kind: OwnershipKind::UefiRuntime,
            },
            CanonicalRegion {
                frames: FrameRange::new(
                    PhysicalFrame::from_number(0x0008_0000),
                    PhysicalFrame::from_number(0x0008_0100),
                )
                .unwrap(),
                kind: OwnershipKind::Framebuffer,
            },
        ];

        let mut table = DirectMapTable::from_canonical(&regions).unwrap();
        // Include ONLY the single BootInfo struct frame (1040) as ReadOnly.
        table.include_read_only_span(1040 * PAGE_SIZE, 640).unwrap();

        // Must have 3 distinct ranges: Usable (RW), AcpiReclaimable (RO), and BootInfo frame (RO).
        assert_eq!(table.ranges().len(), 3);
        assert_eq!(table.ranges()[0].perms, MappingPermissions::ReadWrite);
        assert_eq!(table.ranges()[1].perms, MappingPermissions::ReadOnly);
        assert_eq!(table.ranges()[2].perms, MappingPermissions::ReadOnly);

        // KernelImage (1024), dead loader frame (1041), Reserved (0), UefiRuntime, and Framebuffer
        // all fail closed!
        assert!(
            table
                .phys_to_virt(PhysicalAddress::new(1024 * PAGE_SIZE))
                .is_none()
        );
        assert!(
            table
                .phys_to_virt(PhysicalAddress::new(1041 * PAGE_SIZE))
                .is_none()
        );
        assert!(table.phys_to_virt(PhysicalAddress::new(0)).is_none());
        assert!(
            table
                .phys_to_virt(PhysicalAddress::new(0x8000_0000))
                .is_none()
        );
        // BootInfo frame is readable (`phys_to_virt` -> Some), NOT writable (`phys_to_virt_writable` -> None)!
        assert!(
            table
                .phys_to_virt(PhysicalAddress::new(1040 * PAGE_SIZE))
                .is_some()
        );
        assert!(
            table
                .phys_to_virt_writable(PhysicalAddress::new(1040 * PAGE_SIZE))
                .is_none()
        );

        let mut env = HostEnv::new();
        let mut space = AddressSpace::new(&mut env.frames, &mut env.tables).unwrap();
        space
            .map_direct_ram(&table, &mut env.frames, &mut env.tables)
            .unwrap();

        // Verify Usable is RW+NX, while AcpiReclaimable and BootInfo are RO+NX!
        let (_, _, usable_eff) = space
            .translate_effective(
                VirtualAddress::new(DIRECT_MAP_BASE + PAGE_SIZE).unwrap(),
                &env.tables,
            )
            .unwrap();
        assert!(usable_eff.writable && !usable_eff.executable);

        let (_, acpi_flags, acpi_eff) = space
            .translate_effective(
                VirtualAddress::new(DIRECT_MAP_BASE + 512 * PAGE_SIZE).unwrap(),
                &env.tables,
            )
            .unwrap();
        assert!(!acpi_eff.writable && !acpi_eff.executable);
        assert!(!acpi_flags.contains(PageFlags::HUGE_PAGE));

        assert!(space.audit_invariants(&env.tables, true).is_ok());
    }

    #[test]
    fn cross_alias_audit_rejects_wx_ro_rw_and_cache_aliases_across_4k_and_2m_pages() {
        // Case 1: Higher-half R-X `.text` page aliased by a 2 MiB ReadWrite direct-map huge page!
        // Every individual PTE is W^X-valid on its own, yet physical W^X is violated!
        {
            let mut env = HostEnv::new();
            let mut space = AddressSpace::new(&mut env.frames, &mut env.tables).unwrap();
            space
                .map_4k(
                    VirtualAddress::new(KERNEL_IMAGE_BASE).unwrap(),
                    PhysicalAddress::new(0x1000_2000),
                    MappingPermissions::ReadExecute,
                    &mut env.frames,
                    &mut env.tables,
                )
                .unwrap();
            space
                .map_2m(
                    VirtualAddress::new(DIRECT_MAP_BASE + 0x1000_0000).unwrap(),
                    PhysicalAddress::new(0x1000_0000),
                    MappingPermissions::ReadWrite,
                    &mut env.frames,
                    &mut env.tables,
                )
                .unwrap();
            assert_eq!(
                space.audit_invariants(&env.tables, true),
                Err(PagingError::WriteExecuteAlias)
            );
        }

        // Case 2: Higher-half ReadOnly `.rodata` page aliased by a ReadWrite direct-map page!
        {
            let mut env = HostEnv::new();
            let mut space = AddressSpace::new(&mut env.frames, &mut env.tables).unwrap();
            space
                .map_4k(
                    VirtualAddress::new(KERNEL_IMAGE_BASE + 0x10_000).unwrap(),
                    PhysicalAddress::new(0x1001_0000),
                    MappingPermissions::ReadOnly,
                    &mut env.frames,
                    &mut env.tables,
                )
                .unwrap();
            space
                .map_4k(
                    VirtualAddress::new(DIRECT_MAP_BASE + 0x1001_0000).unwrap(),
                    PhysicalAddress::new(0x1001_0000),
                    MappingPermissions::ReadWrite,
                    &mut env.frames,
                    &mut env.tables,
                )
                .unwrap();
            assert_eq!(
                space.audit_invariants(&env.tables, true),
                Err(PagingError::WritableReadOnlyAlias)
            );
        }

        // Case 3: Framebuffer MMIO (`WriteThrough`) aliased by a WB `ReadWrite` direct-map page!
        {
            let mut env = HostEnv::new();
            let mut space = AddressSpace::new(&mut env.frames, &mut env.tables).unwrap();
            space
                .map_4k(
                    VirtualAddress::new(MMIO_WINDOW_BASE).unwrap(),
                    PhysicalAddress::new(0x8000_0000),
                    MappingPermissions::FramebufferMmio,
                    &mut env.frames,
                    &mut env.tables,
                )
                .unwrap();
            space
                .map_4k(
                    VirtualAddress::new(DIRECT_MAP_BASE + 0x8000_0000).unwrap(),
                    PhysicalAddress::new(0x8000_0000),
                    MappingPermissions::ReadWrite,
                    &mut env.frames,
                    &mut env.tables,
                )
                .unwrap();
            assert_eq!(
                space.audit_invariants(&env.tables, true),
                Err(PagingError::CacheAttributeAlias)
            );
        }

        // Case 4: Legitimate stack/heap RW+WB frame aliased by RW+WB direct map MUST pass!
        {
            let mut env = HostEnv::new();
            let mut space = AddressSpace::new(&mut env.frames, &mut env.tables).unwrap();
            space
                .map_4k(
                    VirtualAddress::new(KERNEL_HEAP_BASE + PAGE_SIZE).unwrap(),
                    PhysicalAddress::new(0x0040_0000),
                    MappingPermissions::ReadWrite,
                    &mut env.frames,
                    &mut env.tables,
                )
                .unwrap();
            space
                .map_4k(
                    VirtualAddress::new(DIRECT_MAP_BASE + 0x0040_0000).unwrap(),
                    PhysicalAddress::new(0x0040_0000),
                    MappingPermissions::ReadWrite,
                    &mut env.frames,
                    &mut env.tables,
                )
                .unwrap();
            assert_eq!(space.audit_invariants(&env.tables, true), Ok(2));
        }
    }

    #[test]
    fn parent_table_flags_and_max_phys_bits_are_enforced() {
        let mut env = HostEnv::new();
        // Haswell-like 39-bit MAXPHYADDR (`512 GiB` ceiling).
        let mut space =
            AddressSpace::new_with_phys_bits(&mut env.frames, &mut env.tables, 39).unwrap();

        // Mapping a physical frame >= 2^39 must fail with InvalidPhysicalAddress!
        assert_eq!(
            space.map_4k(
                VirtualAddress::new(MMIO_WINDOW_BASE).unwrap(),
                PhysicalAddress::new(1u64 << 39),
                MappingPermissions::MmioUncached,
                &mut env.frames,
                &mut env.tables,
            ),
            Err(PagingError::InvalidPhysicalAddress)
        );

        // Mapping below 2^39 succeeds.
        let v1 = VirtualAddress::new(KERNEL_IMAGE_BASE).unwrap();
        let v2 = VirtualAddress::new(KERNEL_IMAGE_BASE + PAGE_SIZE).unwrap();
        space
            .map_4k(
                v1,
                PhysicalAddress::new(0x1000_0000),
                MappingPermissions::ReadOnly,
                &mut env.frames,
                &mut env.tables,
            )
            .unwrap();

        // Clear WRITABLE on PML4[511] and verify attempting a ReadWrite child fails rather than
        // silently losing write permission!
        let pml4 = space.root_phys();
        env.tables.table_mut(pml4).entries[v1.pml4_index()] &= !PageFlags::WRITABLE.bits();
        assert_eq!(
            space.map_4k(
                v2,
                PhysicalAddress::new(0x1000_1000),
                MappingPermissions::ReadWrite,
                &mut env.frames,
                &mut env.tables,
            ),
            Err(PagingError::IncompatibleParentFlags)
        );
    }

    #[test]
    fn kernel_segment_validator_rejects_shared_conflicting_pages_and_bootstrap_aliases() {
        use malrynth_abi::{KERNEL_PHYS_BASE, SEG_FLAG_EXEC, SEG_FLAG_READ, SEG_FLAG_WRITE};

        let mut out = [ValidatedSegment::EMPTY; MAX_KERNEL_SEGMENTS];

        // Valid layout: `.boot` at phys 0x1000_0000, higher-half `.text` (RX) at 0x1000_2000,
        // `.rodata` (RO) at 0x1000_4000, `.data` (RW) at 0x1000_5000.
        let valid = [
            KernelSegment {
                virt_addr: KERNEL_PHYS_BASE,
                phys_addr: KERNEL_PHYS_BASE,
                mem_size: 0x1000,
                flags: SEG_FLAG_READ | SEG_FLAG_EXEC,
                _reserved: 0,
            },
            KernelSegment {
                virt_addr: KERNEL_VIRT_BASE,
                phys_addr: KERNEL_PHYS_BASE + 0x2000,
                mem_size: 0x1800,
                flags: SEG_FLAG_READ | SEG_FLAG_EXEC,
                _reserved: 0,
            },
            KernelSegment {
                virt_addr: KERNEL_VIRT_BASE + 0x2000,
                phys_addr: KERNEL_PHYS_BASE + 0x4000,
                mem_size: 0x0900,
                flags: SEG_FLAG_READ,
                _reserved: 0,
            },
            KernelSegment {
                virt_addr: KERNEL_VIRT_BASE + 0x3000,
                phys_addr: KERNEL_PHYS_BASE + 0x5000,
                mem_size: 0x1200,
                flags: SEG_FLAG_READ | SEG_FLAG_WRITE,
                _reserved: 0,
            },
        ];
        let count = validate_kernel_segments(&valid, KERNEL_PHYS_BASE, 0x8000, &mut out).unwrap();
        // `.boot` is excluded from post-CR3 mappings; 3 higher-half segments remain.
        assert_eq!(count, 3);

        // Two segments (`.rodata` RO and `.data` RW) sharing physical page `KERNEL_PHYS_BASE + 0x4000`
        // MUST be rejected!
        let mut shared_conflict = valid;
        shared_conflict[3].virt_addr = KERNEL_VIRT_BASE + 0x2900;
        shared_conflict[3].phys_addr = KERNEL_PHYS_BASE + 0x4900;
        assert_eq!(
            validate_kernel_segments(&shared_conflict, KERNEL_PHYS_BASE, 0x8000, &mut out),
            Err(PagingError::InvalidKernelSegment)
        );

        // Higher-half segment aliasing physical `.boot` frame MUST be rejected!
        let mut boot_alias = valid;
        boot_alias[1].phys_addr = KERNEL_PHYS_BASE;
        assert_eq!(
            validate_kernel_segments(&boot_alias, KERNEL_PHYS_BASE, 0x8000, &mut out),
            Err(PagingError::InvalidKernelSegment)
        );
    }

    #[test]
    fn guarded_stack_and_wx_audit_catch_lower_half_or_wx_violations() {
        let mut env = HostEnv::new();
        let mut space = AddressSpace::new(&mut env.frames, &mut env.tables).unwrap();

        let guard_below = VirtualAddress::new(KERNEL_STACK_WINDOW_BASE).unwrap();
        let stack_base =
            VirtualAddress::new(KERNEL_STACK_WINDOW_BASE + KERNEL_STACK_GUARD_SIZE).unwrap();
        let guard_above = VirtualAddress::new(
            KERNEL_STACK_WINDOW_BASE + KERNEL_STACK_GUARD_SIZE + KERNEL_STACK_SIZE,
        )
        .unwrap();

        space
            .map_range(
                stack_base,
                PhysicalAddress::new(0x2000_0000),
                KERNEL_STACK_SIZE,
                MappingPermissions::ReadWrite,
                &mut env.frames,
                &mut env.tables,
            )
            .unwrap();
        assert!(space.translate(guard_below, &env.tables).is_none());
        assert!(space.translate(stack_base, &env.tables).is_some());
        assert!(space.translate(guard_above, &env.tables).is_none());
        assert!(space.audit_invariants(&env.tables, true).is_ok());

        // Injecting a raw W+X leaf into a PT must be caught by `audit_invariants`.
        let pml4 = space.root_phys();
        let bad_virt = VirtualAddress::new(KERNEL_IMAGE_BASE).unwrap();
        space
            .map_4k(
                bad_virt,
                PhysicalAddress::new(0x1000_0000),
                MappingPermissions::ReadExecute,
                &mut env.frames,
                &mut env.tables,
            )
            .unwrap();
        let pdpt = entry_addr(env.tables.table_ref(pml4).entries[bad_virt.pml4_index()]);
        let pd = entry_addr(env.tables.table_ref(pdpt).entries[bad_virt.pdpt_index()]);
        let pt = entry_addr(env.tables.table_ref(pd).entries[bad_virt.pd_index()]);
        env.tables.table_mut(pt).entries[bad_virt.pt_index()] |= PageFlags::WRITABLE.bits();
        assert_eq!(
            space.audit_invariants(&env.tables, true),
            Err(PagingError::WriteExecuteForbidden)
        );
    }

    #[test]
    fn maps_large_2m_and_edge_4k_pages_accurately() {
        let mut env = HostEnv::new();
        let mut space = AddressSpace::new(&mut env.frames, &mut env.tables).unwrap();
        let virt = VirtualAddress::new(DIRECT_MAP_BASE + 0x1FF_F000).unwrap();
        let phys = PhysicalAddress::new(0x1FF_F000);
        let len = PAGE_SIZE + LARGE_PAGE_SIZE + PAGE_SIZE;
        space
            .map_range(
                virt,
                phys,
                len,
                MappingPermissions::ReadWrite,
                &mut env.frames,
                &mut env.tables,
            )
            .unwrap();

        let (t0, _) = space.translate(virt, &env.tables).unwrap();
        let (t1, f1) = space
            .translate(virt.checked_add(PAGE_SIZE + 0x1234).unwrap(), &env.tables)
            .unwrap();
        let (t2, _) = space
            .translate(
                virt.checked_add(PAGE_SIZE + LARGE_PAGE_SIZE).unwrap(),
                &env.tables,
            )
            .unwrap();
        assert_eq!(t0.as_u64(), 0x01FF_F000);
        assert_eq!(t1.as_u64(), 0x0200_1234);
        assert!(f1.contains(PageFlags::HUGE_PAGE));
        assert_eq!(t2.as_u64(), 0x0220_0000);
        let leaves: Vec<_> = [t0, t1, t2].into_iter().collect();
        assert_eq!(leaves.len(), 3);
    }

    #[test]
    fn segment_validation_rejects_non_identity_boot_or_nonlinear_higher_half() {
        let mut out = [ValidatedSegment::EMPTY; MAX_KERNEL_SEGMENTS];
        // Non-identity segment below KERNEL_VIRT_BASE must fail instead of being silently dropped.
        let bad_boot = [
            KernelSegment {
                virt_addr: DIRECT_MAP_BASE + 0x1000_0000,
                phys_addr: 0x1000_0000,
                mem_size: 0x1000,
                flags: malrynth_abi::SEG_FLAG_READ,
                _reserved: 0,
            },
            KernelSegment {
                virt_addr: KERNEL_VIRT_BASE,
                phys_addr: 0x1000_1000,
                mem_size: 0x1000,
                flags: malrynth_abi::SEG_FLAG_READ | malrynth_abi::SEG_FLAG_EXEC,
                _reserved: 0,
            },
        ];
        assert_eq!(
            validate_kernel_segments(&bad_boot, 0x1000_0000, 0x2000, &mut out),
            Err(PagingError::InvalidKernelSegment)
        );

        // Nonlinear higher-half `vaddr - paddr` delta across segments must fail.
        let bad_delta = [
            KernelSegment {
                virt_addr: KERNEL_VIRT_BASE,
                phys_addr: 0x1000_0000,
                mem_size: 0x1000,
                flags: malrynth_abi::SEG_FLAG_READ | malrynth_abi::SEG_FLAG_EXEC,
                _reserved: 0,
            },
            KernelSegment {
                virt_addr: KERNEL_VIRT_BASE + 0x2000,
                phys_addr: 0x1000_1000,
                mem_size: 0x1000,
                flags: malrynth_abi::SEG_FLAG_READ,
                _reserved: 0,
            },
        ];
        assert_eq!(
            validate_kernel_segments(&bad_delta, 0x1000_0000, 0x2000, &mut out),
            Err(PagingError::InvalidKernelSegment)
        );
    }
}
