# ADR-0007 — Kernel Virtual Address Space Layout and M1B Transition

- **Status:** ACCEPTED (2026-11-29). Constrains **M1B** and all subsequent kernel virtual-memory work.
- **Deciders:** Nikolay Nikolov Georgiev (founder) / M1B architectural gate
- **Depends on:** [ADR-0003](ADR-0003-toolchain-and-targets.md), [ADR-0004](ADR-0004-kernel-object-model.md), [ADR-0006](ADR-0006-physical-direct-map-scope.md), [M1](../roadmap/M1.md)
- **Review trigger:** 5-level paging (LA57) adoption, KASLR relocation, or M3 `AddressSpace` capability integration.

## Context

M1A established physical-memory ownership and a deterministic bitmap allocator while running
identity-mapped at `KERNEL_PHYS_BASE = 0x1000_0000` under page tables left by UEFI. M1B must
replace those inherited tables with Malrynth-owned 4-level x86-64 page tables, move the kernel to
the higher half (`0xFFFF_FFFF_8000_0000`), enforce strict W^X permissions across ELF `PT_LOAD`
segments, guard kernel stacks, establish a RAM-only physical direct map per ADR-0006, and
bootstrap the M1 kernel heap (`alloc`).

Three deferred questions from M1 and ADR-0003/ADR-0006 must be settled before writing page-table
code:

1. **Exact higher-half virtual address space layout.**
2. **Eager vs. lazy construction of the RAM-only direct map** (deferred by ADR-0006).
3. **Whether `-C code-model=kernel` requires a custom target JSON and nightly `-Z build-std`**
   (review trigger in ADR-0003).

## Decision

### 1. x86-64 4-level canonical virtual address space layout

All kernel virtual addresses reside in the upper canonical half (PML4 entries `256..=511`).
The entire lower canonical half (PML4 entries `0..=255`) is reserved exclusively for per-process
user `AddressSpace` objects (ADR-0004) and remains **unmapped** in M1 kernel-only tables.

| Region | Virtual Range | PML4 Range | Purpose & Attributes |
|---|---|---|---|
| **User Address Space** | `0x0000_0000_0000_0000 ..= 0x0000_7FFF_FFFF_FFFF` | `0..=255` | Per-`AddressSpace` user mappings (unmapped in M1). |
| **Non-canonical Hole** | `0x0000_8000_0000_0000 ..= 0xFFFF_7FFF_FFFF_FFFF` | — | Hardware-enforced non-canonical gap. |
| **Physical RAM Direct Map** | `0xFFFF_8000_0000_0000 .. 0xFFFF_C000_0000_0000` | `256..384` (64 TiB) | **RAM-only** (`RW-`, `NX`). Covers only positively classified WB-safe RAM per ADR-0006. |
| **Kernel Heap (`alloc`)** | `0xFFFF_C000_0000_0000 .. 0xFFFF_E000_0000_0000` | `384..448` (32 TiB) | Dynamic kernel heap (`RW-`, `NX`), bounded by unmapped guard pages. |
| **Guarded Kernel Stacks** | `0xFFFF_E000_0000_0000 .. 0xFFFF_E800_0000_0000` | `448..464` (8 TiB) | Per-CPU / boot kernel stacks (`RW-`, `NX`) with unmapped guard page(s) below and above each stack. |
| **Explicit MMIO Window** | `0xFFFF_E800_0000_0000 .. 0xFFFF_F000_0000_0000` | `464..480` (8 TiB) | Deliberate device/framebuffer MMIO mappings (`RW-`, `NX`, explicit cache attributes), disjoint from the RAM direct map. |
| **Reserved Kernel Space** | `0xFFFF_F000_0000_0000 .. 0xFFFF_FFFF_8000_0000` | `480..511` | Reserved for future per-CPU areas, recursive/metadata slots, or kernel VM expansion. |
| **Higher-Half Kernel Image** | `0xFFFF_FFFF_8000_0000 .. 0xFFFF_FFFF_FFFF_FFFF` | `511` (top 2 GiB) | Static `ET_EXEC` kernel ELF `PT_LOAD` segments mapped strictly W^X (`R-X`, `R--`, `RW-` with `NX`). |

### 2. Eager RAM-only direct map construction (ADR-0006)

M1B constructs the physical direct map **eagerly** during early page-table initialization over the
M1A canonical ownership table (`CanonicalRegion` slice), mapping **only** regions whose
`OwnershipKind` represents ordinary write-back RAM:

