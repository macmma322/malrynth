//! Hardware-independent 4-level page-table model, W^X enforcement, and RAM-only direct map.
//!
//! Designed per ADR-0004 (`AddressSpace` per-root isolation), ADR-0006 (RAM-only physical
//! direct map), and ADR-0007 (higher-half virtual address space layout). All mapping logic,
//! permission checks, W^X audits, and direct-map exclusion rules are unit-tested on the host.

use super::{
    CanonicalRegion, LARGE_PAGE_SIZE, OwnershipKind, PAGE_SIZE, PhysicalAddress, PhysicalFrame,
    VirtualAddress,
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
/// Guard page bytes below and above the boot kernel stack.
pub const KERNEL_STACK_GUARD_SIZE: u64 = 4 * PAGE_SIZE;
/// Mapped boot kernel stack bytes (64 KiB).
pub const KERNEL_STACK_SIZE: u64 = 64 * 1024;

/// Base of the explicit MMIO window (`PML4[464..480]`).
pub const MMIO_WINDOW_BASE: u64 = 0xFFFF_E800_0000_0000;
/// Exclusive upper bound of the explicit MMIO window (8 TiB).
pub const MMIO_WINDOW_LIMIT: u64 = 0xFFFF_F000_0000_0000;

/// Base of the higher-half kernel image (`PML4[511]`, top 2 GiB).
pub const KERNEL_IMAGE_BASE: u64 = 0xFFFF_FFFF_8000_0000;

const ENTRY_COUNT: usize = 512;
const ADDR_MASK: u64 = 0x000F_FFFF_FFFF_F000;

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
    /// Marks a 2 MiB PD entry as a leaf mapping rather than a PT pointer.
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

    /// Validates the W^X invariant for a present leaf mapping.
    #[must_use]
    pub const fn is_wx_valid(self) -> bool {
        if !self.contains(Self::PRESENT) {
            return true;
        }
        !(self.contains(Self::WRITABLE) && !self.contains(Self::NO_EXECUTE))
    }
}

/// Semantic mapping permissions that make W^X unrepresentable for ordinary mappings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MappingPermissions {
    /// Read-only, non-executable (`R--`).
    ReadOnly,
    /// Read-write, non-executable (`RW-`).
    ReadWrite,
    /// Read-only, executable (`R-X`).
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

/// Page-table construction and audit errors.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PagingError {
    /// Requested mapping attempted simultaneous Write and Execute permissions.
    WriteExecuteForbidden,
    /// Address is not aligned to the requested page size (4 KiB or 2 MiB).
    UnalignedAddress,
    /// Address is non-canonical or overflows the target virtual window.
    InvalidVirtualAddress,
    /// Physical address exceeds 52-bit hardware physical limit or overflows.
    InvalidPhysicalAddress,
    /// Virtual page is already mapped cleanly or conflicts with a huge page.
    AlreadyMapped,
    /// Target page is not currently mapped.
    NotMapped,
    /// Physical frame allocator is exhausted while allocating intermediate tables.
    OutOfFrames,
    /// A present leaf page violated W^X or lower-half isolation during audit.
    AuditFailed,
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

/// Encodes a physical frame/table address and flags into a raw 64-bit entry.
#[must_use]
pub const fn encode_entry(phys: PhysicalAddress, flags: PageFlags) -> Option<u64> {
    let addr = phys.as_u64();
    if (addr & !ADDR_MASK) != 0 {
        return None;
    }
    Some(addr | flags.bits())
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

/// One contiguous physical RAM range covered by the ADR-0006 direct map.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DirectMapRange {
    /// Inclusive physical start address, page-aligned.
    pub phys_start: u64,
    /// Exclusive physical end address, page-aligned.
    pub phys_end: u64,
}

