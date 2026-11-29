//! Bounded free-list kernel heap allocator for M1B `alloc` bootstrap.
//!
//! Designed for single-core M1B initialization (upgraded to spinlock protection in M1F before
//! SMP bring-up). All allocation, alignment, splitting, and coalescing logic operates on an
//! explicitly mapped virtual heap arena and is unit-tested on host buffers.

use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::mem::{align_of, size_of};
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, Ordering};

const BLOCK_ALIGN: usize = align_of::<BlockHeader>();

#[repr(C)]
struct BlockHeader {
    size: usize,
    next: *mut BlockHeader,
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
}

/// Free-list allocator managing one contiguous mapped byte arena.
pub struct FreeListHeap {
    head: *mut BlockHeader,
    total_bytes: usize,
    used_bytes: usize,
    active_allocations: usize,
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
            total_bytes: 0,
            used_bytes: 0,
            active_allocations: 0,
            initialized: false,
        }
    }

    /// Initializes the heap over `[base, base + size)`.
    ///
    /// # Safety
    ///
    /// `[base, base + size)` must be uniquely owned, mapped read-write non-executable memory
    /// valid for `'static` or the lifetime of this allocator, with `size` >= header size.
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
        let Some(usable_size) = size.checked_sub(offset) else {
            return false;
        };
        let usable_size = usable_size & !(BLOCK_ALIGN - 1);
        if usable_size < size_of::<BlockHeader>() * 2 {
            return false;
        }

        let header = aligned_start as *mut BlockHeader;
        // SAFETY: `header` is aligned to `BLOCK_ALIGN` and lies within the caller-provided
        // uniquely owned writable arena.
        unsafe {
            header.write(BlockHeader {
                size: usable_size,
                next: null_mut(),
            });
        }
        self.head = header;
        self.total_bytes = usable_size;
        self.used_bytes = 0;
        self.active_allocations = 0;
        self.initialized = true;
        true
    }

    /// Allocates a block satisfying `layout`, or returns null on OOM/uninitialized.
    ///
    /// # Safety
    ///
    /// Caller must ensure single-writer access and pass the returned pointer only to [`Self::dealloc`]
    /// with the exact same `layout`.
    pub unsafe fn alloc(&mut self, layout: Layout) -> *mut u8 {
        if !self.initialized || layout.size() == 0 {
            return null_mut();
        }
        let req_align = layout.align().max(BLOCK_ALIGN);
        let min_block = size_of::<BlockHeader>();

        let mut prev: *mut BlockHeader = null_mut();
        let mut curr = self.head;

        while !curr.is_null() {
            // SAFETY: `curr` is a valid node in our owned free list.
            let (block_size, next_block) = unsafe { ((*curr).size, (*curr).next) };
            let block_start = curr as usize;
            let Some(block_end) = block_start.checked_add(block_size) else {
                return null_mut();
            };

            let Some(payload_candidate) = block_start.checked_add(min_block) else {
                return null_mut();
            };
            let Some(user_start) = checked_align_up(payload_candidate, req_align) else {
                return null_mut();
            };
            let alloc_start = user_start - min_block;
            let front_gap = alloc_start - block_start;

            // If there is a front gap too small to hold a free block header, advance user_start
            // so the front gap fits a BlockHeader cleanly.
            let (alloc_start, user_start, front_gap) = if front_gap > 0 && front_gap < min_block {
                let Some(min_shifted) = block_start.checked_add(min_block * 2) else {
                    return null_mut();
                };
                let Some(shifted) = checked_align_up(min_shifted, req_align) else {
                    return null_mut();
                };
                let a_start = shifted - min_block;
                (a_start, shifted, a_start - block_start)
            } else {
                (alloc_start, user_start, front_gap)
            };

            let Some(payload_size) = checked_align_up(layout.size(), BLOCK_ALIGN) else {
                return null_mut();
            };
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
                    // `BLOCK_ALIGN` because `payload_size` and `user_start` are `BLOCK_ALIGN`-aligned.
                    unsafe {
                        tail.write(BlockHeader {
                            size: tail_gap,
                            next: next_block,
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
                        (*curr).next = tail_ptr;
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
                // allocation until `dealloc`.
                unsafe {
                    alloc_hdr.write(BlockHeader {
                        size: allocated_span,
                        next: null_mut(),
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

    /// Returns a previously allocated pointer to the free list and coalesces neighbors.
    ///
    /// # Safety
    ///
    /// `ptr` must have been returned by [`Self::alloc`] on this heap and not yet freed.
    pub unsafe fn dealloc(&mut self, ptr: *mut u8, _layout: Layout) {
        if !self.initialized || ptr.is_null() {
            return;
        }
        let header = (ptr as usize - size_of::<BlockHeader>()) as *mut BlockHeader;
        // SAFETY: `ptr` came from `Self::alloc`, which stored the allocation `BlockHeader`
        // immediately preceding `ptr`.
        let block_size = unsafe { (*header).size };
        self.used_bytes = self.used_bytes.saturating_sub(block_size);
        self.active_allocations = self.active_allocations.saturating_sub(1);

        let mut prev: *mut BlockHeader = null_mut();
        let mut curr = self.head;
        while !curr.is_null() && (curr as usize) < (header as usize) {
            prev = curr;
            // SAFETY: `curr` is a valid free-list node.
            curr = unsafe { (*curr).next };
        }

        // Insert `header` between `prev` and `curr`, coalescing when adjacent.
        // SAFETY: `header` is exclusively owned by this deallocation.
        unsafe {
            (*header).next = curr;
        }
        if !curr.is_null() && (header as usize) + block_size == (curr as usize) {
            // SAFETY: `curr` is physically contiguous immediately after `header`.
            unsafe {
                (*header).size += (*curr).size;
                (*header).next = (*curr).next;
            }
        }

        if prev.is_null() {
            self.head = header;
        } else {
            // SAFETY: `prev` is a valid free-list node before `header`.
            unsafe {
                if (prev as usize) + (*prev).size == (header as usize) {
                    (*prev).size += (*header).size;
                    (*prev).next = (*header).next;
                } else {
                    (*prev).next = header;
                }
            }
        }
    }

    /// Returns current heap accounting.
    #[must_use]
    pub const fn stats(&self) -> HeapStats {
        HeapStats {
            total_bytes: self.total_bytes,
            used_bytes: self.used_bytes,
            free_bytes: self.total_bytes.saturating_sub(self.used_bytes),
            active_allocations: self.active_allocations,
        }
    }
}

/// Global-allocator wrapper around [`FreeListHeap`] with single-core reentrancy protection.
pub struct KernelHeap {
    inner: UnsafeCell<FreeListHeap>,
    busy: AtomicBool,
}

// SAFETY: M1B is single-core with interrupts disabled; `busy` prevents reentrant aliasing,
// and M1F upgrades synchronization before SMP starts.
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

    /// Returns a snapshot of heap statistics.
    #[must_use]
    pub fn stats(&self) -> HeapStats {
        if self.busy.swap(true, Ordering::Acquire) {
            return HeapStats {
                total_bytes: 0,
                used_bytes: 0,
                free_bytes: 0,
                active_allocations: 0,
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
        // SAFETY: `busy` guarantees exclusive access, and `GlobalAlloc` caller guarantees `ptr`
        // came from `alloc` with `layout`.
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

    #[repr(align(4096))]
    struct Arena([u8; 64 * 1024]);

    #[test]
    fn huge_alignment_returns_null_without_panicking() {
        let mut arena = Arena([0u8; 64 * 1024]);
        let mut heap = FreeListHeap::empty();
        // SAFETY: `arena` is an owned, aligned stack buffer valid for this test.
        assert!(unsafe { heap.init(arena.0.as_mut_ptr(), arena.0.len()) });
        let huge_align = Layout::from_size_align(64, 1usize << 62).unwrap();
        // SAFETY: single-threaded test owning `heap`.
        assert!(unsafe { heap.alloc(huge_align) }.is_null());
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
        let l3 = Layout::from_size_align(128, 64).unwrap();

        // SAFETY: single-threaded test owning `heap`.
        let p1 = unsafe { heap.alloc(l1) };
        let p2 = unsafe { heap.alloc(l2) };
        let p3 = unsafe { heap.alloc(l3) };
        assert!(!p1.is_null() && !p2.is_null() && !p3.is_null());
        assert_eq!((p1 as usize) % 16, 0);
        assert_eq!((p2 as usize) % 256, 0);
        assert_eq!((p3 as usize) % 64, 0);
        assert_eq!(heap.stats().active_allocations, 3);

        // Free middle, then edges to exercise full bidirectional coalescing.
        // SAFETY: pointers originated from `heap.alloc` with matching layouts.
        unsafe {
            heap.dealloc(p2, l2);
            heap.dealloc(p1, l1);
            heap.dealloc(p3, l3);
        }
        assert_eq!(heap.stats(), initial);

        // Now an allocation nearly the full arena size must succeed after coalescing.
        let big = Layout::from_size_align(initial.total_bytes - 1024, 64).unwrap();
        // SAFETY: single-threaded test owning `heap`.
        let p_big = unsafe { heap.alloc(big) };
        assert!(!p_big.is_null());
        // SAFETY: matches `p_big` and `big`.
        unsafe { heap.dealloc(p_big, big) };
        assert_eq!(heap.stats(), initial);
    }

    #[test]
    fn oom_returns_null_without_corrupting_heap() {
        let mut arena = Arena([0u8; 64 * 1024]);
        let mut heap = FreeListHeap::empty();
        // SAFETY: `arena` is an owned stack buffer.
        assert!(unsafe { heap.init(arena.0.as_mut_ptr(), arena.0.len()) });
        let before = heap.stats();

        let huge = Layout::from_size_align(128 * 1024, 8).unwrap();
        // SAFETY: single-threaded test owning `heap`.
        assert!(unsafe { heap.alloc(huge) }.is_null());
        assert_eq!(heap.stats(), before);
    }
}