- **Included (WB, `RW-`, `NX`):** `Usable`, `KernelImage`, `BootInfo`, `AcpiReclaimable`,
  `AllocatorMetadata`.
- **Excluded (left unmapped):** `Reserved`, gaps/holes, `UefiRuntime`, `Framebuffer`.

Where a contiguous included RAM range is 2 MiB-aligned and >= 2 MiB, M1B may use 2 MiB huge pages
to minimize page-table frame consumption while preserving 4 KiB granularity at boundaries. Because
unmapped gaps are never mapped, `phys -> direct_virt` is a fallible lookup against the active RAM
direct-map descriptors, never an unchecked constant offset across all physical addresses.

The validated GOP framebuffer (when present) is mapped separately into the **Explicit MMIO Window**
(`0xFFFF_E800_0000_0000+`, `RW-`, `NX`, write-combining or uncacheable-safe attributes), strictly
disjoint from the RAM direct map so no physical page ever has aliased cache attributes.

### 3. Toolchain: stay on pinned stable Rust 1.97.1 (`x86_64-unknown-none`)

Empirical verification on `rustc 1.97.1` confirmed that the built-in `x86_64-unknown-none` target
natively supports `-C code-model=kernel -C relocation-model=static` and links both `core` and
`alloc` into a static `ET_EXEC` ELF at `0xFFFF_FFFF_8000_0000` without nightly Rust or a custom
target JSON. Therefore:

- **No custom target JSON or nightly compiler is introduced.**
- ADR-0003's pinned `1.97.1` stability guarantee remains intact.
- Both `tools/lib.sh` (`KERNEL_RUSTFLAGS`) and `tools/windows/malrynth_tooling/config.py`
  (`kernel_flags_list`) are updated together with `-C code-model=kernel` when the kernel linker
  script moves to `0xFFFF_FFFF_8000_0000`.

### 4. Boot handoff and page-table ownership boundary

`malboot` remains free of x86-64 page-table construction code:

1. `core/kernel/kernel.ld` links a small `.boot` physical entry stub at `KERNEL_PHYS_BASE`
   (`0x1000_0000`, `AT(0x1000_0000)`) and links the main kernel segments at virtual addresses
   starting at `KERNEL_VIRT_BASE` (`0xFFFF_FFFF_8000_0000`) with physical load addresses (`AT(...)`)
   starting immediately above the boot stub.
2. `malboot` loads `PT_LOAD` segments to their physical `p_paddr` addresses, records up to
   `MAX_KERNEL_SEGMENTS = 16` `KernelSegment` descriptors (`virt_addr`, `phys_addr`, `mem_size`,
   `flags`) in `BootInfo` (`BOOT_ABI_VERSION` bumped from `1` to `2`), and enters the physical
   `.boot` trampoline.
3. The kernel's `.boot` trampoline enables `IA32_EFER.NXE` (bit 11) and `CR0.WP` (bit 16), installs
   a minimal 4-level bootstrap page table from `.bss.boot` mapping the boot stub + `BootInfo` +
   higher-half kernel, switches `CR3`, and jumps into higher-half `kernel_main`.
4. Higher-half `kernel_main` runs M1A physical-memory ownership, then allocates fresh page-table
   frames from the M1A `BitmapAllocator`, builds the authoritative Malrynth-owned 4-level page
   tables (W^X segments, guarded kernel stack, RAM-only direct map, kernel heap, MMIO
   framebuffer), switches `CR3`, switches `RSP` onto the guarded kernel stack, and retires the
   bootstrap tables.

## Alternatives considered

- **Build initial higher-half page tables inside `malboot`.** Rejected: couples UEFI boot code to
  x86-64 paging structures and duplicates page-table logic across loader and kernel.
- **Custom target JSON + nightly `-Z build-std`.** Rejected: empirically unnecessary on Rust
  `1.97.1` and would violate ADR-0003's stability policy without cause.
- **Blanket physical direct map.** Rejected per ADR-0006.

## Consequences

- **Positive:** Kernel runs in the higher half with strict W^X, NX, stack guard pages, RAM-only
  direct map, and `alloc` support while keeping `malboot` pure UEFI/ELF and Rust `1.97.1` stable.
- **Neutral:** `BOOT_ABI_VERSION` increments to `2` (`EXPERIMENTAL` per `malrynth-abi`, allowed
  until M3).
- **Negative:** A future KASLR stage will require PIE/relocation support in `malboot` and dynamic
  kernel-base placement; that trigger is recorded above.
