import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import {
  SCHEMA_VERSION,
  applyBootEvent,
  createInitialBootState,
  isTerminalPhase,
  replayBootEvents,
} from "../../tools/boot-preview/src/event_contract.mjs";
import { SCENARIOS, SCENARIO_ORDER, RECOVERY_ACTIONS } from "../../tools/boot-preview/src/scenarios.mjs";
import { RESOLUTION_PRESETS, TEXT_SCALE_PRESETS, computeLayoutMetrics } from "../../tools/boot-preview/src/layout.mjs";
import { THEMES, contrastRatio, MOTION_TOKENS } from "../../tools/boot-preview/src/tokens.mjs";
import { createTranslator, flattenKeys } from "../../tools/boot-preview/src/i18n.mjs";
import { computeMotionFrame } from "../../tools/boot-preview/src/renderer.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const PREVIEW_ROOT = path.resolve(__dirname, "../../tools/boot-preview");

test("valid boot state transitions reach ready with zero artificial hold", () => {
  const finalState = replayBootEvents(SCENARIOS.B_normal_boot.events);
  assert.equal(finalState.phase, "ready");
  assert.equal(finalState.handoffHoldMs, 0);
  assert.equal(finalState.handoffTarget, "simulated_desktop_session");
  assert.equal(finalState.hasSimulatedEvents, true);
  assert.equal(finalState.stages.length, 8);
  assert.ok(finalState.stages.every((s) => s.status === "completed"));
});

test("Scenario A fast boot interrupts animation immediately with 0 ms hold", () => {
  const state = replayBootEvents(SCENARIOS.A_fast_boot.events, {
    options: { activeAnimationDurationMs: MOTION_TOKENS.directionBSatinMs },
  });
  assert.equal(state.phase, "ready");
  assert.equal(state.handoffHoldMs, 0);
  assert.equal(state.animationInterruptedOnReady, true);
  assert.equal(state.hasSimulatedEvents, false);
});

test("duplicate events are ignored idempotently and tracked in stats", () => {
  let state = createInitialBootState();
  const ev = { schemaVersion: SCHEMA_VERSION, seq: 1, timestampMs: 10, type: "stage_started", stageId: "preparing_startup" };
  state = applyBootEvent(state, ev);
  state = applyBootEvent(state, ev);
  assert.equal(state.stats.acceptedEvents, 1);
  assert.equal(state.stats.duplicateEventsIgnored, 1);
  assert.equal(state.stages.length, 1);
});

test("unexpected event ordering records anomaly while preserving forward progress", () => {
  let state = createInitialBootState();
  state = applyBootEvent(state, {
    schemaVersion: SCHEMA_VERSION,
    seq: 5,
    timestampMs: 200,
    type: "stage_completed",
    stageId: "initializing_memory",
  });
  state = applyBootEvent(state, {
    schemaVersion: SCHEMA_VERSION,
    seq: 2,
    timestampMs: 100,
    type: "stage_started",
    stageId: "preparing_startup",
  });
  assert.equal(state.stages.find((s) => s.id === "initializing_memory")?.status, "completed");
  assert.ok(state.stats.outOfOrderNotices >= 2);
  assert.ok(state.anomalies.some((a) => a.kind === "completed_without_start"));
  assert.ok(state.anomalies.some((a) => a.kind === "out_of_order_seq"));
});

test("unknown event types and unsupported schema versions are safely ignored", () => {
  let state = createInitialBootState();
  state = applyBootEvent(state, { schemaVersion: 99, seq: 1, type: "stage_started", stageId: "x" });
  state = applyBootEvent(state, { schemaVersion: 1, seq: 2, type: "totally_unknown_event" });
  state = applyBootEvent(state, null);
  assert.equal(state.phase, "firmware_handoff");
  assert.equal(state.stats.unknownEventsIgnored, 3);
  assert.equal(state.anomalies.length, 3);
});

test("fatal failure overrides prior ready state and latches terminal phase", () => {
  let state = replayBootEvents(SCENARIOS.A_fast_boot.events);
  assert.equal(state.phase, "ready");
  state = applyBootEvent(state, {
    schemaVersion: 1,
    seq: 99,
    timestampMs: 150,
    type: "fatal_failure",
    code: "MALRYNTH_M0_BOOT_FAIL",
    detail: "Late invariant failure",
  });
  assert.equal(state.phase, "failed");
  assert.equal(isTerminalPhase(state.phase), true);

  // Subsequent handoff_ready must be rejected once terminal.
  state = applyBootEvent(state, {
    schemaVersion: 1,
    seq: 100,
    timestampMs: 200,
    type: "handoff_ready",
    target: "kernel_m1d_idle",
  });
  assert.equal(state.phase, "failed");
  assert.ok(state.anomalies.some((a) => a.kind === "ignored_after_terminal"));
});

test("kernel panic has highest precedence and preserves primary record on nested panic", () => {
  let state = replayBootEvents(SCENARIOS.F_fatal_boot_failure.events);
  assert.equal(state.phase, "failed");
  state = applyBootEvent(state, {
    schemaVersion: 1,
    seq: 50,
    timestampMs: 850,
    type: "kernel_panic",
    code: "EXC_08_DOUBLE_FAULT",
    category: "Double Fault (#DF)",
  });
  assert.equal(state.phase, "panicked");
  assert.equal(state.panic.nestedCount, 0);

  state = applyBootEvent(state, {
    schemaVersion: 1,
    seq: 51,
    timestampMs: 860,
    type: "kernel_panic",
    code: "EXC_NESTED",
    category: "Nested fault",
  });
  assert.equal(state.panic.code, "EXC_08_DOUBLE_FAULT");
  assert.equal(state.panic.nestedCount, 1);
});

