# Malrynth Boot Event Contract & Presentation State Machine (R0 Proposal)

**Status:** PROPOSED (R0 — Renderer-Independent Specification; does NOT modify `core/abi` `BOOT_ABI_VERSION = 3`)  
**Owner:** Argon (`feature/boot-experience-r0`, coordinated with Carbon's `MALRYNTH_*` markers)  
**Reference Implementation:** `tools/boot-preview/src/event_contract.mjs`  

---

## 1. Architectural Principle: Presentation Observes, Never Decides

1. **Authoritative Source of Truth:** The bootloader (`malboot`) and Malrynth kernel (`core/kernel`) own actual boot success, hardware qualification, and failure decisions.
2. **Passive Presentation:** The boot presentation state machine consumes an ordered stream of typed boot events and derives a deterministic render snapshot.
3. **Failure Isolation:** A crashed, absent, or restarted graphical renderer must never block boot progression, alter kernel control flow, or override a failure state.
4. **Zero Artificial Delay:** Receiving `handoff_ready` immediately transitions the presentation state machine to `ready` regardless of animation elapsed time.

---

## 2. Schema Version & Event Envelope

Every event is a small, fixed-vocabulary, versioned record (`schemaVersion: 1`):

```json
{
  "schemaVersion": 1,
  "seq": 4,
  "timestampMs": 320,
  "type": "stage_completed",
  "origin": "kernel_verified",
  "stageId": "initializing_memory",
  "kernelMarker": "MALRYNTH_M1B_VMEM_OK",
  "code": null,
  "messageKey": "stage.initializing_memory.done",
  "detail": "Higher-half W^X paging active (0xFFFF_FFFF_8000_0000)",
  "progress": null
}
```

### Origin Classification (Technical Honesty Boundary)

| `origin` Value | Meaning |
|---|---|
| `kernel_verified` | Corresponds directly to an actual verified `e2c6fe5` loader or kernel milestone (`malboot`, `MALRYNTH_M1A_MEMORY_OK`, `MALRYNTH_M1B_VMEM_OK`, `MALRYNTH_M1C_EXCEPTIONS_OK`, `MALRYNTH_M1D_LOCAL_TIMER_OK`, `MALRYNTH_M1D_IOAPIC_OK`, `MALRYNTH_M1E_MADT_OK`, `MALRYNTH_M0_BOOT_OK`, `MALRYNTH_M0_BOOT_FAIL`). |
| `simulated_future` | Explicitly represents future milestone behavior (M4 devices, M5 services/recovery, M6 desktop handoff) in the offline host preview. UI renders an explicit simulation badge whenever simulated events are active. |

### Event Types (Closed R0 Vocabulary)

| Event `type` | Required Fields | Semantics |
|---|---|---|
| `boot_phase_changed` | `phase` | Updates high-level boot phase (`firmware_handoff`, `initial_static`, `initializing`, `ready`, `recovery`, `failed`, `panicked`). |
| `stage_started` | `stageId` | Marks a stage `active`. Creates the stage entry if unseen. |
| `stage_completed` | `stageId` | Marks a stage `completed`. Clears indeterminate progress if stage was current. |
| `stage_skipped` | `stageId`, `detail` | Marks an optional stage `skipped` (unavailable without failing boot). |
| `stage_failed` | `stageId`, `code`, `detail`, `fatal` | Marks a stage `failed`. If `fatal !== false`, transitions machine to terminal `failed` phase. |
| `warning_issued` | `code`, `detail` | Appends a non-fatal warning retained in diagnostic history without halting startup. |
| `unsupported_hardware` | `code`, `requirement`, `detail` | Transitions to terminal `unsupported_hardware` refusal state with hardware requirement evidence. |
| `fatal_failure` | `code`, `detail` | Transitions to terminal `failed` state (`MALRYNTH_M0_BOOT_FAIL`). |
| `kernel_panic` | `code`, `category`, `detail`, `exception` | Transitions to terminal `panicked` emergency state (highest precedence; overrides even `ready` or `failed`). |
| `diagnostic_mode_changed` | `enabled` | Toggles diagnostic visibility flag without changing underlying boot phase. |
| `recovery_requested` | `reason` | Transitions non-terminal startup into `recovery` interactive presentation (simulated in R0). |
| `handoff_ready` | `target` | Transitions non-terminal startup immediately to `ready` (`animationInterruptImmediate = true`). |
| `progress_updated` | `progress: { completed, total, unit }` | Sets honest **determinate** progress ONLY when `total > 0` and `0 <= completed <= total`; otherwise rejects/falls back to indeterminate. |
| `progress_unavailable` | — | Explicitly switches active indicator back to **indeterminate** mode. |
| `renderer_status` | `available`, `reason` | Signals graphics surface availability (`available: false` activates serial diagnostic fallback view while preserving boot progression). |

---

## 3. State Machine & Transition Rules

```mermaid
stateDiagram-v2
    [*] --> firmware_handoff
    firmware_handoff --> initial_static : surface_ready / phase_changed
    initial_static --> initializing : stage_started / phase_changed
    initializing --> initializing : stage_completed / stage_skipped / warning / progress
    initializing --> ready : handoff_ready (immediate, 0ms hold)
    initial_static --> ready : handoff_ready (fast boot skip)
    firmware_handoff --> ready : handoff_ready (ultra-fast boot)
    initializing --> recovery : recovery_requested
    initial_static --> recovery : recovery_requested
    initializing --> unsupported_hardware : unsupported_hardware
    initializing --> failed : fatal_failure / stage_failed(fatal)
    ready --> failed : fatal_failure (fail-marker overrides OK!)
    firmware_handoff --> panicked : kernel_panic
    initial_static --> panicked : kernel_panic
    initializing --> panicked : kernel_panic
    ready --> panicked : kernel_panic
    recovery --> panicked : kernel_panic
    failed --> panicked : kernel_panic
    unsupported_hardware --> panicked : kernel_panic
```

### Exact Edge-Case Semantics

1. **Event Ordering:** Events carry monotonically non-decreasing `seq` (and optional `timestampMs`). If a stage receives `stage_completed` without a preceding `stage_started`, the machine records an `out_of_order_notice` anomaly in diagnostic metadata and marks the stage `completed` (preserving forward progress rather than crashing the UI).
2. **Duplicate Events:** Identical `(seq, type, stageId, code)` or repeated identical terminal/stage completion events are **idempotent** — ignored for state mutation while incrementing `stats.duplicateEventsIgnored` for diagnostic visibility.
3. **Unknown Events / Unknown Schema Version:** Unknown `type` values or unsupported `schemaVersion` never throw or halt rendering. They are recorded under `anomalies` (`unknown_event` / `unsupported_schema`) and ignored safely.
4. **Failure Overrides Success (Parity with `tests/test-boot-acceptance.sh`):** Mirroring Malrynth's verified serial classifier (`MALRYNTH_M0_BOOT_FAIL` after `MALRYNTH_M0_BOOT_OK` -> `fail-marker`), `fatal_failure` and `kernel_panic` ALWAYS override `ready`. Once in `failed`, `unsupported_hardware`, or `panicked`, subsequent `handoff_ready` or `stage_completed` events are **rejected** (terminal latch — never fakes recovery from a fatal state).
5. **Panic Precedence:** `kernel_panic` is the absolute highest-priority terminal state and supersedes `failed`, `unsupported_hardware`, `recovery`, and `ready`. A second `kernel_panic` increments `panic.nestedCount` without corrupting the primary fault record (mirroring `PANIC_IN_PROGRESS` / `FB_FATAL_CLAIMED`).
6. **Missing Events / Stalled Stage:** If no events arrive while in `initializing`, the state machine remains honestly in `initializing` with indeterminate progress — it never invents synthetic completion or fake percentages.
7. **Renderer Restart / Reattachment:** Because state is derived purely by folding events (`reduceBootState(state, event)`), a restarted renderer replays the retained bounded ring buffer (e.g., last 64 events + current stage table) and reconstructs the exact authoritative visual state without needing kernel coordination.
8. **Diagnostic Information Boundaries:** In Standard Mode, only concise status captions and non-sensitive error codes are surfaced. Raw addresses (`CR2`, `RIP`, `PML4`, framebuffer MMIO virtual addresses) stay isolated in Diagnostic Mode and expanded Panic Technical Details, never leaked into casual standard-mode labels or transmitted off-device.

---

## 4. Mapping to Verified `e2c6fe5` Kernel Markers

| Real Kernel Marker (`core/kernel/src/main.rs`) | Proposed R0 Event Equivalent |
|---|---|
| `malboot` handoff (`BOOT_ABI_VERSION = 3`) | `boot_phase_changed(initial_static)` + `stage_started(preparing_startup)` |
| `MALRYNTH_M1A_MEMORY_OK` | `stage_completed(preparing_startup)` + `stage_started(initializing_memory)` |
| `MALRYNTH_M1B_VMEM_OK` | `stage_completed(initializing_memory)` |
| `MALRYNTH_M1C_EXCEPTIONS_OK` | `stage_completed(initializing_exceptions)` |
| `MALRYNTH_M1D_LOCAL_TIMER_OK` | `stage_completed(initializing_time)` |
| `MALRYNTH_M1D_IOAPIC_OK` | `stage_started/completed(initializing_interrupts)` |
| `MALRYNTH_M1E_MADT_OK` | `stage_completed(initializing_interrupts)` |
| `MALRYNTH_M0_BOOT_OK` | `handoff_ready(target: "kernel_m1d_idle")` |
| `MALRYNTH_M0_BOOT_FAIL` | `fatal_failure(code: "MALRYNTH_M0_BOOT_FAIL")` |
| `KERNEL PANIC` / `CPU EXCEPTION FAULT` | `kernel_panic(...)` |
