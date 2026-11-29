# Malrynth Living Execution Board

**Status:** EXPERIMENTAL — active operational tracking record for the M1B/M1C integration,
host tooling, and first physical boot readiness session.

## Latest verified checkpoint

- Integration branch `feature/m1c-hardware-readiness` is the active candidate. The working
  tree contains the preserved M1C implementation plus ABI-v3 and ELF hardening changes.
- M1A, M1B, framebuffer MMIO, and M1C descriptor installation now boot under QEMU and emit
  `MALRYNTH_M1A_MEMORY_OK`, `MALRYNTH_M1B_VMEM_OK`, `MALRYNTH_M1C_EXCEPTIONS_OK`, and
  `MALRYNTH_M0_BOOT_OK` in order.
- Host evidence completed in this checkpoint includes the adoption gate, formatter, Clippy
  for normal, panic-test, and fault-test kernel builds, 6 ABI tests, 10 loader/ELF tests, 30
  kernel tests, three normal QEMU boots, and the M1C panic path. The controlled fault suite is
  green for unmapped, guard-page, read-only, executable-page, executable-alias, NX, invalid
  opcode, divide-error, general-protection, and double-fault cases.
- ABI version 3 stores wire enum codes as integers and validates the header before a full
  `BootInfo` reference is formed. The loader rejects malformed ELF headers, arithmetic
  overflow, invalid alignment, W^X violations, overlapping segments, oversized files, and
  entries outside executable file-backed bytes.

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
| **A. Integration baseline & PR #2/3 audit** | Lead Architect (Antigravity / Gemini 4 Carbon) | `phase-a-integration-baseline` | `feature/m1c-hardware-readiness` | `/media/Data/Malrynth-Integration` | `origin/main@455c7b1`, `5d8d83f` | Implemented | Pending Neon review | Adoption + secret + USB tests green | Maintainer merge approval on PR #2 | Merge M1B and fix Phase B blockers | PR #2 (`5d8d83f`), PR #3 (`f9b143d`) |
| **B. M1B memory-protection & pre-CR3 hardening** | Kernel & Hardware Engineer | `phase-b-m1b-memory-protection` | `feature/m1c-hardware-readiness` | `/media/Data/Malrynth-Integration` | Phase A, `06fb9ee` | Implemented | Pending ADR-0007 approval | 30 kernel tests + QEMU M1B markers green | ADR-0007 maintainer sign-off (marked PROPOSED) | Independent alias and hardware review | `06fb9ee` |
| **C. Stage-aware boot acceptance** | QA & Systems Verification Engineer | `phase-c-stage-acceptance` | `feature/m1c-hardware-readiness` | `/media/Data/Malrynth-Integration` | Phase B | Implemented | Pending native Windows run | POSIX regressions and Linux M1C boots green | Native Windows workstation unavailable locally | Run native Windows suite when available | — |
| **D. Framebuffer + M1B MMIO integration** | Platform & Kernel Engineer | `phase-d-framebuffer-mmio` | `feature/m1c-hardware-readiness` | `/media/Data/Malrynth-Integration` | Phase B, `7de48ef` | Implemented | Pending | QEMU framebuffer diagnostics green | None | Independent MMIO/cache-alias review | `7de48ef` |
| **E. USB Creator v2 (manifest, backend, GUI)** | Platform & Runtime Engineer | `phase-e-usb-creator` | `feature/m1c-hardware-readiness` | `/media/Data/Malrynth-Integration` | Phase A, `f9b143d` | Planned | Pending | Pending | Real physical disk writes gated off in session | Add ABI-checked manifest, bounded Linux/Win backend, Tkinter GUI | `f9b143d`, PR #3 |
| **F. Hardware Inspector v2 & Compatibility DB** | OS Services & Hardware Engineer | `phase-f-hardware-inspector` | `feature/m1c-hardware-readiness` | `/media/Data/Malrynth-Integration` | Phase E, Neon R0 synthesis | Planned | Pending | Pending | Secondary Haswell PC uninspected live | Expand PCI/USB/IOMMU/UEFI profile, sanitize laptop JSON, add compat DB | `1ec8b02` |
| **G. M1C exception handling & fault injection** | Kernel & Hardware Engineer | `phase-g-m1c-exceptions` | `feature/m1c-hardware-readiness` | `/media/Data/Malrynth-Integration` | Phases B, C, D | Implemented | Pending independent review | Host descriptor tests, M1C QEMU boot, panic path, and 10-case fault suite green | None | Review IST, recursive-fault, and privilege-transition assumptions | — |
| **H–J. Physical boot plan, driver & installer specs** | Lead Architect + Neon Research (`962fbc96`) | `phase-hij-hardware-specs` | `feature/m1c-hardware-readiness` | `/media/Data/Malrynth-Integration` | Neon R0 report (`962fbc96`), Phases E–G | In progress (research running) | Pending | Pending | Physical execution requires secondary PC | Author R0 bring-up procedure, AHCI/M4 evaluation, driver & installer specs | `1ec8b02` |
| **V. Independent review & final validation** | Independent Security & Architecture Reviewer (Claude/Codex read-only review) | `phase-v-independent-review` | `feature/m1c-hardware-readiness` | `/media/Data/Malrynth-Integration` | Phases A–J | In progress | Pending | `./tools/test` passed through reproducibility; Windows and multi-CPU matrix pending | Native Windows boot requires Windows host | Record fault suite, review PR, then push checkpoint | — |
