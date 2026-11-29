//! Physical- and virtual-memory ownership foundation (M1A + M1B).

mod addr;
pub mod heap;
pub mod paging;
mod physical;

pub use addr::{
    FrameRange, LARGE_PAGE_SIZE, PAGE_SIZE, PhysicalAddress, PhysicalFrame, VirtualAddress,
};
pub use heap::{FreeListHeap, HeapStats, KernelHeap};
pub use paging::{
    AddressSpace, DIRECT_MAP_BASE, DIRECT_MAP_LIMIT, DirectMapRange, DirectMapTable, FrameSource,
    KERNEL_HEAP_BASE, KERNEL_HEAP_INITIAL_SIZE, KERNEL_IMAGE_BASE, KERNEL_STACK_GUARD_SIZE,
    KERNEL_STACK_SIZE, KERNEL_STACK_WINDOW_BASE, MMIO_WINDOW_BASE, MMIO_WINDOW_LIMIT,
    MappingPermissions, PageFlags, PageTable, PageTableMemory, PagingError,
};
pub use physical::{
    Accounting, BitmapAllocator, CanonicalRegion, FreeError, MapError, OwnershipKind, RawRegion,
    canonicalize, metadata_frames_required, select_metadata_range,
};
