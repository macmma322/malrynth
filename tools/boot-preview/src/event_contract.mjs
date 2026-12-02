/**
 * Renderer-independent Malrynth Boot Event Contract & Presentation State Machine (R0).
 *
 * Architectural invariant:
 * - Pure deterministic state reduction (`applyBootEvent(state, event) -> nextState`).
 * - Zero DOM, browser, timer, or rendering dependencies.
 * - Presentation observes authoritative boot events; it never decides boot success.
 * - Mirrors `tests/test-boot-acceptance.sh` fail-overrides-success contract.
 */

export const SCHEMA_VERSION = 1;

export const BOOT_PHASES = Object.freeze([
  "firmware_handoff",
  "initial_static",
  "initializing",
  "ready",
  "recovery",
  "unsupported_hardware",
  "failed",
  "panicked",
]);

export const TERMINAL_PHASES = Object.freeze(
  new Set(["unsupported_hardware", "failed", "panicked"])
);

export const VALID_EVENT_TYPES = Object.freeze(
  new Set([
    "boot_phase_changed",
    "stage_started",
    "stage_completed",
    "stage_skipped",
    "stage_failed",
    "warning_issued",
    "unsupported_hardware",
    "fatal_failure",
    "kernel_panic",
    "diagnostic_mode_changed",
    "recovery_requested",
    "handoff_ready",
    "progress_updated",
    "progress_unavailable",
    "renderer_status",
  ])
);

const MAX_EVENT_HISTORY = 128;

export function isTerminalPhase(phase) {
  return TERMINAL_PHASES.has(phase);
}

export function createInitialBootState(metadata = {}) {
  return {
    schemaVersion: SCHEMA_VERSION,
    phase: "firmware_handoff",
    diagnosticMode: Boolean(metadata.diagnosticMode),
    rendererAvailable: metadata.rendererAvailable !== false,
    rendererUnavailableReason: metadata.rendererUnavailableReason || null,
    timingReliable: metadata.timingReliable !== false,
    handoffTarget: null,
    handoffHoldMs: 0,
    animationInterruptedOnReady: false,
    activeStageId: null,
    hasSimulatedEvents: false,
    metadata: {
      kernelVersion: metadata.kernelVersion || "0.0.1-dev",
      buildIdentity: metadata.buildIdentity || "ABI-V3 RELEASE",
      bootAbiVersion: metadata.bootAbiVersion || 3,
      pixelFormat: metadata.pixelFormat || "BGRX8888",
      framebufferResolution: metadata.framebufferResolution || "1280x720",
    },
    stages: [],
    warnings: [],
    anomalies: [],
    progress: {
      mode: "indeterminate", // "indeterminate" | "determinate"
      completed: 0,
      total: 0,
      unit: "",
    },
    failure: null,
    unsupportedHardware: null,
    panic: null,
    recovery: {
      requested: false,
      reason: null,
    },
    serialLog: [],
    history: [],
    seenEventKeys: new Set(),
    stats: {
      acceptedEvents: 0,
      duplicateEventsIgnored: 0,
      unknownEventsIgnored: 0,
      outOfOrderNotices: 0,
      lastSeq: -1,
      lastTimestampMs: 0,
    },
  };
}

function cloneState(state) {
  return {
    ...state,
    metadata: { ...state.metadata },
    stages: state.stages.map((s) => ({ ...s })),
    warnings: state.warnings.map((w) => ({ ...w })),
    anomalies: state.anomalies.map((a) => ({ ...a })),
    progress: { ...state.progress },
    failure: state.failure ? { ...state.failure } : null,
    unsupportedHardware: state.unsupportedHardware ? { ...state.unsupportedHardware } : null,
    panic: state.panic ? { ...state.panic } : null,
    recovery: { ...state.recovery },
    serialLog: [...state.serialLog],
    history: [...state.history],
    seenEventKeys: new Set(state.seenEventKeys),
    stats: { ...state.stats },
  };
}

