# ELF64 Loader Parser Fuzzing Evidence (`malboot::elf`)

**Status:** EXPERIMENTAL — Host-side execution evidence for Threat Model **T2** (`docs/security/THREAT-MODEL.md`).
**Date:** 2026-11-30
**Target under test:** `core/boot/uefi/src/elf.rs` (`ElfImage::parse`, `ElfImage::load_segments`, `ElfImage::segment_bytes`, `image_phys_extent`, `entry_phys_address`) and `core/boot/uefi/src/lib.rs` (`normalise_memory_regions`).

---

## 1. Threat Scope

Per `docs/security/THREAT-MODEL.md` (**T2 — Malicious file**), `malboot`'s ELF64 `ET_EXEC` loader parser is currently the sole binary format parser inside Malrynth's early boot path. Before `ExitBootServices`, `malboot` reads `/malrynth/kernel.elf` from an unauthenticated FAT32 EFI System Partition (signing keys do not exist prior to M5 per **T12**). Any integer wrap, slice out-of-bounds read, W^X bypass, segment overlap, intra-page congruence mismatch, or `.bss` entry-point miscalculation in `malboot::elf` could corrupt firmware memory or construct an invalid `BootInfo` handoff.

---

## 2. Fuzzing Toolchain Evaluation & Governance Constraints

Mature Rust fuzzing frameworks were evaluated against this workstation (`./tools/doctor`) and `docs/operations/ENGINEERING-POLICY.md`:

| Framework | Mechanism | Workstation Availability (`./tools/doctor`) | Governance Verdict |
|---|---|---|---|
| `cargo-fuzz` + `libfuzzer-sys` | LLVM `SanitizerCoverage` + in-process `libFuzzer` | **Absent**: `cargo-fuzz` absent, `clang` absent, nightly `rustc` absent (only pinned `1.97.1-x86_64-unknown-linux-gnu` installed) | Cannot execute `libFuzzer` today without installing unapproved toolchains (`nightly`, `clang`) and external crates (`libfuzzer-sys`), which is forbidden without capability admission (`manifests/capabilities.toml`). |
| `afl.rs` (`cargo-afl`) | Compiler instrumentation + `afl-fuzz` forkserver | **Absent**: `afl-fuzz` absent, external `afl` crate not admitted | Blocked by offline/zero-unapproved-dependency policy. |
| `honggfuzz-rs` | Hardware/software feedback + `honggfuzz` driver + `honggfuzz` crate | **Absent**: `honggfuzz` binary and `clang` absent, external crate not admitted | Blocked by offline/zero-unapproved-dependency policy. |
| Isolated deterministic + structure-aware Rust harness (`tools/elf-fuzz/`) | Pinned `rustc 1.97.1` stdlib, `#![forbid(unsafe_code)]`, `overflow-checks = true`, hybrid havoc + ELF64 grammar mutator + `libFuzzer`-ready `fuzz_target_one_input(&[u8])` | **Available offline now** | **Selected & Executed.** Zero external crates added; root `Cargo.toml` and `Cargo.lock` untouched. |

### `libFuzzer` Forward Compatibility

`tools/elf-fuzz/src/lib.rs` exports the exact `libFuzzer` target signature:

```rust
pub fn fuzz_target_one_input(data: &[u8])
```

Whenever a maintainer admits `nightly` + `clang` + `cargo-fuzz` in `manifests/capabilities.toml`, a three-line `fuzz_target!(|data: &[u8]| malrynth_elf_fuzz::fuzz_target_one_input(data));` wrapper plugs directly into `malrynth-elf-fuzz` with zero changes to the oracle or postcondition checks.

Honesty note (Constitution §22): deterministic PRNG + structure-aware mutation exercises all 17 parser/loader outcome classes at >2.3M executions/second with `overflow-checks = true`, but it is **not** LLVM `SanitizerCoverage` edge-guided fuzzing. That distinction is stated explicitly so coverage-guided fuzzing is not implied where `clang` is absent.

---

## 3. Isolated Harness Architecture (`tools/elf-fuzz/`)

1. **Workspace Isolation:** `tools/elf-fuzz/Cargo.toml` declares its own `[workspace]` table (`edition = "2024"`, `rust-version = "1.97.1"`, `overflow-checks = true` in both `dev` and `release`) and builds into `CARGO_TARGET_DIR="$HOME/.cache/malrynth-target-fuzz"`, leaving the freestanding root workspace completely untouched.
2. **Host Memory Safety (`#![forbid(unsafe_code)]`):** Fuzz-supplied `p_paddr` and `p_vaddr` fields are **never** cast to or dereferenced as host pointers. Accepted segment payloads are copied via `ElfImage::segment_bytes` into a bounded `64 KiB` (`MOCK_RAM_BYTES`) host `Vec<u8>` buffer (full-span zero-fill + copy verification when `high_phys - low_phys <= 64 KiB`, bounded window copy otherwise), and `malboot::normalise_memory_regions` is exercised on every accepted `[low_phys, high_phys)` span.
3. **Structured Corpus Without Tracked Binary Blobs:** Per `docs/operations/ENGINEERING-POLICY.md` (never commit generated binary artifacts), 20 compact (`< 512` bytes) seed cases are constructed deterministically in Rust (`build_seed_corpus()`) and materialized on demand into ignored `build/elf-fuzz-corpus/` via `tools/fuzz-elf` or `--dump-corpus`.
4. **Postconditions Verified on Every `AcceptedLoadPlan`:**
   - `64 <= data.len() <= MAX_KERNEL_FILE_SIZE` (`16 MiB`) and `\x7fELF` magic present.
   - `1 <= segment_count <= MAX_KERNEL_SEGMENTS` (`16`).
   - Only `PF_R | PF_W | PF_X` flag bits present (`(flags & !0b111) == 0`).
   - Strict W^X on every segment (`!((flags & PF_W != 0) && (flags & PF_X != 0))`).
   - `mem_size > 0` and `file_size <= mem_size`.
   - Checked 64-bit non-overflowing `vaddr + mem_size`, `paddr + mem_size`, and `file_offset + file_size <= data.len()`.
   - 4 KiB intra-page congruence `(vaddr & 0xFFF) == (paddr & 0xFFF)`.
   - `segment_bytes(seg)` succeeds and has exact length `seg.file_size`.
   - Zero pairwise byte overlap in either physical `[paddr, paddr + mem_size)` or virtual `[vaddr, vaddr + mem_size)` space.
   - Zero pairwise 4 KiB page permission conflicts in either physical or virtual page frames.
   - `image_phys_extent` yields `low_phys < high_phys` bounding all segments.
   - `entry_phys_address` resolves inside the **file-backed** (`[vaddr, vaddr + file_size)`) portion of a `PF_X` segment (never inside `.bss` zero-fill).

