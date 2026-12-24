# Malrynth Interrupts, Local APIC, and Deterministic Time Architecture

**Status:** EXPERIMENTAL — M1D Local APIC and monotonic time, bounded live M1E ACPI/MADT
discovery, and controlled I/O APIC routing of one interrupt (8254 PIT IRQ0, through its MADT
override, to vector `0x31`) are implemented. This file describes the code. Whether a given
commit was observed running in a guest is a separate claim, made only by the logs of
`tools/test` and `tools/check-m1d-timer` for that commit. General external device routing
remains deferred; `MALRYNTH_M1_BOOT_OK` is deferred until M1F SMP bring-up per
[`docs/roadmap/M1.md`](../roadmap/M1.md).

## 1. Interrupt vector ownership (`0..=255`)

All 256 IDT entries are present 64-bit ring-0 Interrupt Gates (`type = 0x8E`, `DPL = 0`), which
atomically clear `RFLAGS.IF` on entry so maskable interrupts cannot nest recursively on the kernel
stack. Only Vector `8` (`#DF`) uses `IST1`; external interrupts execute on the active guarded
64 KiB kernel stack so `IST1` is never clobbered by an external IRQ.

| Vector Range | Assignment | EOI Policy | Notes |
|---|---|---|---|
| `0x00..=0x1F` (`0..=31`) | Architectural CPU exceptions | Never (`CPU`) | Exact SDM error-code / synthetic-`0` stubs; `#BP` self-tested; `#DF` on guarded `IST1`. |
| `0x20..=0x2F` (`32..=47`) | Quarantined legacy 8259A PIC | LAPIC `EOI` iff `ISR[vec]` is set | Remapped out of `0x08..0x0F` and masked (`0xFF` on `0x21`/`0xA1`) before `IF = 1`. An 8259A delivery leaves `ISR` clear and gets no `EOI`. |
| `0x30` (`48`) | Local APIC Timer | Mandatory LAPIC `EOI` | Periodic / one-shot local timer interrupt; verified with 15-GPR + `RSP` preservation. |
| `0x31` (`49`) | Controlled I/O APIC routed interrupt | Mandatory LAPIC `EOI` | 8254 PIT IRQ0 routed through its MADT override for the bounded routed-IRQ self-check. |
| `0x32..=0xFD` (`50..=253`) | Reserved for M4 I/O APIC & MSI | Conditional on LAPIC `ISR` | Bounded diagnostic counter; sends LAPIC `EOI` iff `ISR[vec]` is set. |
| `0xFE` (`254`) | Local APIC `LVT_ERROR` | Mandatory LAPIC `EOI` | Latches `ESR` (`0x280`), increments bounded error counter, logs up to 4 warnings. |
| `0xFF` (`255`) | Local APIC `SVR` Spurious | LAPIC `EOI` iff `ISR[vec]` is set | Low nibble `0xF` satisfies P6/Haswell `SVR[3:0]` rules. A genuine spurious interrupt leaves `ISR` clear and gets **no** `EOI` (SDM §10.9); a set bit means a real source used the vector. |

Every I/O APIC redirection entry is masked before the first interrupt window opens. Interrupts
on vectors without an expected source are counted per finite boot IRQ window; 1024 in one
window halts the boot with `FATAL: M1D interrupt storm` instead of looping.

## 2. Local APIC discovery and MMIO safety

1. **Capability verification:** Queries `CPUID.01H:EDX[9]` (`APIC`) and `CPUID.01H:ECX[21]`
   (`x2APIC`) before executing `RDMSR(IA32_APIC_BASE)` (`0x1B`). Systems lacking `APIC` fail
   closed cleanly (`CpuLacksLocalApic`) without `#GP` or triple-faulting.
2. **Non-hardcoded physical base:** Extracts the 4 KiB physical page frame from `IA32_APIC_BASE`,
   validates it against `CPUID` `MAXPHYADDR`, reserves it as `OwnershipKind::Reserved` in M1A
   (excluding it from the WB RAM direct map per ADR-0006), and maps it explicitly as
   `MappingPermissions::MmioUncached` (`PCD=1, PWT=1, RW-, NX`) at `0xFFFF_EFFF_FFFF_F000` inside
   M1B's Explicit MMIO Window.
3. **Conservative xAPIC default:** Never blindly enables `x2APIC` (`EXTD`) when firmware hands off
   in `xAPIC` mode, preserving uniform behavior on Intel Haswell (`i7-4790K`) and QEMU `qemu64`.
   If firmware already locked `EXTD = 1` and `CPUID` confirms `x2APIC`, MSR access (`0x800..`) is
   used safely rather than attempting an illegal `EXTD 1 -> 0` transition.

## 3. Deterministic monotonic time and calibration

- **Primary counter:** Serialized `LFENCE; RDTSC` (`u64` cycle delta from post-calibration anchor),
  converted to nanoseconds via overflow-safe `u128` fixed-point arithmetic
  (`(delta_ticks as u128 * 1_000_000_000) / tsc_hz as u128`, saturating only past `u64::MAX` ns
  ≈ 584.9 years) and clamped monotonically via atomic `fetch_max` so backward skew can never occur.
- **Calibration hierarchy (never fabricated):**
  1. `CPUID.15H` nominal core crystal + ratio, used for the `TSC` only when no hypervisor is
     present and the vendor is `GenuineIntel`.
  2. Three-window median hardware reference against **8254 PIT Channel 2** (`1,193,182 Hz`, speaker
     disabled, `11,932` ticks ≈ `10 ms` per window, bounded poll ceiling) calibrating both `TSC`
     and `LAPIC Timer` (`divide-by-16`). It always runs; it is the only `TSC` source under a
     hypervisor and the preferred `LAPIC Timer` source everywhere.
  3. Hypervisor `CPUID` timing leaves (`0x40000010`) are deliberately **not** used: they are not
     a generic timing ABI.
  4. Explicit `CalibrationSource::Uncalibrated` (`elapsed_nanos = None`) if no reliable reference
     exists — wall-clock RTC/UEFI time is never treated as monotonic authority.

## 4. Scope boundary (M1D vs M1E vs M1F)

- **Delivered in this slice (`MALRYNTH_M1D_LOCAL_TIMER_OK` and `MALRYNTH_M1E_MADT_OK`):** Local APIC bring-up, 8259A PIC
  quarantine, TSC + Local APIC timer calibration, lock-free monotonic clock, live timer interrupt
  delivery + 15-GPR preservation + `EOI` `ISR=0` verification, the pure `no_std` safe-Rust
  ACPI RSDP/RSDT/XSDT/MADT parser, and bounded live read-only firmware-table discovery.
- **Delivered by M1D-routing (`MALRYNTH_M1D_IOAPIC_OK`):** I/O APIC discovery from the MADT,
  masking of every redirection entry, and Interrupt Source Override (`ISO`) driven routing of
  one controlled interrupt (never hardcoded to QEMU assumptions).
- **Deferred:** general external device interrupt routing and any driver use of it (M4).
- **Deferred to M1F:** Secondary CPU (`AP`) startup, per-CPU state, SMP spinlocks, and final
  `MALRYNTH_M1_BOOT_OK`.
