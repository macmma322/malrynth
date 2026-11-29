//! Physical- and virtual-memory ownership foundation (M1A + M1B).

mod addr;
pub mod heap;
pub mod paging;
mod physical;

pub use addr::{
    FrameRange, LARGE_PAGE_SIZE, PAGE_SIZE, PhysicalAddress, PhysicalFrame, VirtualAddress,
};
pub use heap::{FreeListHeap, HeapError, HeapStats, KernelHeap};
pub use paging::{
    ARCH_MAX_PHYS_BITS, AddressSpace, CacheMode, DIRECT_MAP_BASE, DIRECT_MAP_LIMIT,
    DOUBLE_FAULT_STACK_BASE, DOUBLE_FAULT_STACK_SIZE, DirectMapRange, DirectMapTable,
    EffectivePermissions, FrameSource, KERNEL_HEAP_BASE, KERNEL_HEAP_INITIAL_SIZE,
    KERNEL_IMAGE_BASE, KERNEL_STACK_GUARD_SIZE, KERNEL_STACK_SIZE, KERNEL_STACK_WINDOW_BASE,
    MMIO_WINDOW_BASE, MMIO_WINDOW_LIMIT, MappingPermissions, PageFlags, PageTable, PageTableMemory,
    PagingError, PhysicalAliasRun, ValidatedSegment, validate_kernel_segments,
};
pub use physical::{
    Accounting, BitmapAllocator, CanonicalRegion, FreeError, MAX_RAW_REGIONS, MapError,
    OwnershipKind, RawRegion, canonicalize, metadata_frames_required, select_metadata_range,
    select_metadata_range_below,
};
