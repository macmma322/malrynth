# Malrynth Living Execution Board

**Status:** EXPERIMENTAL — active operational tracking record for the M1B/M1C integration,
M1D-local and M1E continuation, host tooling, and first physical boot readiness session.

## Latest verified checkpoint

- Native Windows continuation evidence was collected on 2026-11-30 in `D:\Malrynth-M1D`.
  The doctor passed with Windows 11 Pro 26H2, QEMU 11.1.0, compatible OVMF, Rust 1.97.1,
  both required targets, and 24 logical CPUs. The native tooling suite ran 80 tests, the
  full `python tools/windows/malrynth.py test --boots 3` gate passed, and the new
  `m1d-check` matrix passed qemu64 and Haswell invariant checks. On this QEMU/OVMF build,
  `qemu64,-apic` stopped before guest serial initialization, so the Windows result does not
  claim a kernel-level `CpuLacksLocalApic` diagnostic.
- A stable M1C physical-boot package was generated outside the repository at
  `D:\Malrynth-physical-boot-2026-11-30` from `feature/m1c-hardware-readiness@562467a`.
  Its GPT/FAT32 image passed standalone verification and booted from the generated image
  under Windows QEMU. Physical hardware compatibility remains unverified.

- CI repair commit `2468c53` corrected `tools/check-fault-path` from index mode `100644` to
  `100755` and added a bounded committed-entrypoint mode regression. Both GitHub Actions workflows
  passed for that push (`46380578582`, `46380578673`).
- Recovered M1D checkpoint `861618b` preserves the interrupted APIC, timer, exception-entry, and
  ACPI parser work as an explicitly unfinished local commit on `/media/Data/Malrynth-M1D`.
- M1D-local and live M1E evidence is verified on QEMU. The full `./tools/test --boots 3` gate
  passed with 0 failures, including 40 kernel tests, three smoke boots, panic path, all ten M1C
  fault cases, qemu64 and Haswell timer checks, unsupported-APIC refusal, and reproducibility.
  Live MADT output reports one usable Local APIC, one I/O APIC, five source overrides, and one
  Local APIC NMI. `MALRYNTH_M1_BOOT_OK` remains deferred to M1F.
- Recovered host-tooling checkpoint `562467a` adds the ABI-aware manifest, matching artifact
  verification, GPT/FAT32 image creation and validation, sanitized hardware profile, GUI self-test,
  and the isolated stable-Rust ELF harness. Python tooling tests, GUI self-test, bootable-image
  verification, QEMU boot from generated media, and the 2,000,000-input campaign passed with zero
  crashes. The commit is pushed to PR #4 and its replacement CI runs are pending.

