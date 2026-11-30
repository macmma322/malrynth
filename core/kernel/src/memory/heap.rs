//! Bounded free-list kernel heap allocator for M1B `alloc` bootstrap.
//!
//! Designed for single-core M1B/M1C initialization (upgraded to spinlock protection in M1F
//! before SMP bring-up). Enforces explicit arena bounds, 32-byte minimum block alignment,
//! checked integer arithmetic, bidirectional coalescing, free-list cycle/order invariants, and
//! deterministic double-free / invalid-pointer detection.

use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::mem::{align_of, size_of};
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, Ordering};

const BLOCK_ALIGN: usize = 32;
const FREE_MAGIC: usize = 0x4D4C_595F_4652_4545; // "MLY_FREE"
const ALLOCATED_MAGIC: usize = 0x4D4C_595F_5553_4544; // "MLY_USED"

#[repr(C, align(32))]
struct BlockHeader {
    size: usize,
    state: usize,
    next: *mut BlockHeader,
    requested_align: usize,
}

const _: () = {
    assert!(size_of::<BlockHeader>() == BLOCK_ALIGN);
    assert!(align_of::<BlockHeader>() == BLOCK_ALIGN);
};

/// Errors detected by checked heap operations and invariant verification.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HeapError {
    /// Heap has not been initialized yet.
    Uninitialized,
    /// Caller passed a zero-sized `Layout` directly to `FreeListHeap`.
    ZeroSizedLayout,
    /// Allocation size or alignment overflowed or exhausted free blocks.
    OutOfMemory,
    /// Null pointer passed to deallocation.
    NullPointer,
    /// Pointer or derived header lies outside `[arena_start, arena_end)`.
    OutOfBoundsPointer,
    /// Pointer or header does not satisfy alignment invariants.
    MisalignedPointer,
    /// Block is already in the free list or carries `FREE_MAGIC` (double free).
    DoubleFree,
    /// Block header magic, size, or recorded alignment does not match an active allocation.
    CorruptedHeader,
    /// Free list violated address ordering, coalescing, or total-byte conservation.
    InvariantViolation,
}

/// Accounting snapshot for the M1B kernel heap.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HeapStats {
    /// Total bytes managed by the heap arena.
    pub total_bytes: usize,
    /// Bytes currently allocated (including alignment/header overhead).
    pub used_bytes: usize,
    /// Free bytes available in free-list blocks.
    pub free_bytes: usize,
    /// Number of active outstanding allocations.
    pub active_allocations: usize,
    /// Number of invalid/double-free deallocations rejected safely without corrupting state.
    pub rejected_deallocs: usize,
}

/// Free-list allocator managing one contiguous mapped byte arena.
pub struct FreeListHeap {
    head: *mut BlockHeader,
    arena_start: usize,
    arena_end: usize,
    total_bytes: usize,
    used_bytes: usize,
    active_allocations: usize,
    rejected_deallocs: usize,
    initialized: bool,
}

impl Default for FreeListHeap {
    fn default() -> Self {
        Self::empty()
    }
}

