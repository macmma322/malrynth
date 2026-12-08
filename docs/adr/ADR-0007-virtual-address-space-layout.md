# ADR-0007 — Kernel Virtual Address Space Layout and M1B Transition

- **Status:** PROPOSED (not yet accepted by maintainer; implemented as `EXPERIMENTAL` in M1B/M1C integration branch).
- **Deciders:** Nikolay Nikolov Georgiev (founder — explicit maintainer sign-off required before transitioning to `ACCEPTED` or `LOCKED`)
- **Depends on:** [ADR-0003](ADR-0003-toolchain-and-targets.md), [ADR-0004](ADR-0004-kernel-object-model.md), [ADR-0006](ADR-0006-physical-direct-map-scope.md), [M1](../roadmap/M1.md)
- **Review trigger:** Maintainer architectural approval of M1B/M1C; later 5-level paging (LA57) adoption, KASLR relocation, or M3 `AddressSpace` capability integration.

## Decisions requiring explicit maintainer approval

Per `docs/operations/ENGINEERING-POLICY.md` and Constitution §22, an engineering agent cannot grant `ACCEPTED` status to an ADR. The following choices in this proposal require founder sign-off:

1. **Exact PML4 partition boundaries** (`256..384` direct map, `384..448` heap, `448..464` stacks, `464..480` explicit MMIO, `511` higher-half kernel image).
2. **`BOOT_ABI_VERSION = 3` expansion** (`kernel_virt_base`, `KernelSegment` array, `BOOTSTRAP_IDENTITY_LIMIT = 4 GiB`, `KERNEL_BOOTSTRAP_MAX_SPAN = 2 MiB`, and explicit `u32` integer wire codes for `MemoryKind` and `PixelFormat` so malformed handoff bytes cannot construct invalid Rust enum discriminants prior to validation) — allowed as `EXPERIMENTAL` pre-M3, subject to maintainer confirmation.
3. **Direct-map exclusion of `KernelImage` and dead UEFI loader allocations**, keeping only `Usable` + `AllocatorMetadata` (`RW-`) and `AcpiReclaimable` + exact `BootInfo` pages (`R--`) in the direct map so physical-frame W^X holds globally without writable aliases.
4. **4-level paging (`CR4.LA57 == 0`) requirement in M1**, explicitly refusing 5-level-paged firmware handoffs until an LA57 transition ADR is scheduled.

## Context

M1A established physical-memory ownership and a deterministic bitmap allocator while running
identity-mapped at `KERNEL_PHYS_BASE = 0x1000_0000` under page tables left by UEFI. M1B must
replace those inherited tables with Malrynth-owned 4-level x86-64 page tables, move the kernel to
the higher half (`0xFFFF_FFFF_8000_0000`), enforce strict **physical-page** W^X permissions across
all virtual aliases, guard kernel stacks, establish a RAM-only physical direct map per ADR-0006,
and bootstrap the M1 kernel heap (`alloc`).

## Proposed Decision

### 1. x86-64 4-level canonical virtual address space layout

All kernel virtual addresses reside in the upper canonical half (PML4 entries `256..=511`).
The entire lower canonical half (PML4 entries `0..=255`) is reserved exclusively for per-process
user `AddressSpace` objects (ADR-0004) and remains **unmapped** in M1 kernel-only tables.

| Region | Virtual Range | PML4 Range | Purpose & Attributes |
|---|---|---|---|
| **User Address Space** | `0x0000_0000_0000_0000 ..= 0x0000_7FFF_FFFF_FFFF` | `0..=255` | Per-`AddressSpace` user mappings (unmapped in M1). |
| **Non-canonical Hole** | `0x0000_8000_0000_0000 ..= 0xFFFF_7FFF_FFFF_FFFF` | — | Hardware-enforced non-canonical gap. |
| **Physical RAM Direct Map** | `0xFFFF_8000_0000_0000 .. 0xFFFF_C000_0000_0000` | `256..384` (64 TiB) | **RAM-only** (`NX`, WB). `Usable`/`AllocatorMetadata` mapped `RW-`; `AcpiReclaimable` + exact `BootInfo` pages mapped `R--`; `KernelImage` excluded. |
| **Kernel Heap (`alloc`)** | `0xFFFF_C000_0000_0000 .. 0xFFFF_E000_0000_0000` | `384..448` (32 TiB) | Dynamic kernel heap (`RW-`, `NX`), bounded by unmapped guard pages. |
| **Guarded Kernel Stacks** | `0xFFFF_E000_0000_0000 .. 0xFFFF_E800_0000_0000` | `448..464` (8 TiB) | Per-CPU / boot / IST exception stacks (`RW-`, `NX`) with unmapped guard pages below and above each stack. |
| **Explicit MMIO Window** | `0xFFFF_E800_0000_0000 .. 0xFFFF_F000_0000_0000` | `464..480` (8 TiB) | Deliberate device/framebuffer MMIO mappings (`RW-`, `NX`, explicit cache attributes), disjoint from the RAM direct map. |
| **Reserved Kernel Space** | `0xFFFF_F000_0000_0000 .. 0xFFFF_FFFF_8000_0000` | `480..511` | Reserved for future per-CPU areas or kernel VM expansion. |
| **Higher-Half Kernel Image** | `0xFFFF_FFFF_8000_0000 .. 0xFFFF_FFFF_FFFF_FFFF` | `511` (top 2 GiB) | Static `ET_EXEC` kernel ELF `PT_LOAD` segments mapped strictly W^X (`R-X`, `R--`, `RW-` with `NX`). |