impl DirectMapRange {
    /// Empty range sentinel.
    pub const EMPTY: Self = Self {
        phys_start: 0,
        phys_end: 0,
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

    /// Classifies which M1A ownership kinds may enter the write-back RAM direct map (ADR-0006).
    #[must_use]
    pub const fn is_direct_mappable_ram(kind: OwnershipKind) -> bool {
        matches!(
            kind,
            OwnershipKind::Usable
                | OwnershipKind::KernelImage
                | OwnershipKind::BootInfo
                | OwnershipKind::AcpiReclaimable
                | OwnershipKind::AllocatorMetadata
        )
    }

    /// Builds a coalesced, sorted list of RAM-only direct-map ranges from M1A canonical regions.
    pub fn from_canonical(regions: &[CanonicalRegion]) -> Result<Self, PagingError> {
        let mut table = Self::new();
        for region in regions {
            if !Self::is_direct_mappable_ram(region.kind) || region.frames.is_empty() {
                continue;
            }
            let Some(start) = region.frames.start.start_address() else {
                return Err(PagingError::InvalidPhysicalAddress);
            };
            let Some(end) = region.frames.end.start_address() else {
                return Err(PagingError::InvalidPhysicalAddress);
            };
            let phys_start = start.as_u64();
            let phys_end = end.as_u64();
            if phys_end > (DIRECT_MAP_LIMIT - DIRECT_MAP_BASE) {
                return Err(PagingError::InvalidVirtualAddress);
            }
            if table.len > 0 && table.ranges[table.len - 1].phys_end == phys_start {
                table.ranges[table.len - 1].phys_end = phys_end;
            } else {
                if table.len == MAX_DIRECT_MAP_RANGES {
                    return Err(PagingError::OutOfFrames);
                }
                table.ranges[table.len] = DirectMapRange {
                    phys_start,
                    phys_end,
                };
                table.len += 1;
            }
        }
        Ok(table)
    }

    /// Returns the active RAM-only direct-map ranges.
    #[must_use]
    pub fn ranges(&self) -> &[DirectMapRange] {
        &self.ranges[..self.len]
    }

    /// Converts a physical address to its direct-map virtual address ONLY if positively
    /// classified as direct-mapped RAM (ADR-0006). Returns `None` for reserved/MMIO/holes.
    #[must_use]
    pub fn phys_to_virt(&self, phys: PhysicalAddress) -> Option<VirtualAddress> {
        let addr = phys.as_u64();
        if !self.ranges().iter().any(|r| r.contains(addr)) {
            return None;
        }
        VirtualAddress::new(DIRECT_MAP_BASE.checked_add(addr)?)
    }
}

/// Hardware-independent 4-level page-table root representing an `AddressSpace` (ADR-0004).
pub struct AddressSpace {
    pml4_phys: PhysicalAddress,
}

impl AddressSpace {
    /// Allocates and zeroes a new 4-level PML4 root.
    pub fn new<F: FrameSource, M: PageTableMemory>(
        frames: &mut F,
        mem: &mut M,
    ) -> Result<Self, PagingError> {
        let root_frame = frames.alloc_frame().ok_or(PagingError::OutOfFrames)?;
        let root_phys = root_frame
            .start_address()
            .ok_or(PagingError::InvalidPhysicalAddress)?;
        mem.table_mut(root_phys).zero();
        Ok(Self {
            pml4_phys: root_phys,
        })
    }

    /// Returns the physical address of the PML4 root suitable for `CR3`.
    #[must_use]
    pub const fn root_phys(&self) -> PhysicalAddress {
        self.pml4_phys
    }

    /// Maps one 4 KiB page with strict W^X enforcement.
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
        let pdpt =
            Self::ensure_next_table(self.pml4_phys, virt.pml4_index(), table_flags, frames, mem)?;
        let pd = Self::ensure_next_table(pdpt, virt.pdpt_index(), table_flags, frames, mem)?;
        let pd_entry = mem.table_ref(pd).entries[virt.pd_index()];
        if entry_flags(pd_entry).contains(PageFlags::PRESENT)
            && entry_flags(pd_entry).contains(PageFlags::HUGE_PAGE)
        {
            return Err(PagingError::AlreadyMapped);
        }
        let pt = Self::ensure_next_table(pd, virt.pd_index(), table_flags, frames, mem)?;
        let slot = &mut mem.table_mut(pt).entries[virt.pt_index()];
        if entry_flags(*slot).contains(PageFlags::PRESENT) {
            return Err(PagingError::AlreadyMapped);
        }
        *slot = encode_entry(phys, leaf_flags).ok_or(PagingError::InvalidPhysicalAddress)?;
        Ok(())
    }

    /// Maps one 2 MiB huge page with strict W^X enforcement.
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
        let leaf_flags = perms.to_flags().union(PageFlags::HUGE_PAGE);
        if !leaf_flags.is_wx_valid() {
            return Err(PagingError::WriteExecuteForbidden);
        }