impl FreeListHeap {
    /// Constructs an uninitialized heap. Any allocation before [`Self::init`] returns null.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            head: null_mut(),
            arena_start: 0,
            arena_end: 0,
            total_bytes: 0,
            used_bytes: 0,
            active_allocations: 0,
            rejected_deallocs: 0,
            initialized: false,
        }
    }

    /// Initializes the heap over `[base, base + size)`.
    ///
    /// # Safety
    ///
    /// `[base, base + size)` must be uniquely owned, mapped read-write non-executable memory
    /// valid for `'static` or the lifetime of this allocator.
    pub unsafe fn init(&mut self, base: *mut u8, size: usize) -> bool {
        if self.initialized || base.is_null() {
            return false;
        }
        let raw_start = base as usize;
        let Some(aligned_start) = checked_align_up(raw_start, BLOCK_ALIGN) else {
            return false;
        };
        let Some(offset) = aligned_start.checked_sub(raw_start) else {
            return false;
        };
        let Some(usable_raw) = size.checked_sub(offset) else {
            return false;
        };
        let usable_size = usable_raw & !(BLOCK_ALIGN - 1);
        if usable_size < size_of::<BlockHeader>() * 2 {
            return false;
        }
        let Some(arena_end) = aligned_start.checked_add(usable_size) else {
            return false;
        };

        let header = aligned_start as *mut BlockHeader;
        // SAFETY: `header` is aligned to `BLOCK_ALIGN` and lies within the caller-provided
        // uniquely owned writable arena.
        unsafe {
            header.write(BlockHeader {
                size: usable_size,
                state: FREE_MAGIC,
                next: null_mut(),
                requested_align: 0,
            });
        }
        self.head = header;
        self.arena_start = aligned_start;
        self.arena_end = arena_end;
        self.total_bytes = usable_size;
        self.used_bytes = 0;
        self.active_allocations = 0;
        self.rejected_deallocs = 0;
        self.initialized = true;
        true
    }

    /// Allocates a block satisfying `layout`, or returns null on OOM/uninitialized/ZST.
    ///
    /// Note: Rust's `alloc` collections handle zero-sized types (`ZST`) via dangling non-null
    /// pointers without invoking [`GlobalAlloc::alloc`]. Direct calls with `layout.size() == 0`
    /// return `null_mut()` cleanly without mutating heap state.
    ///
    /// # Safety
    ///
    /// Caller must ensure single-writer access and pass any non-null returned pointer only to
    /// [`Self::dealloc`] / [`Self::try_dealloc`] with the exact same `layout`.
    pub unsafe fn alloc(&mut self, layout: Layout) -> *mut u8 {
        if !self.initialized || layout.size() == 0 {
            return null_mut();
        }
        let req_align = layout.align().max(BLOCK_ALIGN);
        let min_block = size_of::<BlockHeader>();
        let Some(payload_size) = checked_align_up(layout.size(), BLOCK_ALIGN) else {
            return null_mut();
        };

        let mut prev: *mut BlockHeader = null_mut();
        let mut curr = self.head;

        while !curr.is_null() {
            // SAFETY: `curr` is a validated node in our owned free list.
            let (block_size, state, next_block) =
                unsafe { ((*curr).size, (*curr).state, (*curr).next) };
            if state != FREE_MAGIC {
                return null_mut();
            }
            let block_start = curr as usize;
            let Some(block_end) = block_start.checked_add(block_size) else {
                return null_mut();
            };

            let Some(payload_candidate) = block_start.checked_add(min_block) else {
                prev = curr;
                curr = next_block;
                continue;
            };
            let Some(user_start) = checked_align_up(payload_candidate, req_align) else {
                prev = curr;
                curr = next_block;
                continue;
            };
            // Because `block_start`, `min_block`, `req_align`, and `payload_size` are all
            // multiples of `BLOCK_ALIGN` (32), `alloc_start - block_start` and
            // `block_end - needed_end` are exact multiples of `min_block` (0 or >= 32).
            let alloc_start = user_start - min_block;
            let front_gap = alloc_start - block_start;

            let Some(needed_end) = user_start.checked_add(payload_size) else {
                prev = curr;
                curr = next_block;
                continue;
            };
            if needed_end <= block_end {
                let tail_gap = block_end - needed_end;
                let (actual_end, tail_ptr) = if tail_gap >= min_block {
                    let tail = needed_end as *mut BlockHeader;
                    // SAFETY: `tail` lies inside `[block_start, block_end)` and is aligned to
                    // `BLOCK_ALIGN`.
                    unsafe {
                        tail.write(BlockHeader {
                            size: tail_gap,
                            state: FREE_MAGIC,
                            next: next_block,
                            requested_align: 0,
                        });
                    }
                    (needed_end, tail)
                } else {
                    (block_end, next_block)
                };

                let new_next = if front_gap >= min_block {
                    // SAFETY: `curr` remains a valid free-list prefix node of size `front_gap`.
                    unsafe {
                        (*curr).size = front_gap;
                        (*curr).state = FREE_MAGIC;
                        (*curr).next = tail_ptr;
                        (*curr).requested_align = 0;
                    }
                    curr
                } else {
                    tail_ptr
                };

                if prev.is_null() {
                    self.head = new_next;
                } else {
                    // SAFETY: `prev` is a valid free-list node.
                    unsafe {
                        (*prev).next = new_next;
                    }
                }

                let allocated_span = actual_end - alloc_start;
                let alloc_hdr = alloc_start as *mut BlockHeader;
                // SAFETY: `alloc_hdr` is aligned to `BLOCK_ALIGN` and exclusively owned by this
                // allocation until deallocation.
                unsafe {
                    alloc_hdr.write(BlockHeader {
                        size: allocated_span,
                        state: ALLOCATED_MAGIC,
                        next: null_mut(),
                        requested_align: req_align,
                    });
                }
                self.used_bytes += allocated_span;
                self.active_allocations += 1;
                return user_start as *mut u8;
            }

            prev = curr;
            curr = next_block;
        }
        null_mut()
    }

    /// Checked deallocation returning explicit [`HeapError`] on null, out-of-bounds, misaligned,
    /// double-freed, or header-corrupted pointers without corrupting the free list.
    ///
    /// # Safety
    ///
    /// Caller must ensure single-writer access to this [`FreeListHeap`].
    pub unsafe fn try_dealloc(&mut self, ptr: *mut u8, layout: Layout) -> Result<(), HeapError> {
        if !self.initialized {
            return Err(HeapError::Uninitialized);
        }
        if ptr.is_null() {
            self.rejected_deallocs += 1;
            return Err(HeapError::NullPointer);
        }
        let req_align = layout.align().max(BLOCK_ALIGN);
        let user_addr = ptr as usize;
        if !user_addr.is_multiple_of(req_align) {
            self.rejected_deallocs += 1;
            return Err(HeapError::MisalignedPointer);
        }
        let min_block = size_of::<BlockHeader>();
        let Some(hdr_addr) = user_addr.checked_sub(min_block) else {
            self.rejected_deallocs += 1;
            return Err(HeapError::OutOfBoundsPointer);
        };
        if hdr_addr < self.arena_start || hdr_addr >= self.arena_end {
            self.rejected_deallocs += 1;
            return Err(HeapError::OutOfBoundsPointer);
        }
        if !hdr_addr.is_multiple_of(BLOCK_ALIGN) {
            self.rejected_deallocs += 1;
            return Err(HeapError::MisalignedPointer);
        }

        // Walk the ordered free list first: if `hdr_addr` already lies inside any free block,
        // this is a double-free (including when an earlier free coalesced into a neighbor) and
        // we reject before reading or mutating `hdr_addr` as an active header.
        let mut prev: *mut BlockHeader = null_mut();
        let mut curr = self.head;
        let mut steps = 0usize;
        let max_nodes = (self.total_bytes / min_block).saturating_add(1);
        while !curr.is_null() {
            if steps > max_nodes {
                self.rejected_deallocs += 1;
                return Err(HeapError::InvariantViolation);
            }
            steps += 1;
            let curr_addr = curr as usize;
            // SAFETY: `curr` is a node in the arena's owned free list.
            let (curr_size, curr_state, curr_next) =
                unsafe { ((*curr).size, (*curr).state, (*curr).next) };
            if curr_state != FREE_MAGIC {
                self.rejected_deallocs += 1;
                return Err(HeapError::InvariantViolation);
            }
            let Some(curr_end) = curr_addr.checked_add(curr_size) else {
                self.rejected_deallocs += 1;
                return Err(HeapError::InvariantViolation);
            };
            if hdr_addr >= curr_addr && hdr_addr < curr_end {
                self.rejected_deallocs += 1;
                return Err(HeapError::DoubleFree);
            }
            if curr_addr > hdr_addr {
                break;
            }
            prev = curr;
            curr = curr_next;
        }

        let header = hdr_addr as *mut BlockHeader;
        // SAFETY: `hdr_addr` lies inside `[arena_start, arena_end)`, is 32-byte aligned, and
        // does not overlap any free block.
        let (block_size, state, recorded_align) =
            unsafe { ((*header).size, (*header).state, (*header).requested_align) };
        if state == FREE_MAGIC {
            self.rejected_deallocs += 1;
            return Err(HeapError::DoubleFree);
        }
        if state != ALLOCATED_MAGIC || recorded_align != req_align {
            self.rejected_deallocs += 1;
            return Err(HeapError::CorruptedHeader);
        }
        let Some(min_needed) = checked_align_up(layout.size().max(1), BLOCK_ALIGN)
            .and_then(|p| p.checked_add(min_block))
        else {
            self.rejected_deallocs += 1;
            return Err(HeapError::CorruptedHeader);
        };
        if block_size < min_needed || !block_size.is_multiple_of(BLOCK_ALIGN) {
            self.rejected_deallocs += 1;
            return Err(HeapError::CorruptedHeader);
        }
        let Some(block_end) = hdr_addr.checked_add(block_size) else {
            self.rejected_deallocs += 1;
            return Err(HeapError::CorruptedHeader);
        };
        if block_end > self.arena_end || (!curr.is_null() && block_end > curr as usize) {
            self.rejected_deallocs += 1;
            return Err(HeapError::CorruptedHeader);
        }

        self.used_bytes = self.used_bytes.saturating_sub(block_size);
        self.active_allocations = self.active_allocations.saturating_sub(1);

        // SAFETY: `header` is validated and now transitions back to `FREE_MAGIC`, coalescing
        // with `curr` (right neighbor) and/or `prev` (left neighbor) when contiguous.
        unsafe {
            (*header).state = FREE_MAGIC;
            (*header).requested_align = 0;
            (*header).next = curr;
        }
        if !curr.is_null() && block_end == (curr as usize) {
            // SAFETY: `curr` is contiguous immediately after `header`.
            unsafe {
                (*header).size += (*curr).size;
                (*header).next = (*curr).next;
            }
        }

        if prev.is_null() {
            self.head = header;
        } else {
            // SAFETY: `prev` is the validated free-list node immediately preceding `header`.
            unsafe {
                if (prev as usize) + (*prev).size == hdr_addr {
                    (*prev).size += (*header).size;
                    (*prev).next = (*header).next;
                } else {
                    (*prev).next = header;
                }
            }
        }
        Ok(())
    }

    /// Returns a previously allocated pointer to the free list and coalesces neighbors.
    ///
    /// # Safety
    ///
    /// `ptr` must have been returned by [`Self::alloc`] on this heap with `layout` and not yet freed.
    pub unsafe fn dealloc(&mut self, ptr: *mut u8, layout: Layout) {
        // SAFETY: delegates to `try_dealloc`, which rejects invalid/double frees safely.
        let _ = unsafe { self.try_dealloc(ptr, layout) };
    }

    /// Audits the free-list structure: strict ascending non-adjacent order, no cycles, valid
    /// `FREE_MAGIC` tags, alignment, arena bounds, and exact byte conservation.
    pub fn verify_invariants(&self) -> Result<(), HeapError> {
        if !self.initialized {
            return Err(HeapError::Uninitialized);
        }
        let min_block = size_of::<BlockHeader>();
        let max_nodes = (self.total_bytes / min_block).saturating_add(1);
        let mut free_sum = 0usize;
        let mut prev_end = 0usize;
        let mut curr = self.head;
        let mut steps = 0usize;

        while !curr.is_null() {
            if steps > max_nodes {
                return Err(HeapError::InvariantViolation);
            }
            steps += 1;
            let addr = curr as usize;
            if addr < self.arena_start
                || addr >= self.arena_end
                || !addr.is_multiple_of(BLOCK_ALIGN)
                || (prev_end != 0 && addr <= prev_end)
            {
                return Err(HeapError::InvariantViolation);
            }
            // SAFETY: `addr` was verified in-bounds and aligned inside our owned arena.
            let (size, state, next) = unsafe { ((*curr).size, (*curr).state, (*curr).next) };
            if state != FREE_MAGIC || size < min_block || !size.is_multiple_of(BLOCK_ALIGN) {
                return Err(HeapError::InvariantViolation);
            }
            let end = addr
                .checked_add(size)
                .ok_or(HeapError::InvariantViolation)?;
            if end > self.arena_end {
                return Err(HeapError::InvariantViolation);
            }
            free_sum = free_sum
                .checked_add(size)
                .ok_or(HeapError::InvariantViolation)?;
            prev_end = end;
            curr = next;
        }

        if free_sum.checked_add(self.used_bytes) != Some(self.total_bytes) {
            return Err(HeapError::InvariantViolation);
        }
        Ok(())
    }

    /// Returns current heap accounting.
    #[must_use]
    pub const fn stats(&self) -> HeapStats {
        HeapStats {
            total_bytes: self.total_bytes,
            used_bytes: self.used_bytes,
            free_bytes: self.total_bytes.saturating_sub(self.used_bytes),
            active_allocations: self.active_allocations,
            rejected_deallocs: self.rejected_deallocs,
        }
    }
}