### 2. Strict physical-page W^X and RAM-only direct map construction (ADR-0006)

Checking individual PTE `W` and `NX` bits is insufficient if an executable `.text` or read-only
`.rodata` physical frame also appears as `RW-` in the direct map. Therefore:

- **Included as `ReadWrite` (`RW-`, `NX`, WB):** `Usable`, `AllocatorMetadata`.
- **Included as `ReadOnly` (`R--`, `NX`, WB):** `AcpiReclaimable`, plus the explicitly validated
  `BootInfo` handoff struct page(s).
- **Excluded (left unmapped in direct map):** `KernelImage` (mapped solely in `KERNEL_IMAGE_BASE`,
  with temporary `.boot`/`.boot.bss` unmapped completely after `CR3` switches), dead UEFI loader
  `BootInfo` allocations, `Reserved`, gaps/holes, `UefiRuntime`, and `Framebuffer`.

Adjacent direct-map regions coalesce **only when their `MappingPermissions` match identically**,
preventing 2 MiB huge pages from crossing `ReadOnly` / `ReadWrite` boundaries. Before activating
`CR3`, `AddressSpace::audit_invariants_with_scratch` walks the full 4-level hierarchy to enforce
`MAXPHYADDR` bounds, hierarchical effective permissions, and pairwise cross-alias consistency across
every mapped physical frame.

### 3. Toolchain: stay on pinned stable Rust 1.97.1 (`x86_64-unknown-none`)

Empirical verification on `rustc 1.97.1` confirmed that `x86_64-unknown-none` natively supports
`-C code-model=kernel -C relocation-model=static` and links both `core` and `alloc` into a static
`ET_EXEC` ELF at `0xFFFF_FFFF_8000_0000` without nightly Rust or a custom target JSON. Both
`tools/lib.sh` and `tools/windows/malrynth_tooling/config.py` mirror `-C code-model=kernel`.

### 4. Explicit pre-`CR3` firmware and trampoline contract

1. Before `ExitBootServices`, `malboot` verifies `CR4.LA57 == 0` (4-level paging), `CPUID` `NX`
   support, kernel physical extent `< BOOTSTRAP_IDENTITY_LIMIT` (`4 GiB`), higher-half segment span
   `<= 2 MiB`, segment page-offset congruence, and `< 4 GiB` placement of `BootInfo` and
   `MemoryRegion[]`.
2. `.text.boot` re-verifies `CR4.LA57 == 0` and `CPUID` `NX`, installs minimal 4-level bootstrap
   page tables (`0..4 GiB` identity + `KERNEL_VIRT_BASE..+2 MiB`), enables `IA32_EFER.NXE` and
   `CR0.WP`, loads `CR3`, and **immediately switches `RSP` onto a Malrynth-owned 64 KiB `.bss.boot`
   bootstrap stack below 4 GiB**, avoiding dependence on the outgoing firmware stack after
   the identity-map transition.
3. `memory_boot::initialize` constrains `AllocatorMetadata` (`select_metadata_range_below`) and all
   pre-`CR3` page-table/stack/heap frame allocations (`allocate_below`) strictly below `4 GiB`
   while `IdentityTableMemory` is active, queries `MAXPHYADDR` via `CPUID.80000008H`, audits cross-
   alias permissions, clears `CR4.PGE` to flush stale global TLBs, switches `CR3` and `RSP` to the
   guarded higher-half stack, and retires `.boot`/`.boot.bss` completely.

## Consequences

- **Positive:** The page-table audit enforces physical-frame W^X and read-only permissions across
  aliases and checks the CPU-reported physical address width.
- **Qualification boundary:** The fixed 256 MiB physical load address requires an available
  contiguous firmware allocation; bootstrap paging and allocator metadata also require suitable
  space below 4 GiB. Installed RAM size alone does not establish either. Existing QEMU evidence,
  including an emulated Haswell profile, does not establish real firmware compatibility. Accept any
  eventual approval as bounded to M1, not as a permanent ABI or a hardware support claim.
- **Neutral:** `BOOT_ABI_VERSION = 3` (`EXPERIMENTAL` pre-M3).
- **Negative:** Requires future ADR work for 5-level paging (`LA57`) and PIE/KASLR relocation.