function recordSerial(next, timestampMs, line) {
  if (!line) return;
  const ts = String(Math.max(0, Math.round(timestampMs || 0))).padStart(5, " ");
  next.serialLog.push(`[${ts} ms] ${line}`);
  if (next.serialLog.length > MAX_EVENT_HISTORY) {
    next.serialLog.shift();
  }
}

function upsertStage(next, stageId, patch) {
  let stage = next.stages.find((item) => item.id === stageId);
  if (!stage) {
    stage = {
      id: stageId,
      status: "pending",
      origin: patch.origin || "kernel_verified",
      kernelMarker: patch.kernelMarker || null,
      startedAtMs: null,
      completedAtMs: null,
      detail: "",
      code: null,
    };
    next.stages.push(stage);
  }
  Object.assign(stage, patch);
  return stage;
}

function makeDedupeKey(event) {
  return [
    event.seq ?? "noseq",
    event.type,
    event.stageId ?? "",
    event.phase ?? "",
    event.code ?? "",
    event.target ?? "",
  ].join("|");
}

/**
 * Pure state reducer. Validates event schema/type, enforces ordering/duplicate/terminal
 * invariants, and returns the next presentation state snapshot.
 */
export function applyBootEvent(prevState, rawEvent, options = {}) {
  const next = cloneState(prevState);

  if (!rawEvent || typeof rawEvent !== "object") {
    next.stats.unknownEventsIgnored += 1;
    next.anomalies.push({ kind: "malformed_event", detail: "Event must be a non-null object" });
    return next;
  }

  const schemaVersion = rawEvent.schemaVersion ?? SCHEMA_VERSION;
  if (schemaVersion !== SCHEMA_VERSION) {
    next.stats.unknownEventsIgnored += 1;
    next.anomalies.push({
      kind: "unsupported_schema",
      detail: `Unsupported schemaVersion=${schemaVersion}`,
    });
    return next;
  }

  if (!VALID_EVENT_TYPES.has(rawEvent.type)) {
    next.stats.unknownEventsIgnored += 1;
    next.anomalies.push({
      kind: "unknown_event",
      detail: `Ignored unknown event type "${String(rawEvent.type)}"`,
    });
    return next;
  }

  const timestampMs = Number.isFinite(rawEvent.timestampMs)
    ? Math.max(0, rawEvent.timestampMs)
    : next.stats.lastTimestampMs;
  const seq = Number.isInteger(rawEvent.seq) ? rawEvent.seq : next.stats.lastSeq + 1;
  const origin = rawEvent.origin === "simulated_future" ? "simulated_future" : "kernel_verified";

  // Deduplicate identical event deliveries (idempotent).
  const dedupeKey = makeDedupeKey({ ...rawEvent, seq });
  if (Number.isInteger(rawEvent.seq) && next.seenEventKeys.has(dedupeKey)) {
    next.stats.duplicateEventsIgnored += 1;
    return next;
  }
  if (Number.isInteger(rawEvent.seq) && rawEvent.seq < next.stats.lastSeq) {
    next.stats.outOfOrderNotices += 1;
    next.anomalies.push({
      kind: "out_of_order_seq",
      detail: `Received seq=${rawEvent.seq} after seq=${next.stats.lastSeq}`,
    });
  }
  next.seenEventKeys.add(dedupeKey);

  if (origin === "simulated_future") {
    next.hasSimulatedEvents = true;
  }

  next.stats.acceptedEvents += 1;
  next.stats.lastSeq = Math.max(next.stats.lastSeq, seq);
  next.stats.lastTimestampMs = Math.max(next.stats.lastTimestampMs, timestampMs);

  next.history.push({ ...rawEvent, seq, timestampMs, origin });
  if (next.history.length > MAX_EVENT_HISTORY) {
    next.history.shift();
  }

  // Diagnostic mode & renderer status updates are permitted even in terminal/non-terminal states.
  if (rawEvent.type === "diagnostic_mode_changed") {
    next.diagnosticMode = Boolean(rawEvent.enabled);
    return next;
  }

  if (rawEvent.type === "renderer_status") {
    next.rendererAvailable = Boolean(rawEvent.available);
    next.rendererUnavailableReason = rawEvent.available ? null : rawEvent.reason || "GOP_UNAVAILABLE";
    if (!rawEvent.available) {
      recordSerial(
        next,
        timestampMs,
        `renderer: unavailable (${next.rendererUnavailableReason}) — continuing on serial console`
      );
    }
    return next;
  }

  // Kernel panic has absolute highest precedence (even over ready/failed/unsupported).
  if (rawEvent.type === "kernel_panic") {
    if (next.phase === "panicked" && next.panic) {
      next.panic.nestedCount = (next.panic.nestedCount || 0) + 1;
      recordSerial(next, timestampMs, "KERNEL PANIC (NESTED)");
      return next;
    }
    next.phase = "panicked";
    next.progress = { mode: "indeterminate", completed: 0, total: 0, unit: "" };
    next.panic = {
      code: rawEvent.code || "ERR_KERNEL_PANIC",
      category: rawEvent.category || "Unhandled Kernel Exception",
      detail: rawEvent.detail || "Fatal kernel fault encountered.",
      stageId: rawEvent.stageId || next.activeStageId || "initializing_exceptions",
      reference: rawEvent.reference || "MLR-PANIC-0001",
      exception: rawEvent.exception || null,
      nestedCount: 0,
      timestampMs,
    };
    recordSerial(next, timestampMs, `KERNEL PANIC: ${next.panic.category} (${next.panic.code})`);
    recordSerial(next, timestampMs, "MALRYNTH_M0_BOOT_FAIL");
    return next;
  }

  // Fatal failure overrides `ready` (parity with classify_boot_serial in test-boot-acceptance.sh).
  if (rawEvent.type === "fatal_failure") {
    if (next.phase === "panicked") {
      return next;
    }
    next.phase = "failed";
    next.progress = { mode: "indeterminate", completed: 0, total: 0, unit: "" };
    next.failure = {
      code: rawEvent.code || "MALRYNTH_M0_BOOT_FAIL",
      stageId: rawEvent.stageId || next.activeStageId || "preparing_startup",
      detail: rawEvent.detail || "A critical boot stage failed.",
      evidence: rawEvent.evidence || [],
      timestampMs,
    };
    recordSerial(next, timestampMs, `FATAL: ${next.failure.detail} (${next.failure.code})`);
    recordSerial(next, timestampMs, "MALRYNTH_M0_BOOT_FAIL");
    return next;
  }

  // Unsupported hardware refusal latches terminal state (except panic).
  if (rawEvent.type === "unsupported_hardware") {
    if (next.phase === "panicked") {
      return next;
    }
    next.phase = "unsupported_hardware";
    next.progress = { mode: "indeterminate", completed: 0, total: 0, unit: "" };
    next.unsupportedHardware = {
      code: rawEvent.code || "ERR_UNSUPPORTED_HARDWARE",
      requirement: rawEvent.requirement || "Required x86-64 hardware feature",
      detail: rawEvent.detail || "Platform failed mandatory hardware qualification.",
      evidence: rawEvent.evidence || [],
      timestampMs,
    };
    recordSerial(
      next,
      timestampMs,
      `REFUSED: ${next.unsupportedHardware.requirement} (${next.unsupportedHardware.code})`
    );
    recordSerial(next, timestampMs, "MALRYNTH_M0_BOOT_FAIL");
    return next;
  }

  // Terminal latch: once failed, unsupported_hardware, or panicked, reject non-fatal recovery
  // or false success events (except explicit user-initiated preview recovery navigation if allowed).
  if (isTerminalPhase(next.phase)) {
    next.anomalies.push({
      kind: "ignored_after_terminal",
      detail: `Ignored "${rawEvent.type}" while in terminal phase "${next.phase}"`,
    });
    return next;
  }

  switch (rawEvent.type) {
    case "boot_phase_changed": {
      if (BOOT_PHASES.includes(rawEvent.phase)) {
        next.phase = rawEvent.phase;
        if (rawEvent.serialLine) {
          recordSerial(next, timestampMs, rawEvent.serialLine);
        }
      } else {
        next.anomalies.push({
          kind: "invalid_phase",
          detail: `Unknown phase "${String(rawEvent.phase)}"`,
        });
      }
      break;
    }

    case "stage_started": {
      if (!rawEvent.stageId) break;
      const existing = next.stages.find((s) => s.id === rawEvent.stageId);
      if (existing && existing.status === "active") {
        next.stats.duplicateEventsIgnored += 1;
        break;
      }
      if (next.phase === "firmware_handoff" || next.phase === "initial_static") {
        next.phase = "initializing";
      }
      next.activeStageId = rawEvent.stageId;
      upsertStage(next, rawEvent.stageId, {
        status: "active",
        origin,
        kernelMarker: rawEvent.kernelMarker || existing?.kernelMarker || null,
        startedAtMs: existing?.startedAtMs ?? timestampMs,
        detail: rawEvent.detail || existing?.detail || "",
      });
      recordSerial(
        next,
        timestampMs,
        rawEvent.serialLine || `stage.start: ${rawEvent.stageId}${rawEvent.detail ? ` — ${rawEvent.detail}` : ""}`
      );
      break;
    }

    case "stage_completed": {
      if (!rawEvent.stageId) break;
      const existing = next.stages.find((s) => s.id === rawEvent.stageId);
      if (existing && existing.status === "completed") {
        next.stats.duplicateEventsIgnored += 1;
        break;
      }
      if (!existing) {
        next.stats.outOfOrderNotices += 1;
        next.anomalies.push({
          kind: "completed_without_start",
          detail: `Stage "${rawEvent.stageId}" completed without prior stage_started`,
        });
      }
      if (next.phase === "firmware_handoff" || next.phase === "initial_static") {
        next.phase = "initializing";
      }
      upsertStage(next, rawEvent.stageId, {
        status: "completed",
        origin,
        kernelMarker: rawEvent.kernelMarker || existing?.kernelMarker || null,
        startedAtMs: existing?.startedAtMs ?? timestampMs,
        completedAtMs: timestampMs,
        detail: rawEvent.detail || existing?.detail || "",
      });
      if (next.activeStageId === rawEvent.stageId) {
        next.activeStageId = null;
      }
      recordSerial(
        next,
        timestampMs,
        rawEvent.serialLine ||
          (rawEvent.kernelMarker
            ? `${rawEvent.kernelMarker} (${rawEvent.stageId})`
            : `stage.done: ${rawEvent.stageId}`)
      );
      break;
    }

    case "stage_skipped": {
      if (!rawEvent.stageId) break;
      upsertStage(next, rawEvent.stageId, {
        status: "skipped",
        origin,
        completedAtMs: timestampMs,
        detail: rawEvent.detail || "Optional stage unavailable; skipped safely.",
      });
      if (next.activeStageId === rawEvent.stageId) {
        next.activeStageId = null;
      }
      recordSerial(next, timestampMs, rawEvent.serialLine || `stage.skip: ${rawEvent.stageId}`);
      break;
    }

    case "stage_failed": {
      if (!rawEvent.stageId) break;
      upsertStage(next, rawEvent.stageId, {
        status: "failed",
        origin,
        completedAtMs: timestampMs,
        code: rawEvent.code || "ERR_STAGE_FAILED",
        detail: rawEvent.detail || "Stage reported failure.",
      });
      if (rawEvent.fatal !== false) {
        next.phase = "failed";
        next.progress = { mode: "indeterminate", completed: 0, total: 0, unit: "" };
        next.failure = {
          code: rawEvent.code || "MALRYNTH_M0_BOOT_FAIL",
          stageId: rawEvent.stageId,
          detail: rawEvent.detail || "Critical startup stage failed.",
          evidence: rawEvent.evidence || [],
          timestampMs,
        };
        recordSerial(next, timestampMs, `FATAL: stage ${rawEvent.stageId} failed (${next.failure.code})`);
        recordSerial(next, timestampMs, "MALRYNTH_M0_BOOT_FAIL");
      } else {
        next.warnings.push({
          code: rawEvent.code || "WARN_OPTIONAL_STAGE",
          stageId: rawEvent.stageId,
          detail: rawEvent.detail || "Non-fatal stage error.",
          timestampMs,
        });
        recordSerial(next, timestampMs, `WARN: non-fatal stage error in ${rawEvent.stageId}`);
      }
      break;
    }

    case "warning_issued": {
      const code = rawEvent.code || "WARN_BOOT";
      const dup = next.warnings.some((w) => w.code === code && w.detail === rawEvent.detail);
      if (dup) {
        next.stats.duplicateEventsIgnored += 1;
        break;
      }
      next.warnings.push({
        code,
        stageId: rawEvent.stageId || next.activeStageId,
        detail: rawEvent.detail || "Recoverable warning issued.",
        timestampMs,
      });
      recordSerial(next, timestampMs, rawEvent.serialLine || `WARN [${code}]: ${rawEvent.detail || ""}`);
      break;
    }

    case "recovery_requested": {
      next.phase = "recovery";
      next.recovery = {
        requested: true,
        reason: rawEvent.reason || "User or boot policy requested offline recovery preview.",
      };
      next.progress = { mode: "indeterminate", completed: 0, total: 0, unit: "" };
      recordSerial(next, timestampMs, `recovery.enter: ${next.recovery.reason}`);
      break;
    }

    case "handoff_ready": {
      // Zero artificial delay: immediately transition to ready regardless of animation state.
      const animDurationMs = options.activeAnimationDurationMs ?? 680;
      next.phase = "ready";
      next.handoffTarget = rawEvent.target || "kernel_m1d_idle";
      next.handoffHoldMs = 0;
      next.animationInterruptedOnReady = timestampMs < animDurationMs;
      next.activeStageId = null;
      recordSerial(
        next,
        timestampMs,
        rawEvent.serialLine || `MALRYNTH_M0_BOOT_OK (handoff -> ${next.handoffTarget}, hold=0ms)`
      );
      break;
    }

    case "progress_updated": {
      const p = rawEvent.progress;
      if (
        p &&
        Number.isFinite(p.total) &&
        p.total > 0 &&
        Number.isFinite(p.completed) &&
        p.completed >= 0 &&
        p.completed <= p.total
      ) {
        next.progress = {
          mode: "determinate",
          completed: p.completed,
          total: p.total,
          unit: String(p.unit || "items"),
        };
      } else {
        next.anomalies.push({
          kind: "invalid_determinate_progress",
          detail: "Rejected invalid progress payload; keeping indeterminate mode.",
        });
        next.progress = { mode: "indeterminate", completed: 0, total: 0, unit: "" };
      }
      break;
    }

    case "progress_unavailable": {
      next.progress = { mode: "indeterminate", completed: 0, total: 0, unit: "" };
      break;
    }

    default:
      break;
  }

  return next;
}

/**
 * Replays an ordered array of events up to an optional elapsed time cutoff (deterministic).
 */
export function replayBootEvents(events, { upToMs = Infinity, initialMetadata = {}, options = {} } = {}) {
  let state = createInitialBootState(initialMetadata);
  for (const event of events) {
    const ts = Number.isFinite(event?.timestampMs) ? event.timestampMs : 0;
    if (ts > upToMs) break;
    state = applyBootEvent(state, event, options);
  }
  return state;
}
