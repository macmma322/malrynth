# Malrynth Memory Model

**Status:** M1A physical-ownership model ACCEPTED; M1B virtual-memory layout and cross-alias W^X model PROPOSED (implemented as `EXPERIMENTAL` pending maintainer acceptance of [ADR-0007](../adr/ADR-0007-virtual-address-space-layout.md)).
**Depends on:** [ADR-0004](../adr/ADR-0004-kernel-object-model.md), [ADR-0006](../adr/ADR-0006-physical-direct-map-scope.md), [ADR-0007](../adr/ADR-0007-virtual-address-space-layout.md), [M1A](../roadmap/M1A-PHYSICAL-MEMORY.md).

## Overview

Malrynth separates physical-frame ownership (M1A) from virtual address mapping (M1B) and future
capability-backed `AddressSpace` / `MemoryObject` management (M3):

1. **Physical memory layer (M1A):** Canonicalizes the untrusted firmware memory map into sorted,
   non-overlapping page-granular `CanonicalRegion` records, reserves firmware/kernel/handoff/
   framebuffer/metadata ranges, and manages allocatable RAM via a deterministic two-bitmap
   `BitmapAllocator` (supporting bounded `< 4 GiB` bootstrap frame selection before `CR3` switches
   and full-RAM frame allocation afterwards).
2. **Kernel virtual layout and 4-level page tables (M1B):** Establishes the canonical higher-half
   virtual address space proposed in ADR-0007, enforces hierarchical and cross-alias physical W^X
   permissions, guards kernel and exception stacks, builds the RAM-only direct map, maps validated
   MMIO explicitly, and provides the bounded bootstrap kernel heap (`alloc`).
3. **Per-process `AddressSpace` objects (M2/M3):** Builds on M1B's `AddressSpace` abstraction so
   every address space owns an isolated PML4 root with shared kernel higher-half entries and
   capability-attenuated user-space mappings in the lower half.

## Address space invariants

1. **Physical-frame W^X and read-only integrity across all aliases:** Neither raw leaf PTE flags nor
   hierarchical effective permissions (`PML4`..`PT`) may permit simultaneous write and execute, AND
   no executable (`.text`) or read-only (`.rodata`, `BootInfo`, `AcpiReclaimable`) physical frame
   may possess a writable virtual alias anywhere in the `AddressSpace`.
2. **Hardware protection controls verified live:** `IA32_EFER.NXE` (bit 11) and `CR0.WP` (bit 16)
   are enabled before activating Malrynth tables and explicitly re-verified after switching `CR3`,
   alongside `CR4.LA57 == 0` and `CPUID` `MAXPHYADDR` bounds on every PTE physical address.
3. **Scoped RAM-only direct map (ADR-0006):**
   - `Usable` and `AllocatorMetadata` enter `DIRECT_MAP_BASE` (`0xFFFF_8000_0000_0000+`) as `RW-` + `NX` (WB).
   - `AcpiReclaimable` and the validated `BootInfo` struct page(s) enter `DIRECT_MAP_BASE` as `R--` + `NX` (WB), never coalescing across `ReadOnly`/`ReadWrite` boundaries into 2 MiB huge pages.
   - `KernelImage`, dead UEFI loader regions, `Reserved`, gaps, `UefiRuntime`, and `Framebuffer`
     remain unmapped in the direct map, and temporary `.boot`/`.boot.bss` pages are retired after `CR3`.
4. **No cache-attribute aliasing:** Physical pages mapped in the Explicit MMIO Window are disjoint
   from the RAM direct map and verified against cache-mode conflicts by `audit_invariants_with_scratch`.
5. **Guarded stacks:** Every mapped boot and IST exception stack is bracketed by unmapped guard
   pages (`PRESENT = 0`) below and above so stack overflow or underflow traps with a page fault.
6. **Pre-`CR3` independence from UEFI stack placement:** `.text.boot` switches onto a dedicated
   64 KiB `.bss.boot` stack below 4 GiB immediately upon loading bootstrap `CR3`, and constrains
   early metadata and page-table allocations below `BOOTSTRAP_IDENTITY_LIMIT` (`4 GiB`).

## Kernel heap (`alloc`) bootstrap

M1B provides a bounded kernel heap mapped in the Kernel Heap window
(`0xFFFF_C000_0000_0000+`, `RW-`, `NX`), backed by physical frames allocated from the M1A
`BitmapAllocator` and flanked by unmapped guard pages. `FreeListHeap` enforces 32-byte block
alignment, arena bounds, magic state tags (`FREE_MAGIC` / `ALLOCATED_MAGIC`), bidirectional
coalescing, `verify_invariants()` cycle/byte-conservation checks, and safe rejection of double-free
or invalid pointers.

## Verification requirements

- **Host unit tests:**
  - Hierarchical effective permission computation, parent-flag conflict detection, `MAXPHYADDR`
    bounds, and cross-alias physical permission & cache-mode auditing across 4 KiB and 2 MiB leaves.
  - Direct-map exclusion of `KernelImage`, dead `BootInfo` allocations, `Reserved`, `UefiRuntime`,
    and `Framebuffer`, plus non-coalescing of `ReadOnly` `AcpiReclaimable` with `ReadWrite` `Usable`.
  - Kernel segment validation rejecting conflicting shared physical/virtual pages and `.boot` aliases.
  - Heap alignment, overflow, fragmentation, exhaustion, ZST, and double-free rejection tests.
- **Live QEMU validation:**
  - Multi-RAM boots (including `>= 4 GiB` configurations exercising high UEFI stacks and high RAM),
    `CR0.WP` / `EFER.NXE` / `CR3` verification, `alloc` + heap invariant self-check, and M1C fault
    injection proving live guard-page, read-only, unmapped, and NX fault trapping.
