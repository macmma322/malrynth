# Development Environment

**Status:** LOCKED for the current development model. Re-verify with the platform doctor on
any new machine.

## Canonical development environment

Native Windows is the canonical/current development environment. The supported entry point is:

```powershell
python tools/windows/malrynth.py doctor
python tools/windows/malrynth.py build
python tools/windows/malrynth.py test --boots 3
```

The M1C/M1D/M1E qualification gates have dedicated native subcommands:

```powershell
python tools/windows/malrynth.py check-fault-path
python tools/windows/malrynth.py check-reproducible
python tools/windows/malrynth.py m1d-check
```

`m1d-check` boots `qemu64` (1024 MiB) and `Haswell` (2048 MiB) with stage `M1D_LOCAL`, validates
calibrated timer and ordered `MALRYNTH_M1D_LOCAL_TIMER_OK`, `MALRYNTH_M1D_IOAPIC_OK`,
`MALRYNTH_M1E_MADT_OK`, and `MALRYNTH_M0_BOOT_OK` markers, checks IRQ delivery, 15-GPR
preservation, EOI/ISR acknowledgement, routed I/O APIC delivery (`ISA IRQ0` → `GSI`), and
positive monotonic time. When `invariant_tsc=false` under TCG, it enforces the bounded 8254 PIT
Channel 2 calibration contract without claiming invariant-TSC stability.

Negative APIC qualification (`-cpu qemu64,-apic`) uses explicit five-state classification:

