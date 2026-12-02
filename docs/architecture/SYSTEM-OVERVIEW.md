# Malrynth System Overview

**Status:** PROPOSED (architecture). Integrated on `main` through M0 boot and M1A physical-memory
ownership; M1B higher-half virtual memory, GOP MMIO diagnostics, M1C exception handling, M1D
Local APIC / monotonic time / bounded MADT I/O APIC routing, and M1E MADT discovery are implemented
and QEMU-verified on supported profiles in continuation branches (pending maintainer merge,
ADR-0007 sign-off, bare-metal verification, and M1F SMP); M1F and higher milestones remain
unimplemented.

## What Malrynth is

Malrynth is an independent operating-system family with its own kernel. It is not a Linux
distribution, a Linux fork, or a desktop environment.

```
        firmware (UEFI today)
              |
        Malrynth Boot            <- implemented (M0 + ABI v3 / W^X ELF64 checks)
              |
        MALRYNTH KERNEL          <- main: M0 + M1A; branch: + M1B paging/heap/MMIO + M1C exceptions
              |
        Malrynth system services <- M2-M5
              |
        Malrynth runtime         <- M5-M7
              |
        applications
```

Linux appears in Malrynth only in roles that sit *beside or above* the kernel, never beneath
it: as today's development host, as a compatibility target, later as a guest VM, and
possibly as an isolated driver-compatibility domain. **Linux is never Malrynth's production
host kernel.** Any design that would require it is rejected by definition.

## Kernel shape

A **capability-oriented hybrid microkernel**:

- The kernel owns the minimum that cannot be delegated: address spaces, threads, scheduling,
  IPC, and the object/capability system.
- Drivers run in user space by default, confined by the IOMMU where the hardware permits.
- Services (filesystems, network stack, device management) are ordinary user-space programs
  holding capabilities.
- "Hybrid" is an admission, not a hedge: some paths (scheduling-adjacent work, the fast IPC
  path) will live in the kernel for performance, and each such case must be justified in an
  ADR rather than absorbed silently.

## Authority

There is no ambient authority for native applications. A program can do exactly what its
capabilities permit. This is the single most consequential architectural commitment in the
project, because it cannot be retrofitted: an OS that starts with ambient authority never
removes it. See `CAPABILITY-MODEL.md`.

## Products

Desktop, Server, Mobile and Console are **compositions**, not forks. There is one kernel and
one platform; a product selects a shell, a service set, a driver profile, a policy set, a
package set, and an update channel. See `PRODUCT-COMPOSITION.md`. Creating four kernels
would be the fastest available way to destroy the project.

## Architectures

x86-64 first, ARM64 later. No ARM64 code exists. The constraint that matters today is that
architecture-specific code is confined behind `core/kernel/src/arch/`, so ARM64 is an
additive change rather than a rewrite. `arch/mod.rs` enforces this with a `compile_error!`
on unsupported targets rather than a silent stub.

## Current state (M1A integrated on `main`; M1B + M1C verified in QEMU on candidate branch; M1D-local and M1E parser verified on continuation branch)

Implemented and verified in QEMU on this branch:

- A UEFI loader (`malboot`) that reads, validates, and places a static `ET_EXEC` ELF64 kernel
  image with checked bounds, segment W^X enforcement, `< 4 GiB` bootstrap placement, and
  executable file-backed entry verification.
- A versioned, `#[repr(C)]` handoff ABI (`BOOT_ABI_VERSION = 3`, `EXPERIMENTAL` pre-M3) with
  checked integer wire codes and header validation prior to dereferencing `BootInfo`.
- `ExitBootServices`, transferring the machine from firmware to Malrynth.
- M1A canonical physical-memory ownership and deterministic two-bitmap frame allocation.
- M1B higher-half kernel transition (`0xFFFF_FFFF_8000_0000`), Malrynth-owned 4-level page
  tables, cross-alias physical W^X enforcement, RAM-only physical direct map (ADR-0006),
  guarded stacks, bounded kernel heap (`alloc`), and explicit `WriteThrough` MMIO GOP console
  (ADR-0007 `PROPOSED`).
- M1C owned `GDT`, 64-bit `TSS` with guarded `IST1` double-fault stack, 256-entry `IDT`,
  `#BP` (`int3` → `iretq`) register-preservation self-test, and 10-case controlled CPU/memory
  fault diagnostics.
- M1D Local APIC, monotonic time, and bounded MADT-derived I/O APIC routing (`ISA IRQ0` → `GSI`,
  vector `0x31`, unicast destination validation, masked cleanup, and `ISR`/`ESR` checks), plus
  M1E validated ACPI RSDP/RSDT/XSDT/MADT discovery and non-RAM MMIO aperture enforcement.
  Deterministic QEMU boot, panic-path, 10-case fault-suite, and reproducibility checks pass on
  Windows QEMU 11.1 (`qemu64` and `Haswell`). End-to-end `-cpu qemu64,-apic` halts inside OVMF SEC
  on QEMU 11.1's debug-asserted `edk2-x86_64-code.fd` (`UNSUPPORTED ENVIRONMENT`), while isolated
  `[SYNTHETIC]` fault-test injection verifies kernel-side `CpuLacksLocalApic` refusal. Physical
  bare-metal verification remains pending.

Not implemented, and not pretended to be: general PCI/MSI/MSI-X interrupt routing (M4), SMP (M1F), user mode, processes, scheduling, syscalls, capabilities,
IPC, drivers, filesystems, networking, general graphics, and every application.