/// Global-allocator wrapper around [`FreeListHeap`] with single-core reentrancy protection.
pub struct KernelHeap {
    inner: UnsafeCell<FreeListHeap>,
    busy: AtomicBool,
}

// SAFETY: M1B/M1C run single-core with interrupts disabled; `busy` prevents reentrant aliasing
// (including from panic/exception handlers), and M1F upgrades synchronization before SMP starts.
unsafe impl Sync for KernelHeap {}

impl Default for KernelHeap {
    fn default() -> Self {
        Self::new()
    }
}

impl KernelHeap {
    /// Creates an empty global kernel heap.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            inner: UnsafeCell::new(FreeListHeap::empty()),
            busy: AtomicBool::new(false),
        }
    }

    /// Initializes the backing arena once.
    ///
    /// # Safety
    ///
    /// Same safety contract as [`FreeListHeap::init`].
    pub unsafe fn init(&self, base: *mut u8, size: usize) -> bool {
        if self.busy.swap(true, Ordering::Acquire) {
            return false;
        }
        // SAFETY: `busy` guarantees exclusive single-context access to `inner`.
        let ok = unsafe { (*self.inner.get()).init(base, size) };
        self.busy.store(false, Ordering::Release);
        ok
    }

    /// Verifies internal free-list and byte-accounting invariants.
    pub fn verify_invariants(&self) -> Result<(), HeapError> {
        if self.busy.swap(true, Ordering::Acquire) {
            return Err(HeapError::InvariantViolation);
        }
        // SAFETY: `busy` guarantees exclusive access.
        let res = unsafe { (*self.inner.get()).verify_invariants() };
        self.busy.store(false, Ordering::Release);
        res
    }

    /// Returns a snapshot of heap statistics.
    #[must_use]
    pub fn stats(&self) -> HeapStats {
        if self.busy.swap(true, Ordering::Acquire) {
            return HeapStats {
                total_bytes: 0,
                used_bytes: 0,
                free_bytes: 0,
                active_allocations: 0,
                rejected_deallocs: 0,
            };
        }
        // SAFETY: `busy` guarantees exclusive access.
        let stats = unsafe { (*self.inner.get()).stats() };
        self.busy.store(false, Ordering::Release);
        stats
    }
}

