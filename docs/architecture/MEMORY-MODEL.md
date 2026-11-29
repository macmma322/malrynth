# Malrynth Memory Model

**Status:** ACCEPTED for M1A/M1B architecture; M1A implemented, M1B in progress.
**Depends on:** [ADR-0004](../adr/ADR-0004-kernel-object-model.md), [ADR-0006](../adr/ADR-0006-physical-direct-map-scope.md), [ADR-0007](../adr/ADR-0007-virtual-address-space-layout.md), [M1A](../roadmap/M1A-PHYSICAL-MEMORY.md).

## Overview

Malrynth separates physical-frame ownership (M1A) from virtual address mapping (M1B) and future
capability-backed `AddressSpace` / `MemoryObject` management (M3):

1. **Physical memory layer (M1A):** Canonicalizes the untrusted firmware memory map into sorted,
   non-overlapping page-granular `CanonicalRegion` records, reserves firmware/kernel/handoff/
   framebuffer/metadata ranges, and manages allocatable RAM via a deterministic two-bitmap
   `BitmapAllocator`.
2. **Kernel virtual layout and 4-level page tables (M1B):** Establishes the canonical higher-half
   virtual address space defined in ADR-0007, enforces W^X segment permissions, guards kernel
   stacks, builds the RAM-only direct map, maps validated MMIO explicitly, and provides the
   bootstrap kernel heap (`alloc`).
3. **Per-process `AddressSpace` objects (M2/M3):** Builds on M1B's page-table abstraction so
   every address space owns an isolated PML4 root with shared kernel higher-half entries and
   capability-attenuated user-space mappings in the lower half.

## Address space invariants

1. **W^X everywhere:** No page table entry may ever carry both write (`WRITABLE`) and execute
   (`!NO_EXECUTE`) permissions simultaneously. Page-table builder APIs reject `WRITABLE |
   EXECUTABLE` requests at construction time.
2. **NX enabled before switching to Malrynth tables:** `IA32_EFER.NXE` is enabled prior to
   loading any page table containing `NO_EXECUTE` entries, and `CR0.WP` is enabled so kernel
   read-only segments cannot be overwritten silently from ring 0.
3. **RAM-only direct map (ADR-0006):** Only physical regions classified as ordinary WB-safe RAM
   (`Usable`, `KernelImage`, `BootInfo`, `AcpiReclaimable`, `AllocatorMetadata`) enter the direct
   map (`0xFFFF_8000_0000_0000+`). `Reserved`, gaps, `UefiRuntime`, and `Framebuffer`/MMIO remain
   unmapped in the direct map.
4. **No cache-attribute aliasing:** Physical pages mapped in the Explicit MMIO Window are
   disjoint from the RAM direct map.
5. **Guarded kernel stacks:** Every mapped kernel stack is bracketed by at least one unmapped
   4 KiB guard page (`PRESENT = 0`) so stack overflow traps with a page fault instead of silently
   corrupting adjacent kernel memory.
6. **`AddressSpace` abstraction:** Page-table operations are encapsulated in a `PageTableRoot` /
   `AddressSpace` structure rather than assuming a single static global page table, preserving
   ADR-0004's per-process isolation path.

## Kernel heap (`alloc`) bootstrap

M1B provides a bounded kernel heap mapped in the Kernel Heap window
(`0xFFFF_C000_0000_0000+`, `RW-`, `NX`), backed by physical frames allocated from the M1A
`BitmapAllocator` and flanked by unmapped guard pages. The heap supports `extern crate alloc`
via a minimal linked-list / free-block allocator suitable for single-core M1B initialization (and
later wrapped in a spinlock in M1F before SMP bring-up).

## Verification requirements

- **Host unit tests:**
  - Page-table index calculation, flag translation, and W^X invariant enforcement (rejecting
    writable+executable mappings).
  - Direct-map filter proving `Reserved`, `Framebuffer`, `UefiRuntime`, and gaps are never
    included in direct-map plans, and `phys -> virt` fails closed for unmapped addresses.
  - Guard-page reservation around kernel stacks and heap bounds.
  - Heap allocator alloc/free/coalesce/OOM/alignment invariants on host buffers.
- **Live QEMU validation:**
  - Transition from physical `.boot` trampoline into `0xFFFF_FFFF_8000_0000+` higher half.
  - Switch `CR3` to Malrynth-owned page tables and `RSP` to guarded higher-half kernel stack.
  - Live `alloc` (`Vec`/`Box`) self-test and page-table walk verification (`W^X`, guard pages,
    direct-map exclusions).
  - Existing M0 (`MALRYNTH_M0_BOOT_OK`), M1A (`MALRYNTH_M1A_MEMORY_OK`), panic-path backtrace,
    and build reproducibility gates remain green.