- `PASS` — guest reached the kernel and emitted `Validation(CpuLacksLocalApic)` + `MALRYNTH_M0_BOOT_FAIL` with zero faults/panics and zero synthetic markers.
- `FAIL` — guest emitted prohibited success markers, panicked/faulted, or failed for the wrong reason.
- `INCONCLUSIVE` — stop boundary or expected kernel refusal could not be established (e.g. empty serial timeout without firmware diagnostics).
- `UNSUPPORTED ENVIRONMENT` — firmware halted before reaching UEFI boot manager/`malboot` (on QEMU 11.1's bundled `edk2-x86_64-code.fd`, OVMF SEC halts at `BaseXApicX2ApicLib.c:460 ASSERT ApicBaseMsr.Bits.EN != 0`, captured on `isa-debugcon` `0x402`).
- `HARNESS ERROR` — QEMU/infrastructure crash (such as WHPX `kernel-irqchip=on` `0xC0000005` when `apic_state == NULL`).

Only `PASS` exits zero on the hardware/VM negative gate; `UNSUPPORTED ENVIRONMENT`, `INCONCLUSIVE`,
and `HARNESS ERROR` remain non-zero so CI never promotes an unreachable firmware state to a
qualified kernel pass. A separate isolated `[SYNTHETIC]` `fault-test` run (`synthetic-no-apic`)
proves kernel-side `CpuLacksLocalApic` refusal after `M1A..M1C` and is explicitly labelled
synthetic. None of these QEMU checks claim physical bare-metal compatibility.

### Boot-stage & diagnostic framebuffer contract (Argon UX handoff)

1. **Ordered serial markers (`M1D_LOCAL`):** `MALRYNTH_M1A_MEMORY_OK` → `MALRYNTH_M1B_VMEM_OK` →
   `MALRYNTH_M1C_EXCEPTIONS_OK` → `MALRYNTH_M1D_LOCAL_TIMER_OK` → `MALRYNTH_M1D_IOAPIC_OK` →
   `MALRYNTH_M1E_MADT_OK` → `MALRYNTH_M0_BOOT_OK` (or `MALRYNTH_M0_BOOT_FAIL` on any fatal refusal,
   unhandled CPU exception, or panic). `MALRYNTH_M1_BOOT_OK` remains reserved for M1F SMP.
2. **GOP MMIO lifecycle:** Firmware GOP (`PixelFormat::Bgrx8888` or `Rgbx8888`, 32-bit linear,
   preserving intra-page byte offset) is reserved as `OwnershipKind::Framebuffer`, excluded from
   the WB RAM direct map, and mapped `WriteThrough` (`RW-`, `NX`) at `0xFFFF_E800_0000_0000` before
   `CR3` switches. `publish_post_cr3_framebuffer` exposes it only *after* `CR3` and `IDT` activation;
   headless or unsupported GOP configurations degrade cleanly to serial-only output.
3. **Normal & fatal rendering:** Normal boot renders `DiagnosticSnapshot` via allocation-free
   `render_boot_diagnostics` using the clean-room 8x8 bitmap font. Any post-`CR3` fatal refusal,
   CPU exception (`FatalBannerInfo`: `title` + `detail`), or kernel panic (`render_panic_banner`)
   acquires one-shot atomic ownership via `claim_fatal_framebuffer()` (`FB_FATAL_CLAIMED`) so
   secondary faults can never re-enter framebuffer MMIO.

The repository and build outputs remain path-independent: a particular drive letter, user
profile, worktree name, Cargo home, or rustup home is never part of the compiler/linker
contract. QEMU and a matching OVMF code/variables pair are required for boot validation;
the pinned Rust toolchain and targets are defined by the repository. The Windows tooling
discovers host installations and reports missing dependencies rather than installing them.

Git Bash remains necessary for the repository secret scanner and Git hooks. It is not the
build-system authority: native Windows build, test, artifact verification, panic validation,
and reproducibility are owned by `tools/windows/malrynth.py` and its package.

## Linux reference environment (historically validated 2026-08-19)

Linux remains a supported reference and historical validation environment. Its tools are
valuable for cross-platform contract validation, but the host below is no longer described
as the current canonical machine.

| | |
|---|---|
| OS | Ubuntu 26.04 LTS, Linux 7.0.0-29-generic |
| Architecture | x86_64, 12 CPUs |
| Historical repository root | `/media/Data/Malrynth` |
| Rust | 1.97.1 (pinned via `rust-toolchain.toml`) |
| QEMU | 10.2.1 |
| OVMF | 2025.11 (`/usr/share/OVMF/OVMF_CODE_4M.fd`, `OVMF_VARS_4M.fd`) |
| KVM | available |

Not installed and **not required**: `clang`, `lld`, `llvm-config`, `cmake`, `ninja`. The Rust
toolchain ships `rust-lld` and `rust-objcopy`, which is the entire link toolchain Malrynth
needs (ADR-0003). `mtools` is absent and is optional — see "Known gaps".

## The NTFS constraint (important)

`/media/Data` is **NTFS via ntfs-3g (FUSE)**. Verified behaviour:

| Property | Result |
|---|---|
| Symlinks | work |
| Case sensitivity | case-sensitive |
| **POSIX mode bits** | **not stored — `chmod` is a silent no-op; everything reads `0777`** |

### Consequence for Git, and the mitigation

With default settings Git would see every file as mode `0777` and record **every file as
`100755`**, so a fresh clone on ext4 would have every source file executable. The repository
is therefore configured with:

```
git config core.fileMode false
git config core.autocrlf false
git config core.eol lf
```

`core.fileMode=false` makes Git record `100644` for new files and ignore mode changes.
Scripts that genuinely need the executable bit are marked explicitly in the index:

```
git update-index --chmod=+x tools/build
```

**`tools/doctor` checks this and fails if `core.fileMode` is not `false` on such a
filesystem**, because the failure is otherwise silent and only visible to whoever clones next.

`core.autocrlf=false` with `core.eol=lf` overrides the global `autocrlf=input` so the
repository is byte-identical regardless of host or mount, and `.gitattributes` enforces
`* text=auto eol=lf` for any other clone.

### Consequence for build performance

ntfs-3g is a FUSE filesystem: every file operation crosses to userspace. A Rust `target/`
directory contains tens of thousands of small files, so builds are materially slower than on
ext4. `target/` is git-ignored, so it can live anywhere:

```bash
export CARGO_TARGET_DIR="$HOME/.cache/malrynth-target"
```

`tools/lib.sh` honours `CARGO_TARGET_DIR`, and `tools/doctor` suggests this when it detects a
FUSE/NTFS root. It is **not** set in `.cargo/config.toml`, because a committed absolute path
would break every other machine.

These NTFS/FUSE rules describe that Linux reference mount only. They do not prohibit a native
Windows checkout; Windows repository hygiene is validated by the native tooling and CI.

## Linux reference quick start

```bash
git clone https://github.com/macmma322/malrynth.git
cd malrynth
./tools/bootstrap   # user-local rustup toolchain + targets only
./tools/doctor      # read-only readiness report
./tools/build       # loader + kernel + ESP
./tools/test        # fmt, clippy, unit tests, 3x QEMU boot
./tools/run-qemu --interactive   # watch it boot
```

`tools/bootstrap` is the only tool that mutates anything, and it touches **only** user-local
rustup state. System packages are never installed automatically; `tools/doctor` reports what
is missing and how to obtain it, and the decision stays with the developer.

## Known gaps

- **`mtools` is absent**, so no real distributable FAT ESP image can be produced. The boot
  test uses QEMU's virtual FAT (`fat:rw:`), which needs neither root nor extra packages.
  Producing a `.img`/`.iso` requires `mtools` (or root for a loop mount) and is deferred;
  `tools/doctor` reports it as optional. It was deliberately **not** installed.
- **KVM group membership** — `/dev/kvm` is accessible here; on a machine where it is not,
  QEMU falls back to TCG and boots more slowly. Timing measured under TCG is not
  representative (see `docs/performance/BENCHMARK-METHODOLOGY.md`).