// SAFETY: `GlobalAlloc` delegates to `FreeListHeap` under the `busy` atomic guard.
unsafe impl GlobalAlloc for KernelHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if self.busy.swap(true, Ordering::Acquire) {
            return null_mut();
        }
        // SAFETY: `busy` guarantees exclusive access to `inner`.
        let ptr = unsafe { (*self.inner.get()).alloc(layout) };
        self.busy.store(false, Ordering::Release);
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if self.busy.swap(true, Ordering::Acquire) {
            return;
        }
        // SAFETY: `busy` guarantees exclusive access, and `try_dealloc` validates `ptr`.
        unsafe { (*self.inner.get()).dealloc(ptr, layout) };
        self.busy.store(false, Ordering::Release);
    }
}

const fn checked_align_up(value: usize, align: usize) -> Option<usize> {
    let mask = align - 1;
    match value.checked_add(mask) {
        Some(sum) => Some(sum & !mask),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;
    use std::vec::Vec;

    #[repr(align(4096))]
    struct Arena([u8; 64 * 1024]);

    #[test]
    fn huge_alignment_and_size_overflow_return_null_without_panicking() {
        let mut arena = Arena([0u8; 64 * 1024]);
        let mut heap = FreeListHeap::empty();
        // SAFETY: `arena` is an owned, aligned stack buffer valid for this test.
        assert!(unsafe { heap.init(arena.0.as_mut_ptr(), arena.0.len()) });
        let huge_align = Layout::from_size_align(64, 1usize << 62).unwrap();
        // SAFETY: single-threaded test owning `heap`.
        assert!(unsafe { heap.alloc(huge_align) }.is_null());

        // Near-MAX size that could wrap when rounding up to BLOCK_ALIGN.
        let near_max = Layout::from_size_align(isize::MAX as usize - 7, 8).unwrap();
        // SAFETY: single-threaded test owning `heap`.
        assert!(unsafe { heap.alloc(near_max) }.is_null());
        assert_eq!(heap.verify_invariants(), Ok(()));
    }

    #[test]
    fn zero_sized_allocations_do_not_corrupt_state() {
        let mut arena = Arena([0u8; 64 * 1024]);
        let mut heap = FreeListHeap::empty();
        // SAFETY: `arena` is an owned stack buffer.
        assert!(unsafe { heap.init(arena.0.as_mut_ptr(), arena.0.len()) });
        let baseline = heap.stats();

        let zst = Layout::from_size_align(0, 16).unwrap();
        // SAFETY: single-threaded test owning `heap`.
        let p = unsafe { heap.alloc(zst) };
        assert!(p.is_null());
        assert_eq!(heap.stats(), baseline);
        assert_eq!(heap.verify_invariants(), Ok(()));
    }

    #[test]
    fn allocates_aligns_frees_and_coalesces_back_to_baseline() {
        let mut arena = Arena([0u8; 64 * 1024]);
        let mut heap = FreeListHeap::empty();
        // SAFETY: `arena` is an owned, aligned stack buffer valid for this test.
        assert!(unsafe { heap.init(arena.0.as_mut_ptr(), arena.0.len()) });
        let initial = heap.stats();
        assert_eq!(initial.used_bytes, 0);
        assert_eq!(initial.free_bytes, initial.total_bytes);

        let l1 = Layout::from_size_align(32, 16).unwrap();
        let l2 = Layout::from_size_align(256, 256).unwrap();
        let l3 = Layout::from_size_align(128, 4096).unwrap();

        // SAFETY: single-threaded test owning `heap`.
        let p1 = unsafe { heap.alloc(l1) };
        let p2 = unsafe { heap.alloc(l2) };
        let p3 = unsafe { heap.alloc(l3) };
        assert!(!p1.is_null() && !p2.is_null() && !p3.is_null());
        assert_eq!((p1 as usize) % 16, 0);
        assert_eq!((p2 as usize) % 256, 0);
        assert_eq!((p3 as usize) % 4096, 0);
        assert_eq!(heap.stats().active_allocations, 3);
        assert_eq!(heap.verify_invariants(), Ok(()));

        // Free middle, then edges to exercise full bidirectional coalescing.
        // SAFETY: pointers originated from `heap.alloc` with matching layouts.
        unsafe {
            assert_eq!(heap.try_dealloc(p2, l2), Ok(()));
            assert_eq!(heap.verify_invariants(), Ok(()));
            assert_eq!(heap.try_dealloc(p1, l1), Ok(()));
            assert_eq!(heap.verify_invariants(), Ok(()));
            assert_eq!(heap.try_dealloc(p3, l3), Ok(()));
        }
        assert_eq!(heap.verify_invariants(), Ok(()));
        assert_eq!(heap.stats(), initial);

        // Now an allocation nearly the full arena size must succeed after coalescing.
        let big = Layout::from_size_align(initial.total_bytes - 1024, 64).unwrap();
        // SAFETY: single-threaded test owning `heap`.
        let p_big = unsafe { heap.alloc(big) };
        assert!(!p_big.is_null());
        // SAFETY: matches `p_big` and `big`.
        unsafe { assert_eq!(heap.try_dealloc(p_big, big), Ok(())) };
        assert_eq!(heap.stats(), initial);
    }

    #[test]
    fn exhaustion_and_fragmentation_preserve_free_list_invariants() {
        let mut arena = Arena([0u8; 64 * 1024]);
        let mut heap = FreeListHeap::empty();
        // SAFETY: `arena` is an owned stack buffer.
        assert!(unsafe { heap.init(arena.0.as_mut_ptr(), arena.0.len()) });
        let initial = heap.stats();

        let chunk = Layout::from_size_align(512, 32).unwrap();
        let mut blocks = Vec::new();
        loop {
            // SAFETY: single-threaded test owning `heap`.
            let ptr = unsafe { heap.alloc(chunk) };
            if ptr.is_null() {
                break;
            }
            blocks.push(ptr);
        }
        assert!(blocks.len() >= 100);
        assert_eq!(heap.verify_invariants(), Ok(()));

        // Free every even-indexed block (creating deliberate fragmentation), verify invariants,
        // then free every odd-indexed block and confirm complete coalescing.
        for (idx, &ptr) in blocks.iter().enumerate() {
            if idx % 2 == 0 {
                // SAFETY: `ptr` was allocated with `chunk`.
                unsafe { assert_eq!(heap.try_dealloc(ptr, chunk), Ok(())) };
            }
        }
        assert_eq!(heap.verify_invariants(), Ok(()));
        for (idx, &ptr) in blocks.iter().enumerate() {
            if idx % 2 == 1 {
                // SAFETY: `ptr` was allocated with `chunk`.
                unsafe { assert_eq!(heap.try_dealloc(ptr, chunk), Ok(())) };
            }
        }
        assert_eq!(heap.verify_invariants(), Ok(()));
        assert_eq!(heap.stats(), initial);
    }

    #[test]
    fn double_free_and_invalid_pointers_are_rejected_without_corrupting_heap() {
        let mut arena = Arena([0u8; 64 * 1024]);
        let mut heap = FreeListHeap::empty();
        // SAFETY: `arena` is an owned stack buffer.
        assert!(unsafe { heap.init(arena.0.as_mut_ptr(), arena.0.len()) });

        let layout = Layout::from_size_align(128, 64).unwrap();
        // SAFETY: single-threaded test owning `heap`.
        let p1 = unsafe { heap.alloc(layout) };
        let p2 = unsafe { heap.alloc(layout) };
        assert!(!p1.is_null() && !p2.is_null());

        // First free succeeds.
        // SAFETY: `p1` came from `alloc(layout)`.
        unsafe { assert_eq!(heap.try_dealloc(p1, layout), Ok(())) };
        assert_eq!(heap.verify_invariants(), Ok(()));

        // Second free of `p1` (both uncoalesced and after coalescing with `p2`) MUST fail
        // with `DoubleFree` rather than forming a cycle or corrupting `used_bytes`.
        // SAFETY: testing checked rejection of double-free on owned heap.
        unsafe {
            assert_eq!(heap.try_dealloc(p1, layout), Err(HeapError::DoubleFree));
            assert_eq!(heap.verify_invariants(), Ok(()));

            assert_eq!(heap.try_dealloc(p2, layout), Ok(()));
            assert_eq!(heap.verify_invariants(), Ok(()));

            // Now `p2` was coalesced into the single arena free block; freeing `p2` again
            // must STILL be detected via free-block containment!
            assert_eq!(heap.try_dealloc(p2, layout), Err(HeapError::DoubleFree));
            assert_eq!(
                heap.try_dealloc(null_mut(), layout),
                Err(HeapError::NullPointer)
            );
            assert_eq!(
                heap.try_dealloc((arena.0.as_mut_ptr() as usize + 8) as *mut u8, layout),
                Err(HeapError::MisalignedPointer)
            );
            let mut outside = [0u8; 128];
            let aligned_outside = checked_align_up(outside.as_mut_ptr() as usize, 64).unwrap();
            assert_eq!(
                heap.try_dealloc(aligned_outside as *mut u8, layout),
                Err(HeapError::OutOfBoundsPointer)
            );
        }
        assert_eq!(heap.verify_invariants(), Ok(()));
        assert_eq!(heap.stats().active_allocations, 0);
        assert_eq!(heap.stats().used_bytes, 0);
        assert_eq!(heap.stats().rejected_deallocs, 5);
    }
}
