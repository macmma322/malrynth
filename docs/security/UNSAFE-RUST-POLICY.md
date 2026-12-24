# Unsafe Rust Policy

**Status:** LOCKED. Rule 5 is enforced by the compiler. Rules 2, 3, 4 and 6 are enforced by
review only; see [Verification](#verification) and [Known debts](#known-debts).

## Why a policy

Rust's safety guarantees hold only for safe code. A kernel cannot be written entirely in safe
Rust — page tables, MMIO, context switching and FFI have no safe expression. The risk is not
that `unsafe` exists; it is that `unsafe` **spreads**, until "written in Rust" implies a
guarantee the code does not provide.

Malrynth does not claim safety from its language. It claims a *small, audited* unsafe surface.

## Rules

**1. Safe by default.** `unsafe` is permitted only where no safe construct expresses the
operation.

**2. Confined to audited locations.** `unsafe` may appear in:

- `core/kernel/src/arch/**` — instructions, port I/O, CPU state
- page-table and MMIO code (M1)
- DMA buffer management (M4)
- syscall and exception entry (M1C/M2)
- context switching (M2)
- allocator internals (M1)
- FFI boundaries
- `malboot` — firmware calls and image placement

Anywhere else, `unsafe` requires an ADR. This list grows only by ADR.

**Open item:** the inventory below records `unsafe` in `core/abi`, `core/kernel/src/serial`,
`core/kernel/src/debug`, `core/kernel/src/main.rs` and `core/kernel/src/memory_boot.rs`. None
of these is named in the list above and no ADR covers them. Until an ADR extends the list or
the code moves, this is a known gap between the rule and the code, not an accepted exception.

**3. Every `unsafe` block carries a `SAFETY:` comment** stating the invariants that make it
sound and who guarantees them. A block without one is a defect regardless of correctness —
an unjustified block cannot be reviewed, only re-derived.

**4. Every `unsafe fn` documents a `# Safety` section** stating the caller's obligations.

**5. `unsafe_op_in_unsafe_fn` is forbidden crate-wide.** An `unsafe fn` body is not
implicitly an unsafe block; each operation is delimited and justified separately. Enforced
by `#![forbid(unsafe_op_in_unsafe_fn)]` in every Malrynth crate.

**6. Blocks are minimal.** Wrap the operation, not the surrounding logic.

**7. Never `#![allow(unsafe_code)]` globally**, and never silence a soundness lint to make a
build pass. If a lint is wrong, document why in the `SAFETY:` comment.

**8. `unsafe` in a PR is a review trigger.** Once review exists, an `unsafe` diff is never
approved on skim.

## Current inventory (M0 / M1)

| Location | Purpose | Justification |
|---|---|---|
| `core/abi/src/lib.rs` | `BootInfo::validate_raw_header` (`read_unaligned` at `offset_of!`) | Validates wire header fields before constructing `&BootInfo` |
| `core/kernel/src/arch/x86_64/mod.rs` | `in`/`out`/`cli`/`hlt`, `CR0`/`CR2`/`CR3`/`CR4`/`IA32_EFER`, `.text.boot` trampoline (including its `CPUID` NX probe; Rust-side `CPUID` uses the safe `core::arch` intrinsic) | No safe expression for CPU instructions or control registers |
| `core/kernel/src/arch/x86_64/exceptions.rs` | `LGDT`/`LTR`/`LIDT`/`SGDT`/`SIDT`/`STR`, segment reloads, exception/IRQ entry stubs, `#BP` self-test, stack-bounded frame walk, `fault-test` | Hardware descriptor registers, interrupt/exception ABI entry, and deliberate fault injection |
| `core/kernel/src/arch/x86_64/apic.rs` | `IA32_APIC_BASE`, 8259A PIC quarantine, `MmioUncached` xAPIC / x2APIC MSR access, 8254 PIT Ch2 calibration, finite `STI; NOP; PAUSE x8; CLI` IRQ windows for the timer self-test | Hardware interrupt controller registers and calibrated monotonic timer bring-up (M1D) |
| `core/kernel/src/arch/x86_64/ioapic.rs` | `MmioUncached` `IOREGSEL`/`IOWIN` volatile reads/writes (selector bounded `<= 0xFF`), 8254 PIT Ch0 port I/O, mask-all before the first IRQ window, routed-IRQ check through the same finite IRQ window under a bounded poll budget | MADT-derived I/O APIC register programming and live routed interrupt verification (M1D) |
| `core/kernel/src/serial/mod.rs` | 16550 UART port I/O (`COM1`, TX wait bounded at 1,000,000 status reads after which `COM1` is marked unavailable, `const` handle) | Polled port I/O before locks exist; no `static mut` `&mut` aliasing on exception entry |
| `core/kernel/src/memory_boot.rs` | Early `.bss` scratch slices, pre-`CR3` identity-mapped firmware table copies (`AcpiReclaimable | Reserved`), M1A metadata arena zeroing/slices | Single-threaded early boot before heap exists; bounds and ownership validated before dereference |
| `core/kernel/src/framebuffer.rs` | Volatile MMIO pixel writes (`MmioPixelSink`) | MMIO device writes inside M1A-reserved framebuffer bounds |
| `core/kernel/src/main.rs` | `.bss` zeroing; `BootInfo` deref; entry/trampoline handoff; post-`CR3` read-only direct-map `RSDP` signature verification | Linker symbols, the loader contract, and validated read-only direct-map ranges |
| `core/boot/uefi/src/main.rs` | Image placement, `ExitBootServices`, kernel entry | Firmware interaction and control transfer |
| `core/kernel/src/debug/mod.rs` | Reading `rbp`; dereferencing frame pointers | No safe way to walk a stack; **every frame is validated before dereference** (alignment, direction, bounded gap) precisely because the input is a possibly-corrupt stack |
| `core/kernel/src/memory/paging.rs` / `heap.rs` (M1B) | Page-table frame access, `CR3` activation, `GlobalAlloc` backing | Hardware page-table walking and Rust allocator interface |

`boot/uefi/src/elf.rs` contains **no `unsafe`** — deliberately. It parses untrusted input,
which is precisely where unsafe code is least acceptable, so every field is read by
bounds-checked little-endian extraction rather than by casting the buffer.

## Known debts

- Rules 3 and 4 are not fully met: a small number of `unsafe` blocks have no adjacent
  `SAFETY:` comment, and several private `unsafe fn`s in `arch/x86_64/apic.rs` and
  `arch/x86_64/ioapic.rs` have no `# Safety` section. Rule 6 is not met where one block holds
  many unsafe operations.
- `COM1` UART port I/O is unsynchronized across multiple CPUs (`const SerialPort` avoids Rust
  `&mut static` aliasing UB on single-CPU exception/interrupt re-entry, **but hardware port access
  must acquire an IRQ-safe spinlock in M1F when SMP starts additional CPUs**). Recorded in-source
  and here so it is not discovered by a race.

## Verification

`tools/test` runs `clippy -D warnings` for every crate on its real target. That set does not
include `clippy::undocumented_unsafe_blocks`, and `missing_safety_doc` covers only exported
functions, so no tool checks rules 2, 3, 4 or 6 today. Planned:
`cargo-geiger`-style accounting so the unsafe surface is a tracked metric that can regress
visibly, rather than a number nobody measures.
