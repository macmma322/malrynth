# Malrynth

**An independent operating system with its own kernel.**

Malrynth is not a Linux distribution, a Linux fork, or a desktop environment. It is a new
operating-system family built on its own kernel, with a capability-oriented hybrid
microkernel architecture, user-space drivers, and no ambient authority for native
applications.

```
        firmware (UEFI)
              |
        Malrynth Boot
              |
        MALRYNTH KERNEL
              |
        Malrynth system services
              |
        Malrynth runtime/platform
              |
        applications
```

Linux is a development host, a compatibility target, and a source of architectural lessons.
**It is never Malrynth's production host kernel.**

---

## Status: M1A integrated on `main`; M1B + M1C candidate verified in QEMU; M1D + M1E continuation verified on supported QEMU CPUs (negative OVMF/APIC boundary and bare-metal qualification open)

Malrynth's status is tracked explicitly by evidence boundary rather than merged into a single claim:

- **Integrated on `main`:** M0 UEFI boot handoff and M1A deterministic physical-memory ownership.
- **Implemented on `feature/m1c-hardware-readiness` (PR #4, pending maintainer merge & [ADR-0007](docs/adr/ADR-0007-virtual-address-space-layout.md) sign-off) and M1D/M1E continuation branches:**
  - Boot ABI v3 (`BOOT_ABI_VERSION = 3`, `EXPERIMENTAL` pre-M3) with checked `u32` wire enum codes and raw header validation prior to forming `&BootInfo`.
  - Hardened `ET_EXEC` ELF64 loader (`malboot`) enforcing W^X segments, checked bounds/overlap arithmetic, `< 4 GiB` bootstrap placement, and executable file-backed entry points.
  - M1B higher-half kernel transition (`0xFFFF_FFFF_8000_0000`), Malrynth-owned 4-level page tables, cross-alias physical-frame W^X enforcement, RAM-only direct map ([ADR-0006](docs/adr/ADR-0006-physical-direct-map-scope.md)), guarded kernel stacks, initial kernel heap (`alloc`), and explicit `WriteThrough` MMIO GOP diagnostic console.
  - M1C descriptor tables (`GDT`, 64-bit `TSS` with guarded `IST1` double-fault stack, 256-gate `IDT`), live `#BP` (`int3` → `iretq`) register-preservation self-test, recursive-fault containment, and deterministic exception diagnostics.
  - M1D Local APIC bring-up (`IA32_APIC_BASE` reserved-bit & non-RAM aperture checks), quarantined 8259A PIC, calibrated TSC/PIT/APIC timer, lock-free monotonic time, 15-GPR interrupt preservation, and bounded MADT-derived I/O APIC routing (`ISA IRQ0` → `GSI`, vector `0x31`, unicast destination validation, masked teardown, and `ISR`/`ESR` verification).
  - M1E bounded ACPI RSDP/RSDT/XSDT/MADT validation (`AcpiReclaimable | Reserved` firmware ownership, checksum/length/duplicate checks, non-RAM MMIO aperture enforcement, and conflict rejection).
  - Read-only host hardware inspector and isolated `mock://` GPT/FAT32 boot-media generator/verifier.
- **QEMU-verified on Windows 11 (QEMU 11.1.0 TCG):** Deterministic 3x boot gate emitting `MALRYNTH_M1A_MEMORY_OK`, `MALRYNTH_M1B_VMEM_OK`, `MALRYNTH_M1C_EXCEPTIONS_OK`, `MALRYNTH_M1D_LOCAL_TIMER_OK`, `MALRYNTH_M1D_IOAPIC_OK`, `MALRYNTH_M1E_MADT_OK`, and `MALRYNTH_M0_BOOT_OK` in order (`qemu64` and `Haswell`); panic-backtrace + symbolizer path; all 10 live M1C CPU/memory fault cases (including `#DF` on `IST1`); isolated `[SYNTHETIC]` kernel-level `CpuLacksLocalApic` refusal check; and byte-identical cross-path build reproducibility.
- **Open qualification boundaries:**
  - On Windows QEMU 11.1 + bundled `edk2-x86_64-code.fd`, `-cpu qemu64,-apic` halts inside OVMF SEC (`BaseXApicX2ApicLib.c:460 ASSERT ApicBaseMsr.Bits.EN != 0`) before PEI/DXE/UEFI boot manager or `malboot`, and is classified honestly as `UNSUPPORTED ENVIRONMENT` (non-zero gate exit; never promoted to a kernel-refusal pass).
  - Linux execution was not re-run in the Windows qualification session (historical Linux checks recorded in [DEVELOPMENT-ENVIRONMENT.md](docs/operations/DEVELOPMENT-ENVIRONMENT.md)).
  - **Physical hardware verification:** **Not yet performed** (explicitly pending first bare-metal bring-up on the secondary test PC).

Sample serial boot output on this M1C candidate (`./tools/run-qemu`):

```text
MALRYNTH KERNEL
version: 0.0.1-dev (ABI-V3 RELEASE)
arch: x86_64
boot: UEFI (higher-half)
cpu: AuthenticAMD QEMU Virtual CPU version 2.5+ (phys_bits=40, virt_bits=48, nx=true)
M1A physical memory:
  raw descriptors: 123 (complete)
  canonical ranges: 43
  metadata: 0x0000000000001000..0x0000000000011000 (16 frames, 62400 bytes bitmap payload)
  frames: represented=250678 allocatable=249538 reserved=1140 allocated=0 free=249538
  allocator self-check: 32 unique frames, accounting restored
MALRYNTH_M1A_MEMORY_OK
M1C: installing descriptor tables
M1B virtual memory:
  pml4=0x0000000000011000 segments=3 leaves=3049 max_phys_bits=40 wx=cross-alias-verified
  controls: cr0.wp=1 efer.nxe=1 cr4.la57=0 kernel-direct-alias=absent
  direct-map: base=0xffff800000000000 ranges=15 (RAM-only, ADR-0006)
  guarded stack: 0xffffe00000004000..0xffffe00000014000 (guard=16 KiB)
  kernel heap: 0xffffc00000001000..0xffffc00000101000 (1024 KiB, alloc + invariants ok)
  frames after M1B+IST1 tables: free=249238 (allocated=300 for tables/stacks/heap)
MALRYNTH_M1B_VMEM_OK
M1C exception handling:
  gdt=0xffffffff80021270 tss=0xffffffff800149cc idt=0xffffffff800212a0 (256 gates)
  ist1 double-fault stack: 0xffffe00000018000..0xffffe0000001c000 (guarded)
  self-test: #BP (int3 -> iretq) 15-GPR + RIP + RSP preservation verified
MALRYNTH_M1C_EXCEPTIONS_OK
framebuffer discovered (1280x800, stride 1280 px, BGRX8888, 0x0000000080000000)
framebuffer diagnostics: active (1280x800, BGRX8888, phys 0x0000000080000000 -> mmio 0xffffe80000000000)
boot services exited
kernel image: virt 0xffffffff80000000..0xffffffff800222a0 (136 KiB), phys 0x0000000010000000 (240 KiB loaded)
kernel entered successfully
MALRYNTH_M0_BOOT_OK
```

**Not implemented:** General PCI/MSI/MSI-X device interrupt routing (M4), SMP bring-up and `MALRYNTH_M1_BOOT_OK` (M1F), scheduling, user mode, processes, capabilities, IPC, drivers, filesystems, networking, general graphics, and every application. See the [roadmap](docs/roadmap/README.md).

## Quick start

Native Windows (canonical/current development path):

```powershell
python tools/windows/malrynth.py doctor
python tools/windows/malrynth.py build
python tools/windows/malrynth.py test --boots 3
python tools/windows/malrynth.py check-fault-path
python tools/windows/malrynth.py check-reproducible
python tools/windows/malrynth.py m1d-check
```

Linux reference path:

```bash
./tools/bootstrap   # user-local rustup toolchain + targets, and git hooks
./tools/doctor      # read-only: report what is present and what is missing
./tools/build       # build loader + kernel, assemble the ESP
./tools/test        # fmt, clippy, unit tests, and 3x QEMU boot
```

Watch it boot:

```bash
./tools/run-qemu --interactive
```

Requirements: Rust (via rustup — the version is pinned), QEMU, and OVMF. No `clang`, `lld`,
`cmake` or `ninja` is needed; the Rust toolchain ships its own linker. `tools/doctor` reports
anything missing and how to get it, and never installs anything itself.

## Repository layout

```
docs/       constitution, architecture, ADRs, research, roadmap,
            security, performance, compatibility, specs, operations, legal
manifests/  component inventory, product compositions, release records
tools/      bootstrap doctor build test run-qemu status
            symbolize check-panic-path check-reproducible scan-secrets + git hooks
core/       abi/  boot/uefi/ (malboot)  kernel/
```

If the kernel panics, it prints a validated frame-pointer backtrace; resolve it with:

```bash
./tools/run-qemu | ./tools/symbolize
```

**One repository, deliberately.** Not seven. The reasoning — and the explicit, testable
criteria for when a component earns its own repository — is in
[ADR-0001](docs/adr/ADR-0001-repository-topology.md).

## Where to start reading

| If you want to know | Read |
|---|---|
| What Malrynth is for | [The Constitution](docs/constitution/MALRYNTH-CONSTITUTION-DRAFT.md) |
| How it is structured | [System Overview](docs/architecture/SYSTEM-OVERVIEW.md) |
| Why one repository | [ADR-0001](docs/adr/ADR-0001-repository-topology.md) |
| What is actually secure today | [Threat Model](docs/security/THREAT-MODEL.md) |
| What happens next | [Roadmap](docs/roadmap/README.md) · [Master roadmap](docs/roadmap/MASTER-ROADMAP.md) |
| How M0 works | [M0](docs/roadmap/M0.md) |
| How to build and test on Windows | [Development environment](docs/operations/DEVELOPMENT-ENVIRONMENT.md) |
| **How the whole platform fits together** | [Platform layers](docs/architecture/PLATFORM-LAYERS.md) |
| **Where any component belongs** | [Platform capability map](docs/architecture/PLATFORM-CAPABILITY-MAP.md) |
| **What must exist before X** | [Dependency graph](docs/architecture/DEPENDENCY-GRAPH.md) |
| **What we build vs reuse** | [Build vs reuse matrix](docs/architecture/BUILD-VS-REUSE-MATRIX.md) |
| **What is still undecided** | [Open questions](docs/architecture/OPEN-QUESTIONS.md) |

## A note on documentation

Every document labels itself **LOCKED**, **PROPOSED**, **EXPERIMENTAL**, **DEFERRED** or
**UNSOLVED**, and no document describes an unbuilt system in the present tense. Most of the
architecture here is PROPOSED. Saying so is the point: a project that overstates its own
state in its own documentation cannot be engineered.

## Licensing

**None yet, deliberately.** Malrynth is private and unreleased; all rights are reserved. See
[LICENSING-STATUS.md](docs/legal/LICENSING-STATUS.md) for why the choice is being deferred
and what it is constrained by.
