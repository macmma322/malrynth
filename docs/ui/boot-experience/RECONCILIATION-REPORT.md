# Malrynth Boot & Recovery Experience — Repository & Worktree Reconciliation Report

**Status:** ACTIVE (R0)  
**Owner:** Argon (`argon-boot-ux-20261202`)  
**Task Claim:** `boot-experience-r0` (registered via `tools/claim-task` in shared repository `.git/malrynth-task-claims/boot-experience-r0`)  
**Worktree:** `D:/Malrynth-Boot-UX`  
**Branch:** `feature/boot-experience-r0`  
**Base Commit:** `e2c6fe5` (`origin/feature/windows-native-m1d-gate`, PR #5)  
**Date:** 2026-12-02  

---

## 1. Repository Reference & Branch Topology Audit

All remote refs were fetched (`git fetch --all --prune`) prior to creating an isolated worktree.

| Ref / Worktree | Commit | Role / Observed State | Relevance to Argon |
|---|---|---|---|
| `main` (`D:/Malrynth`) | `455c7b1` | Integrated M0 + M1A physical memory (2026-08-27). Local untracked `.omc/` and `docs/operations/M1A-CONSOLIDATION-2026-08-27.md` left untouched. | Canonical integration branch; does not yet include M1B–M1D or engineering framework adoption. |
| `origin/feature/engineering-framework-adoption` (`D:/Malrynth-adoption-verify`, PR #2) | `5d8d83f` | Engineering policy, `tools/claim-task`, `AGENTS.md`, `EXECUTION-BOARD.md`. | Framework contract honored; already merged into `e2c6fe5`. |
| `origin/feature/early-framebuffer-console` | `7de48ef` | Early GOP MMIO console (`core/kernel/src/framebuffer.rs`). | Already integrated into `e2c6fe5`. |
| `origin/feature/m1c-hardware-readiness` (`D:/Malrynth-M1C`, PR #4) | `562467a` | M1B VMEM, M1C exceptions, ELF fuzzing, USB Creator v2, Hardware Inspector v2. | Already integrated into `e2c6fe5`. |
| `origin/feature/windows-native-m1d-gate` (`D:/Malrynth-M1D`, PR #5) | `e2c6fe5` | **Selected base commit.** Latest unified state containing M0–M1D-local, M1D I/O APIC routing (`d03ea64`), live M1E MADT discovery, early GOP MMIO framebuffer console, `BOOT_ABI_VERSION = 3`, `ADR-0006`, `ADR-0007`, and `tools/claim-task`. | Exact base for `feature/boot-experience-r0`, matching Codex's branch base. |
| `feature/m1d-ioapic-routing` (`D:/Malrynth-M1D-routing`) | `ee312f0` | Carbon's I/O APIC routing lane (cherry-picked/integrated into `e2c6fe5`). | Read-only reference for boot markers. Untouched. |
| `feature/usb-creator-visual-r0` (`D:/Malrynth-USB-UX`) | `b92d60b` | **Codex's** USB Creator visual redesign, branched from `e2c6fe5`. Introduces dark/light graphite-titanium theme tokens (`#171A1F`, `#22262C`, `#2B3037`, `#3D444D`, `#E6E9ED`, `#A0A9B2`, `#8299AD`, `#D0B181`, `#8DB29B`, `#C97878`). | Visual token alignment reference. Worktree untouched. |

---

## 2. Verified Current Kernel & Boot Capability Boundary (`e2c6fe5`)

Inspected directly in `core/abi/src/lib.rs`, `core/boot/uefi/src/main.rs`, `core/kernel/src/main.rs`, `core/kernel/src/framebuffer.rs`, `core/kernel/src/exceptions.rs`, `docs/adr/ADR-0006-physical-direct-map-scope.md`, `docs/adr/ADR-0007-virtual-address-space-layout.md`, and `tests/test-boot-acceptance.sh`.

### Verified Implemented (QEMU-verified on `e2c6fe5`; `main` has M0 + M1A only)

| Capability | Verified Source Evidence | Boot Marker / Contract |
|---|---|---|
| UEFI boot & ELF64 W^X loader (`malboot`) | `core/boot/uefi/src/main.rs`, `core/abi/src/lib.rs` | `BOOT_MAGIC = 0x4D414C52594E5448`, `BOOT_ABI_VERSION = 3` (`EXPERIMENTAL` pre-M3) |
| Physical memory management (M1A) | `core/kernel/src/memory/physical.rs`, `core/kernel/src/memory_boot.rs` | `MALRYNTH_M1A_MEMORY_OK` |
| Virtual memory & higher-half W^X paging (M1B) | `core/kernel/src/memory/paging.rs`, `ADR-0006`, `ADR-0007` | `MALRYNTH_M1B_VMEM_OK` (`0xFFFF_FFFF_8000_0000`, RAM-only direct map, explicit MMIO window `0xFFFF_E800_0000_0000..`) |
| CPU exception handling (M1C) | `core/kernel/src/exceptions.rs`, `arch/x86_64/exceptions.rs` | `MALRYNTH_M1C_EXCEPTIONS_OK` (owned GDT, 64-bit TSS with guarded `IST1`, 256-entry IDT, `#BP` self-test, 10-case fault diagnostics) |
| Early linear GOP MMIO framebuffer console | `core/kernel/src/framebuffer.rs` | `PixelFormat::Bgrx8888 \| Rgbx8888`, `WriteThrough` MMIO, checked stride/bounds, 100% first-party 8×8 uppercase ASCII bitmap font (`docs/operations/ASSET-PROVENANCE.md`), atomic `FB_FATAL_CLAIMED` reentrancy guard, `render_boot_diagnostics`, `render_fatal_banner`, `render_panic_banner` |
| Local APIC monotonic timing (M1D-local) | `core/kernel/src/time.rs`, `arch/x86_64/apic.rs` | `MALRYNTH_M1D_LOCAL_TIMER_OK` |
| MADT-derived I/O APIC routing (M1D/M1E) | `core/kernel/src/acpi.rs`, `arch/x86_64/ioapic.rs` | `MALRYNTH_M1D_IOAPIC_OK`, `MALRYNTH_M1E_MADT_OK` |
| Terminal boot markers | `core/kernel/src/main.rs`, `tests/test-boot-acceptance.sh` | `MALRYNTH_M0_BOOT_OK` / `MALRYNTH_M0_BOOT_FAIL` (fail marker overrides prior OK markers) |

### Verified NOT Implemented (Explicitly Out of Kernel Scope)

- Native GPU acceleration, Vulkan ICD, or production compositor (`docs/graphics/GRAPHICS-STACK.md`, target M6 / H4).
- Native user-space UI applications or full OpenType/HarfBuzz/FreeType text stack (`docs/ui/TEXT-ARCHITECTURE.md`, target M6 / H4).
- General-purpose post-`ExitBootServices` input drivers (USB HID / PS/2 keyboard — target M4 / H2).
- Filesystems, transactional rollback, or offline recovery runtime (target M5 / H3).
- User authentication, localization services, audio output, networking, or Malrynth Intelligence (Vivian/Arthur/Ultron).
- Physical bare-metal boot validation on secondary hardware remains pending.

---

## 3. Multi-Agent Ownership & Coordination Boundaries

| Agent | Verified Ownership | Observed Artifacts | Argon Coordination Contract |
|---|---|---|---|
| **Neon** | Main visual identity, master logo, icon family, design tokens, typography foundation, asset specs. | **No approved master SVG/PNG logo or icon assets exist in any branch or worktree as of 2026-12-02.** | Argon authors clearly marked **provisional, replaceable** geometric emblem SVGs (`status: provisional-argon-r0`) with an explicit swap-in manifest (`tools/boot-preview/assets/assets-manifest.json`). Provisional branding is never presented as Neon-approved master branding. |
| **Carbon** | Kernel qualification, boot-stage correctness, APIC/interrupt validation, diagnostic & ABI contracts. | `core/`, `tests/test-boot-acceptance.sh`, `docs/operations/EXECUTION-BOARD.md`, PRs #4 and #5. | Argon leaves `core/`, `core/abi/`, `core/boot/`, `core/kernel/`, and kernel tests 100% untouched. Boot event contract maps directly to Carbon's actual `MALRYNTH_*` markers while isolating future-state simulated stages. |
| **Codex** | USB Creator visual & interaction polish (`feature/usb-creator-visual-r0`). | `D:/Malrynth-USB-UX` (`b92d60b`). | Argon aligns color temperature and graphite/titanium palette tokens with Codex's `_DARK_THEME` without touching `usb_gui.py` or `D:/Malrynth-USB-UX`. |
| **Hydrogen** | Future Malrynth Intelligence architecture research. | None committed in repo. | Early boot and recovery carry zero dependency on Malrynth Intelligence (no Vivian, Arthur, or Ultron in boot/recovery). |
| **Argon** | Boot & recovery visual/interaction architecture, offline host-side preview, event contract proposal, localization/accessibility validation, evidence. | `D:/Malrynth-Boot-UX` (`feature/boot-experience-r0`): `docs/ui/boot-experience/`, `tools/boot-preview/`, `tests/boot-preview/`. | Zero edits to production kernel, bootloader, ABI, panic handler, or other agents' worktrees. |

---

## 4. Local Host Tooling Verified for Offline Preview & QA

Verified on Windows 11 workstation (zero new packages installed):

- **Python 3.14.7** with stdlib `http.server`, `unittest`, and Pillow (`PIL`) available.
- **Node.js v24.19.0** with built-in `node:test` runner (zero `npm install` needed).
- **Google Chrome** and **Microsoft Edge** installed locally (supports deterministic headless DevTools Protocol screenshot capture, frame-sequence recording, and layout/paint performance telemetry).
- **FFmpeg** installed locally (supports generating lossless-palette animated GIF evidence directly from deterministic captured PNG sequences).
