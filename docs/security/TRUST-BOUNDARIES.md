# Trust Boundaries

**Status:** DRAFT. Only the M0 boundaries are real.

A trust boundary is a point where data or control crosses between components with different
authority. Every one must be enumerated, because an unenumerated boundary is an unvalidated
boundary.

## M0 — implemented

```
  [firmware / UEFI]          outside the TCB; unverifiable by Malrynth
        |
        |  (B1) firmware loads BOOTX64.EFI
        v
  [malboot]                  in the TCB while it runs; ceases to exist at ExitBootServices
        |
        |  (B2) reads kernel.elf from the ESP
        |  (B3) BootInfo handoff
        v
  [malrynth-kernel]          the runtime TCB
```

**B1 — firmware → loader.** Malrynth cannot validate the firmware that loaded it. Trusted by
necessity, documented as such (`THREAT-MODEL.md` T14).

**B2 — ESP → loader.** The kernel image is untrusted input: it comes from a filesystem an
attacker with disk access could modify. *Validated now:* ELF magic, 64-bit little-endian
class, `ET_EXEC`, `EM_X86_64`, `p_filesz <= p_memsz`, every segment's bytes present within
the file, segment count bounded, and the link address matching the loader's expectation.
Fields are read by bounds-checked little-endian extraction, never by casting a possibly
unaligned buffer. *Not validated:* authenticity. There is no signature check, so an attacker
who can write to the ESP can replace the kernel. This is **accepted and documented** for M0;
Secure Boot and image signing are M5.

**B3 — loader → kernel.** The kernel validates raw `BootInfo` pointer bounds (`< 4 GiB`, 8-byte
aligned) and reads only integer header fields (`magic`, `abi_version == 3`, `struct_size`) before
constructing `&BootInfo`. Wire enum codes (`MemoryKind`, `PixelFormat`) are transmitted as `u32`
integers and checked via `TryFrom<u32>`, and the kernel refuses to run if placement addresses or
`PT_LOAD` W^X segment descriptors fail validation. The GOP framebuffer description is admitted
only if its pixel buffer (`stride * height * 4`, at most 256 MiB) covers nothing but holes or
`Reserved` frames and no APIC page; otherwise it is dropped and boot continues on serial. A mismatch here would otherwise produce a
kernel interpreting arbitrary memory as structured data — a silent failure, which is the worst kind.

**B4 — firmware ACPI/MADT & APIC MSR → kernel (M1D/M1E continuation).** Firmware tables remain
untrusted for structural integrity even though compromised firmware (`THREAT-MODEL.md` T14) stays
outside the TCB. *Validated now:* every `RSDP`/`RSDT`/`XSDT`/`MADT` byte is checked to reside inside
`OwnershipKind::AcpiReclaimable` or `OwnershipKind::Reserved` (never memory the kernel allocates), bounded to
`<= 4 KiB` per SDT, checksum-verified, and rejected on zero-length TLV entries, broadcast APIC IDs
(`0xFF` / `u32::MAX`), contradictory overrides, or out-of-range `ISO` records. Before inserting
`Reserved` MMIO overrides or mapping `MmioUncached` pages, `validate_mmio_aperture_non_ram` refuses
an `IA32_APIC_BASE` or MADT I/O APIC aperture that overlaps memory the handoff types as usable
RAM, `BootInfo`, `KernelImage`, or `UefiRuntime` (the framebuffer is admitted afterwards and is
itself refused if it overlaps an APIC page); `IA32_APIC_BASE` reserved bits are rejected;
`IOAPICVER` bounds redirection entries to `1..=119` (rejecting floating `0xFFFF_FFFF` MMIO); and
I/O APIC destinations are verified against usable MADT processors in unicast range `0..=254`.
An I/O APIC is identified by its MADT address, validated version and GSI range; an ID register
that differs from the MADT ID is reported, not refused. *Not validated:* cryptographic
authenticity of firmware ACPI tables; and whether a `Reserved` range is really non-RAM, because
the loader folds boot-services memory, ACPI NVS and unknown firmware types into `Reserved`
(ADR-0008, proposed, would carry that provenance).

## Planned boundaries (not implemented)

| Boundary | Crossing | Validation required |
|---|---|---|
| user → kernel | syscalls | Every argument untrusted; all pointers validated; no TOCTOU |
| kernel → user | IPC delivery | No kernel memory disclosure; no uninitialised padding |
| service → service | IPC | Each service treats peers as untrusted |
| driver → kernel | interrupts, DMA | IOMMU confinement; drivers unprivileged |
| device → memory | DMA | IOMMU; explicitly absent protection where no IOMMU exists |
| network → stack | packets | Fully untrusted; stack unprivileged |
| filesystem → VFS | on-disk structures | Untrusted; parsed in user space, never in the kernel |
| update → system | images | Signature verification, anti-rollback |
| build → artifact | CI | Pinned deps, reproducibility, provenance |

## Rule

**Data crossing a boundary is untrusted until validated, and validation happens on the
receiving side.** A sender's promise is not a check. This applies to the M0 ELF loader
exactly as it will apply to the M3 syscall layer.