        let table_flags = PageFlags::PRESENT.union(PageFlags::WRITABLE);
        let pdpt =
            Self::ensure_next_table(self.pml4_phys, virt.pml4_index(), table_flags, frames, mem)?;
        let pd = Self::ensure_next_table(pdpt, virt.pdpt_index(), table_flags, frames, mem)?;
        let slot = &mut mem.table_mut(pd).entries[virt.pd_index()];
        if entry_flags(*slot).contains(PageFlags::PRESENT) {
            return Err(PagingError::AlreadyMapped);
        }
        *slot = encode_entry(phys, leaf_flags).ok_or(PagingError::InvalidPhysicalAddress)?;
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
        let pml4e = mem.table_ref(self.pml4_phys).entries[virt.pml4_index()];
        if !entry_flags(pml4e).contains(PageFlags::PRESENT) {
            return None;
        }
        let pdpte = mem.table_ref(entry_addr(pml4e)).entries[virt.pdpt_index()];
        let pdpt_flags = entry_flags(pdpte);
        if !pdpt_flags.contains(PageFlags::PRESENT) {
            return None;
        }
        if pdpt_flags.contains(PageFlags::HUGE_PAGE) {
            let offset = virt.as_u64() & ((1 << 30) - 1);
            return Some((entry_addr(pdpte).checked_add(offset)?, pdpt_flags));
        }
        let pde = mem.table_ref(entry_addr(pdpte)).entries[virt.pd_index()];
        let pd_flags = entry_flags(pde);
        if !pd_flags.contains(PageFlags::PRESENT) {
            return None;
        }
        if pd_flags.contains(PageFlags::HUGE_PAGE) {
            let offset = virt.as_u64() & (LARGE_PAGE_SIZE - 1);
            return Some((entry_addr(pde).checked_add(offset)?, pd_flags));
        }
        let pte = mem.table_ref(entry_addr(pde)).entries[virt.pt_index()];
        let pt_flags = entry_flags(pte);
        if !pt_flags.contains(PageFlags::PRESENT) {
            return None;
        }
        Some((
            entry_addr(pte).checked_add(virt.page_offset() as u64)?,
            pt_flags,
        ))
    }

    /// Audits the entire 4-level hierarchy:
    /// - No present leaf mapping may be both `WRITABLE` and executable (`!NO_EXECUTE`).
    /// - When `require_empty_lower_half` is set, PML4 entries `0..256` must all be unmapped.
    pub fn audit_invariants<M: PageTableMemory>(
        &self,
        mem: &M,
        require_empty_lower_half: bool,
    ) -> Result<usize, PagingError> {
        let pml4 = mem.table_ref(self.pml4_phys);
        if require_empty_lower_half
            && pml4.entries[..256]
                .iter()
                .any(|&e| entry_flags(e).contains(PageFlags::PRESENT))
        {
            return Err(PagingError::AuditFailed);
        }

        let mut leaf_count = 0usize;
        for &pml4e in &pml4.entries {
            if !entry_flags(pml4e).contains(PageFlags::PRESENT) {
                continue;
            }
            let pdpt = mem.table_ref(entry_addr(pml4e));
            for &pdpte in &pdpt.entries {
                let pdpt_flags = entry_flags(pdpte);
                if !pdpt_flags.contains(PageFlags::PRESENT) {
                    continue;
                }
                if pdpt_flags.contains(PageFlags::HUGE_PAGE) {
                    if !pdpt_flags.is_wx_valid() {
                        return Err(PagingError::WriteExecuteForbidden);
                    }
                    leaf_count += 1;
                    continue;
                }
                let pd = mem.table_ref(entry_addr(pdpte));
                for &pde in &pd.entries {
                    let pd_flags = entry_flags(pde);
                    if !pd_flags.contains(PageFlags::PRESENT) {
                        continue;
                    }
                    if pd_flags.contains(PageFlags::HUGE_PAGE) {
                        if !pd_flags.is_wx_valid() {
                            return Err(PagingError::WriteExecuteForbidden);
                        }
                        leaf_count += 1;
                        continue;
                    }
                    let pt = mem.table_ref(entry_addr(pde));
                    for &pte in &pt.entries {
                        let pt_flags = entry_flags(pte);
                        if !pt_flags.contains(PageFlags::PRESENT) {
                            continue;
                        }
                        if !pt_flags.is_wx_valid() {
                            return Err(PagingError::WriteExecuteForbidden);
                        }
                        leaf_count += 1;
                    }
                }
            }
        }
        Ok(leaf_count)
    }

    /// Maps the RAM-only direct map from `direct_map` into [`DIRECT_MAP_BASE`].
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
                MappingPermissions::ReadWrite,
                frames,
                mem,
            )?;
        }
        Ok(())
    }

    fn ensure_next_table<F: FrameSource, M: PageTableMemory>(
        table_phys: PhysicalAddress,
        index: usize,
        table_flags: PageFlags,
        frames: &mut F,
        mem: &mut M,
    ) -> Result<PhysicalAddress, PagingError> {
        let existing = mem.table_ref(table_phys).entries[index];
        if entry_flags(existing).contains(PageFlags::PRESENT) {
            return Ok(entry_addr(existing));
        }
        let next_frame = frames.alloc_frame().ok_or(PagingError::OutOfFrames)?;
        let next_phys = next_frame
            .start_address()
            .ok_or(PagingError::InvalidPhysicalAddress)?;
        mem.table_mut(next_phys).zero();
        mem.table_mut(table_phys).entries[index] =
            encode_entry(next_phys, table_flags).ok_or(PagingError::InvalidPhysicalAddress)?;
        Ok(next_phys)
    }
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
    fn direct_map_excludes_reserved_mmio_uefi_runtime_and_gaps() {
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
                    PhysicalFrame::from_number(1024),
                )
                .unwrap(),
                kind: OwnershipKind::Usable,
            },
            CanonicalRegion {
                frames: FrameRange::new(
                    PhysicalFrame::from_number(1024),
                    PhysicalFrame::from_number(1040),
                )
                .unwrap(),
                kind: OwnershipKind::KernelImage,
            },
            CanonicalRegion {
                frames: FrameRange::new(
                    PhysicalFrame::from_number(1040),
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

        let table = DirectMapTable::from_canonical(&regions).unwrap();
        // Frames 1..1040 coalesce into one RAM direct-map range.
        assert_eq!(table.ranges().len(), 1);
        assert_eq!(table.ranges()[0].phys_start, PAGE_SIZE);
        assert_eq!(table.ranges()[0].phys_end, 1040 * PAGE_SIZE);

        // Frame 0 (Reserved), UEFI runtime, gaps, and Framebuffer must fail closed.
        assert!(table.phys_to_virt(PhysicalAddress::new(0)).is_none());
        assert!(
            table
                .phys_to_virt(PhysicalAddress::new(1040 * PAGE_SIZE))
                .is_none()
        );
        assert!(
            table
                .phys_to_virt(PhysicalAddress::new(0x8000_0000))
                .is_none()
        );
        assert!(
            table
                .phys_to_virt(PhysicalAddress::new(0xDEAD_0000))
                .is_none()
        );

        // Usable / KernelImage RAM translates into DIRECT_MAP_BASE + phys.
        assert_eq!(
            table.phys_to_virt(PhysicalAddress::new(PAGE_SIZE)),
            VirtualAddress::new(DIRECT_MAP_BASE + PAGE_SIZE)
        );

        let mut env = HostEnv::new();
        let mut space = AddressSpace::new(&mut env.frames, &mut env.tables).unwrap();
        space
            .map_direct_ram(&table, &mut env.frames, &mut env.tables)
            .unwrap();

        // Direct-mapped RAM must be RW + NX (never executable).
        let (phys, flags) = space
            .translate(
                VirtualAddress::new(DIRECT_MAP_BASE + PAGE_SIZE).unwrap(),
                &env.tables,
            )
            .unwrap();
        assert_eq!(phys.as_u64(), PAGE_SIZE);
        assert!(flags.contains(PageFlags::WRITABLE));
        assert!(flags.contains(PageFlags::NO_EXECUTE));

        // Reserved / MMIO remain unmapped in the direct map.
        assert!(
            space
                .translate(VirtualAddress::new(DIRECT_MAP_BASE).unwrap(), &env.tables)
                .is_none()
        );
        assert!(
            space
                .translate(
                    VirtualAddress::new(DIRECT_MAP_BASE + 0x8000_0000).unwrap(),
                    &env.tables
                )
                .is_none()
        );
        assert!(space.audit_invariants(&env.tables, true).is_ok());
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
        // 4 KiB leading edge + 2 MiB aligned middle + 4 KiB trailing edge.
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
}