- Integration branch `feature/m1c-hardware-readiness` (PR [#4](https://github.com/macmma322/malrynth/pull/4)) completed Phase A review fixes and Phase B independent architecture/security consolidation (owner `carbon-lead-20261130`).
- **PR #4 review fixes verified:**
  - `tools/run-qemu` constructs `QEMU_ARGS` directly without fragile positional mutation (`QEMU_ARGS[11]` removed), selects `-display default` in graphical `--interactive` sessions (`-display none` headless), supports `--display` and `--print-args`, and passed both automated PTY interactive boot (`Ctrl-A x`) and live 1280x800 graphical GOP screendump verification.
  - `README.md`, `SYSTEM-OVERVIEW.md`, `MASTER-ROADMAP.md`, `THREAT-MODEL.md`, `TRUST-BOUNDARIES.md`, `MEMORY-MODEL.md`, and `UNSAFE-RUST-POLICY.md` reconcile `main` (M0+M1A) vs branch (M1B+M1C QEMU-verified), Windows GitHub CI vs local workstation status, and pending physical bare-metal validation.
  - `ADR-0007` updated to `BOOT_ABI_VERSION = 3` and `64 KiB` `.bss.boot` stack while preserving `PROPOSED` status pending maintainer sign-off.
- **Independent review (`eeefa968-536f-4194-95a9-f674712367f9`, read-only subagent on Gemini 4 Carbon High) + Carbon lead audit — all 3 HIGH, 4 MEDIUM, and 4 LOW findings resolved:**
  - `malboot` allocates kernel pages as `LOADER_CODE` and `normalise_memory_regions` splits coalesced descriptors around `[kernel_start, kernel_end)` so adjacent `BootInfo` pages cannot be swallowed into `KernelImage`.
  - Unified `MAX_FIRMWARE_MEMORY_REGIONS = 512` across `malrynth-abi`, `malboot`, `physical.rs` (`MAX_RAW_REGIONS = 520`), and `memory_boot.rs`, plus explicit `info.regions_phys` ownership reservation.
  - `_start` clears `CR4.PGE` before loading bootstrap `CR3` to flush inherited UEFI global (`G=1`) TLB entries; `-sse` soft-float invariant enforced at compile time; segment validation rejects zero-sized `PT_LOAD`s, non-identity `< KERNEL_VIRT_BASE` segments, and nonlinear higher-half bootstrap deltas.
  - `TSS` wrapped in 128-byte-aligned `AlignedTss` (Intel SDM Vol. 3A §8.2.1 page-boundary + 16-byte alignment); `COM1` eliminates `static mut` `&mut` aliasing and verifies 16550A presence via `LCR` + `REG_SCRATCH` (`0x5A`/`0xA5`) so unpopulated/disabled bare-metal UART ports never hang before GOP output; `panic()` emits headline before stack-bounded `debug::capture()`.
  - `tools/check-fault-path` now asserts explicit fault-case entry, non-nested single fault count, exact `#PF` cause/access/mode + `CR2`, and `IST1` `handler_rsp` on `#DF`, and is wired directly into `./tools/test` alongside the 77-test Python tooling suite.
- **Evidence completed at this checkpoint:** `./tools/test --boots 3`, `./tools/check-m1d-timer`, the
  direct double-fault reproduction, `python3 -m unittest discover -s tests/windows-tooling`,
  `cargo test --offline --manifest-path tools/elf-fuzz/Cargo.toml`, `./tools/fuzz-elf --iterations
  2000000 --json`, GUI self-test, GPT/FAT32 image verification, generated-media QEMU boot,
  `scan-secrets --worktree`, and replacement GitHub CI runs for `2468c53` — all completed checks
  passed. Replacement CI runs for `562467a` also passed (`46407840883`, `46407840937`).
- **Active task claims:** existing `phase-cfg-host-tooling` and `phase-de-m1d-apic-time-acpi` claims
  remain recorded with their original owners because no active process was found to justify recovery.
- **Next exact action:** wait for the `562467a` CI runs, then keep M1D I/O APIC routing blocked behind
  maintainer review of the live topology and continue physical boot packaging without experimental
  M1D/M1E dependencies.

## Preserved repository baseline (verified 2026-11-29)

- `origin/main`: `455c7b1` (`docs: explain final loader integration growth`) — untouched.
- `feature/engineering-framework-adoption` (`/media/Data/Malrynth`): `5d8d83f` — PR [#2](https://github.com/macmma322/malrynth/pull/2) open, `MERGEABLE`, `CLEAN`, 0 behind `main`, 21/21 review threads resolved, CI green (`fmt, lint, test, boot`, `Windows native M0`, `Sourcery review`). Pending maintainer merge authorization.
- `feature/usb-creator-inspector` (`/media/Data/Malrynth-USB-Creator`): `f9b143d` — PR [#3](https://github.com/macmma322/malrynth/pull/3) open; branched from `5aec366` prior to `a82f5f6`/`5d8d83f`, now reconciled onto `5d8d83f` in the integration candidate.
- `feature/early-framebuffer-console` (`/media/Data/Malrynth-Framebuffer`): `7de48ef` — preserved; integrated onto M1B MMIO window in Phase D.
- `feature/m1b-virtual-memory` (`/media/Data/Malrynth-M1B`): `06fb9ee` — preserved; physical W^X alias and pre-CR3 hardening applied in Phase B.
- `research/reference-hardware-r0` (`/media/Data/Malrynth-Codex-R0`): `1ec8b02` — preserved as `research/*` per ADR-0002 (not merged raw; promoted findings recorded as `feature/*` specs).
- Combined integration candidate (`/media/Data/Malrynth-Integration`): `feature/m1c-hardware-readiness`.

## Workstream matrix

| Workstream | Functional Role / Agent | Task Claim | Branch | Worktree | Dependencies | Impl Status | Review Status | Test Status | Blockers | Next Action | Commit / PR Refs |
|---|---|---|---|---|---|---|---|---|---|---|---|
| **A. Integration baseline & PR #2/#3/#4 audit** | Lead Architect (Antigravity / Gemini 4 Carbon High) | `phase-ab-m1c-consolidation` | `feature/m1c-hardware-readiness` | `/media/Data/Malrynth-Integration` | `origin/main@455c7b1`, `5d8d83f`, `f9b143d` | Verified | Independent subagent + Carbon review complete | Adoption + secret + USB + interactive QEMU green | Maintainer merge approval on PR #4 | Ready for maintainer review on PR #4 | PR #2, PR #3, PR #4 |
| **B. M1B memory-protection & pre-CR3 hardening** | Kernel & Hardware Engineer (Carbon High) | `phase-ab-m1c-consolidation` | `feature/m1c-hardware-readiness` | `/media/Data/Malrynth-Integration` | Phase A, `06fb9ee` | Verified | Independent review passed (all HIGH/MED fixed) | Kernel tests + `qemu64`/`Haswell` 4 GiB QEMU green | ADR-0007 maintainer sign-off (marked PROPOSED) | Maintain frozen M1C baseline | `06fb9ee`, PR #4 |
| **C. Stage-aware boot & fault acceptance** | QA & Systems Verification Engineer | `phase-ab-m1c-consolidation` | `feature/m1c-hardware-readiness` | `/media/Data/Malrynth-Integration` | Phase B | Verified | Independent review passed | POSIX + 77 Python tests + 10-case fault CI gate green | Local physical Windows workstation unavailable | Verify GitHub Windows CI run on push | PR #4 |
| **D. Framebuffer + M1B MMIO integration** | Platform & Kernel Engineer | `phase-ab-m1c-consolidation` | `feature/m1c-hardware-readiness` | `/media/Data/Malrynth-Integration` | Phase B, `7de48ef` | Verified | Independent MMIO/cache-alias review passed | Live graphical 1280x800 screendump + PTY green | None | Preserve in M1D | `7de48ef`, PR #4 |
| **E. Host ELF64 parser fuzzing** | QA & Security Verification Engineer | `phase-c-elf-fuzzing` | `feature/m1c-hardware-readiness` | `/media/Data/Malrynth-Integration` | Phase B | Verified | Pending review | 4 harness tests + 2,000,000 deterministic inputs, 0 crashes | `cargo-fuzz`/`clang` not installed (no unauthorized installs) | Maintainer review of evidence; admit coverage-guided tooling only through capability policy | `562467a`, PR #4 |
| **F. USB Creator v2 (manifest, backend, GUI)** | Platform & Runtime Engineer | `phase-f-usb-creator` | `feature/m1c-hardware-readiness` | `/media/Data/Malrynth-Integration` | Phase A, `f9b143d` | Implemented | Pending review | GPT/FAT32 create+verify, ABI manifest, GUI self-test, generated-media QEMU boot | Physical disk writes unauthorized | Maintainer review; no physical formatting | `562467a`, PR #4 |
| **G. Hardware Inspector v2 & Compatibility DB** | OS Services & Hardware Engineer | `phase-g-hardware-inspector` | `feature/m1c-hardware-readiness` | `/media/Data/Malrynth-Integration` | Phase F | Implemented | Pending review | Sanitized profile and compatibility schema tests green | Secondary Haswell PC offline | Extend only with read-only evidence when hardware is available | `562467a`, PR #4 |
| **H. M1C exception handling & fault injection** | Kernel & Hardware Engineer | `phase-ab-m1c-consolidation` | `feature/m1c-hardware-readiness` | `/media/Data/Malrynth-Integration` | Phases B, C, D | Verified | Independent review (`eeefa968`) passed after fixes | 10-case live fault suite (`#PF`/`CR2`/`IST1`) in `./tools/test` green | None | Branch `feature/m1d-local-apic-time` from verified checkpoint | PR #4 |
| **I. M1D local APIC + monotonic timer & M1E prep** | Kernel & Hardware Engineer (Carbon High) | `phase-de-m1d-apic-time-acpi` | `feature/m1d-local-apic-time` | `/media/Data/Malrynth-M1D` | Verified M1C checkpoint | Verified local slice; M1E parser/live discovery implemented | Pending review | 40 kernel tests, 3x boots, 10-case fault suite, qemu64/Haswell timer matrix, unsupported-APIC negative, live MADT marker, reproducible build | M1D I/O APIC routing remains blocked on topology review; physical hardware pending | Review live topology contract, then implement bounded I/O APIC routing tests | `861618b` + local continuation |
| **J. Physical boot package (i7-4790K / H81M / 1080 Ti)** | Lead Architect (Carbon High) | `phase-h-physical-boot` | `feature/m1c-hardware-readiness` | `/media/Data/Malrynth-Integration` | Phases F, G, H | Planned | Pending | Pending | Physical execution pending maintainer run on secondary PC | Generate reproducible boot image + manifest + hashes + bring-up/recovery runbook | — |