---

## 4. Measured Execution Evidence

### 4.1 Unit & Determinism Gate

Command:
```bash
CARGO_TARGET_DIR="$HOME/.cache/malrynth-target-fuzz" cargo test --offline --manifest-path tools/elf-fuzz/Cargo.toml
```
Result: **4 passed, 0 failed** (`structured_seeds_are_compact_and_hit_expected_outcomes`, `enforces_max_kernel_segments_cap_boundary`, `oversized_kernel_slice_is_rejected_cleanly`, `campaign_is_deterministic_and_covers_every_outcome`).

### 4.2 Baseline `500,000`-Iteration Campaign & Extended `2,000,000`-Iteration Campaign

Commands executed on `Linux 7.0.0-43-generic x86_64` (`rustc 1.97.1 (8bab26f4f 2026-07-14)`):
```bash
CARGO_TARGET_DIR="$HOME/.cache/malrynth-target-fuzz" cargo run --offline --manifest-path tools/elf-fuzz/Cargo.toml --release -- --iterations 500000
./tools/fuzz-elf --iterations 2000000
```

| Metric | Baseline Campaign (`500,000`) | Extended Campaign (`2,000,000`) |
|---|---:|---:|
| Deterministic PRNG seed | `0x4d414c52594e5448` | `0x4d414c52594e5448` |
| Initial structured seed corpus | `20` seeds (`< 512` B each) | `20` seeds (`build/elf-fuzz-corpus`) |
| Total inputs evaluated | `500,000` | `2,000,000` |
| Wall-clock runtime | `0.2124 s` | `0.7904 s` |
| Throughput | `2,353,923 exec/s` | `2,530,424 exec/s` |
| Panics / crashes / invariant failures | **`0`** | **`0`** |
| Max accepted `PT_LOAD` segments | `16` (`MAX_KERNEL_SEGMENTS`) | `16` (`MAX_KERNEL_SEGMENTS`) |
| Oversized (`16 MiB + 1`) probes | `5` | `20` |
| Full-span `64 KiB` mock RAM loads | `37,264` | `149,657` |
| Windowed mock RAM loads | `2,941` | `11,750` |

### 4.3 Exact Outcome Histogram

| Outcome (`FuzzOutcome`) | `500,000` Run | `2,000,000` Run |
|---|---:|---:|
| `BadMagic` | `30,863` | `123,399` |
| `NotElf64Le` | `23,323` | `93,735` |
| `NotExecutable` | `17,691` | `70,590` |
| `WrongArchitecture` | `9,770` | `39,563` |
| `InvalidHeader` | `68,993` | `275,513` |
| `InvalidProgramHeaderSize` | `12,617` | `49,958` |
| `Truncated` | `88,536` | `353,117` |
| `InvalidFlags` | `25,655` | `102,729` |
| `WritableExecutableSegment` | `16,962` | `68,017` |
| `MisalignedSegmentOffset` | `34,780` | `139,280` |
| `InvalidAlignment` | `19,561` | `78,141` |
| `BadSegmentSize` | `37,670` | `150,562` |
| `OverlappingSegments` | `5,597` | `22,193` |
| `ConflictingSegmentPage` | `3,838` | `15,260` |
| `NoLoadableSegments` | `47,613` | `190,577` |
| `EntryNotMapped` | `16,326` | `65,959` |
| `AcceptedLoadPlan` | `40,205` | `161,407` |
| **Total** | **`500,000`** | **`2,000,000`** |

---

## 5. Findings & Security Conclusions

1. **Zero defects observed in `core/boot/uefi/src/elf.rs`:** Across `2,500,000` combined deterministic executions (`40,205` + `161,407` accepted load plans up to the full `16`-segment `MAX_KERNEL_SEGMENTS` boundary, plus `2,298,388` rejected malformed inputs across all 16 `ElfError` variants), zero panics, arithmetic overflows (`overflow-checks = true`), out-of-bounds slice accesses, W^X violations, or page-congruence violations occurred.
2. **Boundary checks verified under adversarial values:** `phnum = 0xFFFF`, `p_offset = u64::MAX`, `p_vaddr = u64::MAX`, `p_paddr = u64::MAX`, `p_filesz > p_memsz`, `p_memsz = 0`, `17..18` `PT_LOAD` segments, non-power-of-two `p_align`, `.bss` entry points, shared 4 KiB pages with mismatched permissions, and `16 MiB + 1` oversized images all rejected cleanly without panicking.