test("determinate progress only accepted when total > 0 and 0 <= completed <= total", () => {
  let state = createInitialBootState();
  state = applyBootEvent(state, {
    schemaVersion: 1,
    seq: 1,
    type: "progress_updated",
    progress: { completed: 16, total: 64, unit: "blocks" },
  });
  assert.equal(state.progress.mode, "determinate");
  assert.equal(state.progress.completed, 16);

  // Reject bogus over-100% progress.
  state = applyBootEvent(state, {
    schemaVersion: 1,
    seq: 2,
    type: "progress_updated",
    progress: { completed: 99, total: 64, unit: "blocks" },
  });
  assert.equal(state.progress.mode, "indeterminate");
  assert.ok(state.anomalies.some((a) => a.kind === "invalid_determinate_progress"));
});

test("Scenario J renderer unavailable completes boot via serial without graphics", () => {
  const state = replayBootEvents(SCENARIOS.J_renderer_unavailable.events);
  assert.equal(state.rendererAvailable, false);
  assert.equal(state.phase, "ready");
  assert.ok(state.serialLog.some((line) => line.includes("MALRYNTH_M0_BOOT_OK")));
});

test("reduced-motion and static fallback eliminate geometric displacement", () => {
  const reducedA = computeMotionFrame({
    direction: "precision_assembly",
    motionMode: "reduced",
    phase: "initializing",
    elapsedMs: 120,
  });
  for (const part of Object.values(reducedA.parts)) {
    assert.equal(part.tx, 0);
    assert.equal(part.ty, 0);
  }

  const staticFallback = computeMotionFrame({
    direction: "satin_reveal",
    motionMode: "normal",
    phase: "initializing",
    elapsedMs: 250,
    timingReliable: false,
  });
  assert.equal(staticFallback.rootOpacity, 1);
  assert.equal(staticFallback.sheenOpacity, 0);
});

test("all 10 scenarios replay deterministically with identical snapshots", () => {
  assert.equal(SCENARIO_ORDER.length, 10);
  for (const id of SCENARIO_ORDER) {
    const first = replayBootEvents(SCENARIOS[id].events);
    const second = replayBootEvents(SCENARIOS[id].events);
    assert.deepEqual(
      { phase: first.phase, stages: first.stages, warnings: first.warnings, stats: first.stats },
      { phase: second.phase, stages: second.stages, warnings: second.warnings, stats: second.stats },
      `Scenario ${id} must replay deterministically`
    );
  }
});

test("recovery actions never mark destructive operations as default or unconfirmed", () => {
  assert.equal(RECOVERY_ACTIONS[0].id, "continue_startup");
  assert.equal(RECOVERY_ACTIONS[0].destructive, false);
  for (const action of RECOVERY_ACTIONS) {
    if (action.destructive) {
      assert.equal(action.requiresConfirm, true);
      assert.equal(action.status, "unavailable");
    }
  }
});

test("layout solver handles all 9 resolutions and text scales without overflow", () => {
  assert.equal(RESOLUTION_PRESETS.length, 9);
  for (const res of RESOLUTION_PRESETS) {
    for (const scale of TEXT_SCALE_PRESETS) {
      const m = computeLayoutMetrics({ width: res.width, height: res.height, textScale: scale });
      assert.equal(m.emblemAspectRatio, 1);
      assert.ok(m.maxContentWidthPx <= res.width - m.safeMarginPx * 2);
      assert.ok(m.emblemSizePx >= 64 && m.emblemSizePx <= 176);
      assert.ok(m.baseFontPx >= 12 && m.baseFontPx <= 34);
    }
  }
});

test("localization EN and BG have 100% key parity and Cyrillic coverage", () => {
  const en = JSON.parse(fs.readFileSync(path.join(PREVIEW_ROOT, "locales/en.json"), "utf8"));
  const bg = JSON.parse(fs.readFileSync(path.join(PREVIEW_ROOT, "locales/bg.json"), "utf8"));
  const enKeys = flattenKeys(en);
  const bgKeys = flattenKeys(bg);
  assert.deepEqual(bgKeys, enKeys);

  const trBg = createTranslator({ en, bg }, "bg");
  assert.match(trBg.t("panic.heading"), /[\u0400-\u04FF]/);
  assert.match(trBg.t("recovery.heading"), /[\u0400-\u04FF]/);
  assert.equal(trBg.t("nonexistent.key"), "[missing:nonexistent.key]");
});

test("WCAG 2.2 contrast ratios pass for all standard and high-contrast text tokens", () => {
  for (const [themeName, tokens] of Object.entries(THEMES)) {
    const minRatio = themeName === "high_contrast" ? 7.0 : 4.5;
    for (const fgKey of ["textPrimary", "textSecondary", "textMuted", "accentTitanium", "accentWarm", "statusOk", "statusWarn", "statusError"]) {
      const ratioCanvas = contrastRatio(tokens[fgKey], tokens.bgCanvas);
      const ratioSurface = contrastRatio(tokens[fgKey], tokens.bgSurface);
      assert.ok(
        ratioCanvas >= minRatio,
        `${themeName}.${fgKey} vs bgCanvas contrast ${ratioCanvas.toFixed(2)} < ${minRatio}`
      );
      assert.ok(
        ratioSurface >= minRatio,
        `${themeName}.${fgKey} vs bgSurface contrast ${ratioSurface.toFixed(2)} < ${minRatio}`
      );
    }
    assert.ok(contrastRatio(tokens.panicHeaderText, tokens.panicHeaderBg) >= 7.0);
  }
});
