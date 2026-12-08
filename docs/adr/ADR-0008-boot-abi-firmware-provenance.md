# ADR-0008: Preserve firmware provenance and separately admit boot devices

**Status: PROPOSED.** Candidate boot ABI v4. ABI v3 remains the current experimental contract. This
proposal is documentation only; implementation, acceptance, and qualification changes require
separate approval. It depends on [ADR-0006](ADR-0006-physical-direct-map-scope.md) and must be
reconciled with proposed [ADR-0007](ADR-0007-virtual-address-space-layout.md) without accepting it.

## Context and decision

At #9 `375731895cd4289ec7b0329658f3e63abc712d0c`, the [loader mapping](https://github.com/macmma322/malrynth/blob/375731895cd4289ec7b0329658f3e63abc712d0c/core/boot/uefi/src/main.rs#L397-L429)
loses the distinction between ACPI NVS, firmware MMIO and other reserved classes. The
[kernel ACPI and MMIO gates](https://github.com/macmma322/malrynth/blob/375731895cd4289ec7b0329658f3e63abc712d0c/core/kernel/src/acpi.rs#L254-L334)
admit generic reserved pages as readable ACPI storage and either reserved or absent pages as
writable MMIO candidates. The [ownership overrides](https://github.com/macmma322/malrynth/blob/375731895cd4289ec7b0329658f3e63abc712d0c/core/kernel/src/memory_boot.rs#L304-L363)
cannot restore provenance after the fact. UEFI classification is not a hardware inventory or a
device identity. Multiple firmware-derived observations can corroborate decoding, but are not
independent trust roots. This proposal constrains malformed or conflicting handoffs; it does not
attest a privileged loader, firmware, chipset or hypervisor.

| Option | Security and parsing | ABI cost and migration | Future fit |
| --- | --- | --- | --- |
| A. Extend normalized classes | Improves distinctions but loses original attributes and still cannot identify devices. | Smallest wire/layout cost; changed semantics still require versioning. | Likely another redesign for PCI and ACPI lifecycle. |
| B. Original EFI types/attributes alongside normalized ownership | Retains evidence, but duplicated classes introduce conflict and a second validation path. | One fixed extra record cost per map row plus migration. | Useful for diagnostics; insufficient for access decisions by itself. |
| C. Separate validated ACPI and device-aperture descriptors only | A small access surface, but overly trusting loader-aperture claims can hide conflicts without raw map evidence. | Small for a few devices; format becomes harder to evolve if it serializes grants. | Useful boundary with an ownership ledger; alone cannot support auditing or allocation. |
| **D. Raw firmware snapshot and narrowly scoped evidence; derive authority in kernel** | One original map, bounded ACPI copies, positive device corroboration. No firmware-to-permission shortcut. | Paired format migration with fixed memory and bounded validation. | Preserves useful facts without freezing a device or capability model. |

Recommend **D**. Original firmware classification and attributes are immutable evidence. Physical
ownership is derived by the kernel; allocation eligibility is a separate predicate. Readable ACPI
evidence does not authorize MMIO. Device admission is kernel-derived; mapping permissions and
effective cache policy are separately computed. Runtime and unknown spans grant none of these.

## Proposed wire layout

Fixed-width little-endian integers and explicit 8-byte layout. No Rust enum, bool, usize, native
pointer, implicit padding, or firmware-native variable stride on the wire. The names below are
illustrative. Add compile-time size/alignment/offset assertions and golden bytes before approval
to implement. Addresses are physical bytes unless labeled virtual; offsets are packet-relative.

| Record | Bytes | Fields in order |
| --- | ---: | --- |
| `BootInfoV4Header` | 128 | `magic:u64, version:u32, header_bytes:u32` (0/8/12); `total_bytes:u32, efi_descriptor_version:u32`; `kernel_phys_base:u64, kernel_bytes:u64, kernel_virt_base:u64`; three `SliceRef` values (firmware map, ELF segments, ACPI references); `acpi_payload_offset:u32, acpi_payload_bytes:u32, gop_offset:u32, reserved:u32, reserved2:[u64;2]`. Zero GOP offset means absent. No live RSDP or EFI system-table pointer. |
| `SliceRef` | 16 | `offset:u32, count:u32, stride:u32, reserved:u32`. Require exact stride. Empty lists require zero offset/count, still with canonical stride. |
| `FirmwareDescriptorV4` | 32 | `phys_start:u64, page_count:u64, efi_attributes:u64, efi_type:u32, reserved:u32`. Maximum 512. Copy original type and attribute bits from the final map, without relabeling kernel or handoff pages. |
| `KernelSegmentV4` | 32 | `virt_addr:u64, phys_addr:u64, mem_size:u64, flags:u32, reserved:u32`. Maximum 16, preserving explicit existing ELF segment semantics, not an EFI ownership row. |
| `AcpiCopyRef` | 24 | `source_phys:u64, payload_offset:u32, payload_bytes:u32, kind:u32, reserved:u32`. Maximum three; kinds 1=RSDP, 2=selected RSDT/XSDT, 3=MADT. Source is provenance and pointer-linkage evidence only; kernel never dereferences it. Require a complete unique set for M1D/M1E. Initial profile supports exact 36-byte ACPI 2+ RSDP and at most 4096 bytes each for root and MADT, no silent truncation. |
| `GopEvidenceV4` | 48 | `base_phys:u64, bytes:u64, width:u32, height:u32, stride_pixels:u32, pixel_format:u32, bar_index:u32, reserved:u32, pci_locator:u32, evidence_flags:u32`. At most one. Optional PCI locator packs segment:16/bus:8/device:5/function:3. With its flag set, BAR index is 0–5, subject to valid 64-bit BAR pairing. Without it, locator and index are zero. No other flag bits. |

All reserved values are zero. Directory structures and copy starts are aligned to 8 bytes; packet
base is page-aligned. Maximum wire packet is seven 4 KiB pages (28 KiB), including padding, with
8228 bytes of ACPI objects before alignment. Preallocate below the supported bootstrap address
limit. Check separate static kernel budgets for ownership/canonical endpoints and overlays, including
up to one LAPIC, eight I/O APICs and one GOP aperture. Confirm measured low-memory headroom; limits
are deliberate fail-closed caps, not proof every system fits.

Validate checked count×stride, offset+length, page_count×4096, end-exclusive lengths, page rounding
and physical/canonical address limits. Check every covering page; no first-page-only approval or
implicit hole coverage. Reject overlapping wire slices, duplicate ACPI kinds, unexplained
overlapping EFI rows, unsupported descriptor layouts, malformed ELF permissions and conflicting
ownership. Decode raw integers before producing internal types. Unknown EFI types are preserved
but unavailable; unknown or unsupported attributes cannot grant allocation, reads or a cache
type. Unknown Malrynth discriminants, flag bits and nonzero reserved fields reject the affected
record or essential bundle.

## Loader and kernel responsibilities

**Loader before ExitBootServices:** allocate owned handoff backing. Locate RSDP by UEFI
configuration-table GUID. Use a valid XSDT if advertised; do not silently fall back from a corrupt
one. Explicitly support RSDT only for the allowed absent-XSDT case. On each root-entry inspection
validate the whole SDT header span before reading it; validate the selected full table before
copy. Require bounds, signature, checksums and a unique MADT. Copy only bounded RSDP/root/MADT;
do not parse AML for this milestone.

Root/MADT sources must be positively readable ACPI Reclaim or ACPI NVS, excluding MMIO, gaps,
generic reserved, runtime-marked device ranges, and allocatable RAM. For the exact RSDP pointer
only, permit explicitly supported firmware-data classes (including validated boot-services or
runtime **data**), not code, device or unknown ranges. This authorizes a bounded copy before exit,
not a lasting mapping of an entire class. Read only through a boot context with verified backing
and safe access. Capture GOP geometry plus handle/device-path/resource evidence where available;
do not resize BARs, probe arbitrary addresses, reprogram bridges or enable DMA to gather evidence.

**Final map:** retain descriptors from the successful ExitBootServices attempt. Recheck all
source spans and packet allocation against that map without reading source bytes again. Map churn,
unsupported descriptors and capacity overflow do not allow truncation. Return a normal EFI error
while services are live. After exit, never call EFI; give a bounded diagnostic on a previously
safe channel and halt if an essential condition fails.

**Kernel:** the paired loader guarantees readable boot-owned backing for the fixed prefix before
the first read; address arithmetic and identity coverage alone do not prove RAM. Validate the
prefix, packet extent, source provenance and all internal slices before forming typed references.
Recheck copied checksums and RSDP→root→MADT linkage against recorded source addresses without
chasing firmware pointers. Keep copied evidence kernel-owned read-only and NX; do not map original
firmware table spans as a shortcut.

Only positively compatible conventional WB RAM is initially allocator-eligible after ownership
overlays. Reserve kernel image, handoff and copied pages, allocator metadata and other owned RAM
independently of access. Keep boot-service/loader memory, ACPI reclaim, ACPI NVS,
persistent/unaccepted memory and unknown classes unavailable initially. Runtime code/data or
`EFI_MEMORY_RUNTIME` is a distinct reservation even if the primary type differs. Do not invoke
runtime services, reclaim the memory or include firmware/ACPI/device/unknown regions in the
ordinary WB direct map. Only positively eligible classified RAM and explicitly permitted owned
RAM aliases are mapped by the direct map. Reclamation later is an explicit lifecycle transition.

## Positive device admission

Require affirmative evidence of the exact decoded span and a checked non-conflict proof on all
rounded pages. EFI MMIO alone is never sufficient. If the EFI map omits an aperture, admit it
only when corroboration actually identifies that decoded resource and rules out competing
ownership. An ordinary hole is no evidence. Conflicts, unsupported cache behavior or lack of
corroboration deny the mapping. Never probe an unknown candidate address for its ID.

| Device | Minimum evidence for initial M1 profile |
| --- | --- |
| xAPIC / x2APIC | Valid supported CPUID mode and architectural `IA32_APIC_BASE`, agreement with the validated MADT address for xAPIC, exact disjoint 4 KiB MMIO span and compatible cache type. The CPU MSR supplies the positive evidence even if UEFI has no row. Verify controller ID/version/capabilities and boot-enabled BSP before device programming. x2APIC uses the qualified MSR interface; it gets no MMIO span. |
| I/O APIC | MADT identifies a candidate, not an authorization. Require a separately established chipset/VM resource: e.g. verified Intel 8-series identity plus documented read-only PCI configuration evidence of decode/base/enable on an approved profile, or an exact configured QEMU machine resource contract corroborated with the admitted machine identity. Validate the source and span before touching either indirect register, including selector writes. Compare ID/version, capacity, GSI coverage and destination after admission. Unknown profiles or undocumented decode are unsupported, even with an EFI MMIO row. An ACPI `ACPI0009` resource may corroborate discovery in future, but does not establish hardware decode independent of firmware by itself. No fixed-address guessing. |
| GOP | Valid selected linear GOP mode and geometry, associated with the actual adapter resource via device handle/path and an independent BAR/resource read or an explicitly qualified platform reservation/decode path. Check size, stride, mode, containment and every rounded page; exclude register regions, RAM, runtime or collateral BAR memory. A prefetchable BAR alone proves neither pixel backing nor safe caching. Missing EFI row still requires exact positive decode and disjointness. `PixelBltOnly`, headless and unresolved stolen-memory layouts use serial-only mode. |

The admission result is a kernel-internal exclusive token for kind, span and corroborated identity,
not a serialized grant. M1 uses supervisor-only RW where needed, NX, and UC where the effective
PAT/MTRR type is compatible; defer WC. Audit **all** aliases (bootstrap identity, firmware,
higher-half, direct map and stale translations). Retire incompatible aliases with proper
translation invalidation before device access. Do not assume changing PTE cache bits defeats
effective PAT/MTRR constraints. Changing bootstrap layout to prove this is an explicit
implementation dependency, not an exemption.

## Failure, migration and verification

* **Failure:** wrong version, malformed packet, unvalidated essential memory/table evidence, or
  absent essential LAPIC/I/O APIC fails closed with bounded diagnostics and no success marker.
  Optional invalid GOP degrades to serial without MMIO. Do not retry with unchecked physical
  reads or invoke firmware services after exit. Existing synthetic versus real negative policy
  stays unchanged.
* **Pairing:** require exact version and size. Both mismatch directions must reject on the
  guaranteed stable prefix before version-specific reads. Current v3 documents a raw caller
  backing assumption: preserve a readable legacy prefix/extent for that first access and confirm
  actual entry behavior, not just structure tests. Propose a kernel-embedded expected-handoff
  marker checked during ELF validation before exit by the updated loader. Missing marker is not a
  valid v4 pair. The runtime entry still checks the prefix, so legacy loaders that cannot check
  the new marker are not trusted to perform negotiation. Do not ship a mixed compatibility mode.
* **Migration:** after explicit approval and qualified M1C, implement paired loader/kernel together
  on a separate M1D/M1E candidate. Start with host-only serializer/decoder checks. Label artifact
  versions and hashes. Keep known-good matched v3 artifacts for rollback, never an old/new swap.
  No manifest, qualification-policy or ADR-0007 change is part of this proposal.
* **Prerequisites:** capture representative final maps and device evidence on exact QEMU/OVMF
  profiles and the exact reference board later; prove low-memory/alias budget and the approved
  read-only platform evidence path before implementation. Define runtime non-use, bootstrap
  diagnostic safety and paired-tool compatibility with Windows and Linux.

| Lane | Required evidence |
| --- | --- |
| ABI / parser | Golden bytes, sizes/offsets and integer decoding; strict malformed flags, bounds, overflow, disjoint slices, cross-page checks, capacity limits and both loader/kernel mismatch directions. Unknown EFI preserved and unavailable. |
| Ownership / ACPI | Reclaim vs. NVS vs. allowed RSDP-only data; checksums, duplication, linkage, changed final map, allocator/direct-map exclusions, runtime reservation, read-only NX copy. |
| Devices / aliases | Positive and absent-map cases, insufficient or conflicting evidence refused before device access, xAPIC/x2APIC, unsupported/headless GOP, UC effective type, translation retirement and no conflicting aliases. Use host fixtures for structural negative checks. |
| Boot | Exact artifact and firmware hashes, Linux and native Windows QEMU on supported profiles after M1C. Distinguish real CPU refusal, synthetic fixture and pre-kernel failure/unavailable. Preserve maps and serial evidence. Physical testing is later and separately authorized. |

Later PCIe discovery owns discovery and resources; IOMMU policy owns DMA domains and proves
device isolation. CPU MMIO is **not** DMA ownership. User-space drivers should receive derived
kernel authority, not loader addresses. ACPI lifecycle work owns reclamation/NVS/AML transitions.
None is in this milestone.

References: [UEFI Boot Services](https://uefi.org/specs/UEFI/2.11/07_Services_Boot_Services.html),
[UEFI configuration tables](https://uefi.org/specs/UEFI/2.11/02_Overview.html),
[UEFI GOP](https://uefi.org/specs/UEFI/2.11/12_Protocols_Console_Support.html),
[ACPI MADT](https://uefi.org/specs/ACPI/6.6/05_ACPI_Software_Programming_Model.html),
[ACPI memory maps](https://uefi.org/specs/ACPI/6.6/15_System_Address_Map_Interfaces.html),
[ACPI namespace I/O APIC resources](https://uefi.org/specs/ACPI/6.6/06_Device_Configuration.html#gsb-global-system-interrupt-base),
[Intel SDM](https://www.intel.com/content/www/us/en/developer/articles/technical/intel-sdm.html) and
[Intel 8-series PCH datasheet](https://www.intel.com/content/dam/www/public/us/en/documents/datasheets/8-series-chipset-pch-datasheet.pdf).
