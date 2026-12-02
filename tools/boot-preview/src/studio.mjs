/**
 * Malrynth Boot & Recovery Preview Studio Controller.
 *
 * Manages deterministic scenario playback, URL query configuration for reproducible
 * automated screenshot/GIF capture, keyboard accessibility, and live event injection.
 */

import {
  ANIMATION_DIRECTIONS,
  DISPLAY_MODES,
  MOTION_MODES,
  MOTION_TOKENS,
  RECOMMENDED_DIRECTION,
  resolveThemeTokens,
} from "./tokens.mjs";
import { RESOLUTION_PRESETS, TEXT_SCALE_PRESETS, computeLayoutMetrics } from "./layout.mjs";
import { applyBootEvent, replayBootEvents } from "./event_contract.mjs";
import { RECOVERY_ACTIONS, SCENARIOS, SCENARIO_ORDER } from "./scenarios.mjs";
import { createTranslator } from "./i18n.mjs";
import {
  applyMotionFrameToDom,
  computeMotionFrame,
  renderDisplayViewport,
} from "./renderer.mjs";

async function loadLocales() {
  const [enRes, bgRes] = await Promise.all([
    fetch("./locales/en.json"),
    fetch("./locales/bg.json"),
  ]);
  const [en, bg] = await Promise.all([enRes.json(), bgRes.json()]);
  return { en, bg };
}

function parseQueryConfig() {
  const params = new URLSearchParams(window.location.search);
  const scenario = SCENARIOS[params.get("scenario")] ? params.get("scenario") : "B_normal_boot";
  const direction = ANIMATION_DIRECTIONS.includes(params.get("dir"))
    ? params.get("dir")
    : RECOMMENDED_DIRECTION;
  const displayMode = DISPLAY_MODES.includes(params.get("mode"))
    ? params.get("mode")
    : SCENARIOS[scenario].recommendedMode || "standard";
  const theme = params.get("theme") === "high_contrast" ? "high_contrast" : "dark_graphite";
  const motionMode = MOTION_MODES.includes(params.get("motion"))
    ? params.get("motion")
    : SCENARIOS[scenario].recommendedMotion || "normal";
  const resolutionId = RESOLUTION_PRESETS.some((r) => r.id === params.get("res"))
    ? params.get("res")
    : "1280x720";
  const textScale = TEXT_SCALE_PRESETS.includes(Number(params.get("scale")))
    ? Number(params.get("scale"))
    : 1.0;
  const locale = params.get("lang") === "bg" ? "bg" : "en";
  const speed = [0.35, 1, 2.5].includes(Number(params.get("speed"))) ? Number(params.get("speed")) : 1;
  const hideChrome = params.get("chrome") === "0";
  const captureMode = params.get("capture") === "1";
  const frozenTimeMs = params.has("t") ? Math.max(0, Number(params.get("t")) || 0) : null;
  const expandDetails = params.get("details") === "1";

  return {
    scenario,
    direction,
    displayMode,
    theme,
    motionMode,
    resolutionId,
    textScale,
    locale,
    speed,
    hideChrome,
    captureMode,
    frozenTimeMs,
    expandDetails,
  };
}

function getResolution(id) {
  return RESOLUTION_PRESETS.find((r) => r.id === id) || RESOLUTION_PRESETS[3];
}

async function main() {
  const catalogs = await loadLocales();
  const initial = parseQueryConfig();
  const translator = createTranslator(catalogs, initial.locale);
  const { t } = translator;

  const config = {
    scenarioId: initial.scenario,
    direction: initial.direction,
    displayMode: initial.displayMode,
    theme: initial.theme,
    motionMode: initial.motionMode,
    resolutionId: initial.resolutionId,
    textScale: initial.textScale,
    locale: initial.locale,
    speed: initial.speed,
    hideChrome: initial.hideChrome,
    captureMode: initial.captureMode,
  };

  const uiState = {
    paused: initial.frozenTimeMs !== null,
    elapsedMs: initial.frozenTimeMs ?? 0,
    lastFramePerfMs: performance.now(),
    injectedEvents: [],
    panicDetailsExpanded: initial.expandDetails ? true : undefined,
    errorDetailsExpanded: initial.expandDetails ? true : undefined,
    selectedRecoveryAction: "continue_startup",
    pendingConfirmActionId: null,
    recoveryOutcome: null,
    integrityProgress: null,
    integrityTimerId: null,
    lastRenderSignature: "",
  };

  const els = {
    shell: document.getElementById("studio-shell"),
    stageFrame: document.getElementById("stage-frame"),
    viewport: document.getElementById("display-viewport"),
    main: document.getElementById("display-stage"),
    ctrlScenario: document.getElementById("ctrl-scenario"),
    ctrlSpeed: document.getElementById("ctrl-speed"),
    ctrlDirection: document.getElementById("ctrl-direction"),
    ctrlMode: document.getElementById("ctrl-mode"),
    ctrlTheme: document.getElementById("ctrl-theme"),
    ctrlMotion: document.getElementById("ctrl-motion"),
    ctrlResolution: document.getElementById("ctrl-resolution"),
    ctrlTextScale: document.getElementById("ctrl-text-scale"),
    ctrlLanguage: document.getElementById("ctrl-language"),
    btnReplay: document.getElementById("btn-replay"),
    btnPause: document.getElementById("btn-pause"),
    btnInjectWarning: document.getElementById("btn-inject-warning"),
    btnInjectFatal: document.getElementById("btn-inject-fatal"),
    btnInjectUnsupported: document.getElementById("btn-inject-unsupported"),
    btnInjectPanic: document.getElementById("btn-inject-panic"),
    btnOpenRecovery: document.getElementById("btn-open-recovery"),
    btnToggleDiag: document.getElementById("btn-toggle-diag"),
    btnCleanView: document.getElementById("btn-clean-view"),
    btnShowChrome: document.getElementById("btn-show-chrome"),
    telemetryDl: document.getElementById("telemetry-dl"),
  };

  function populateSelect(selectEl, items, currentVal) {
    selectEl.innerHTML = items
      .map((item) => `<option value="${item.value}">${item.label}</option>`)
      .join("");
    selectEl.value = String(currentVal);
  }

  function syncStudioStrings() {
    document.documentElement.lang = config.locale;
    document.getElementById("skip-link").textContent = t("studio.skipToDisplay");
    document.getElementById("studio-title").textContent = t("studio.title");
    document.getElementById("studio-subtitle").textContent = t("studio.subtitle");
    document.getElementById("studio-notice").textContent = t("studio.controlsNotice");
    document.getElementById("legend-scenario").textContent = t("studio.groupScenario");
    document.getElementById("legend-visual").textContent = t("studio.groupVisual");
    document.getElementById("legend-display").textContent = t("studio.groupDisplay");
    document.getElementById("legend-inject").textContent = t("studio.groupInject");
    document.getElementById("label-scenario").textContent = t("studio.labelScenario");
    document.getElementById("label-speed").textContent = t("studio.labelSpeed");
    document.getElementById("label-direction").textContent = t("studio.labelDirection");
    document.getElementById("label-mode").textContent = t("studio.labelMode");
    document.getElementById("label-theme").textContent = t("studio.labelTheme");
    document.getElementById("label-motion").textContent = t("studio.labelMotion");
    document.getElementById("label-resolution").textContent = t("studio.labelResolution");
    document.getElementById("label-text-scale").textContent = t("studio.labelTextScale");
    document.getElementById("label-language").textContent = t("studio.labelLanguage");
    document.getElementById("telemetry-heading").textContent = t("studio.telemetryHeading");

    els.btnReplay.textContent = t("studio.btnReplay");
    els.btnPause.textContent = uiState.paused ? t("studio.btnResume") : t("studio.btnPause");
    els.btnInjectWarning.textContent = t("studio.btnInjectWarning");
    els.btnInjectFatal.textContent = t("studio.btnInjectFatal");
    els.btnInjectUnsupported.textContent = t("studio.btnInjectUnsupported");
    els.btnInjectPanic.textContent = t("studio.btnInjectPanic");
    els.btnOpenRecovery.textContent = t("studio.btnOpenRecovery");
    els.btnToggleDiag.textContent = t("studio.btnToggleDiag");
    els.btnCleanView.textContent = t("studio.btnCleanView");
    els.btnShowChrome.textContent = t("studio.btnShowChrome");

    populateSelect(
      els.ctrlScenario,
      SCENARIO_ORDER.map((id) => ({ value: id, label: t(`scenarios.${id}`) })),
      config.scenarioId
    );
    populateSelect(
      els.ctrlSpeed,
      ["0.35", "1", "2.5"].map((s) => ({ value: s, label: t(`speeds.${s}`) })),
      config.speed
    );
    populateSelect(
      els.ctrlDirection,
      ANIMATION_DIRECTIONS.map((d) => ({ value: d, label: t(`directions.${d}`) })),
      config.direction
    );
    populateSelect(
      els.ctrlMode,
      DISPLAY_MODES.map((m) => ({ value: m, label: t(`modes.${m}`) })),
      config.displayMode
    );
    populateSelect(
      els.ctrlTheme,
      [
        { value: "dark_graphite", label: t("themes.dark_graphite") },
        { value: "high_contrast", label: t("themes.high_contrast") },
      ],
      config.theme
    );
    populateSelect(
      els.ctrlMotion,
      MOTION_MODES.map((m) => ({ value: m, label: t(`motion.${m}`) })),
      config.motionMode
    );
    populateSelect(
      els.ctrlResolution,
      RESOLUTION_PRESETS.map((r) => ({ value: r.id, label: r.label })),
      config.resolutionId
    );
    populateSelect(
      els.ctrlTextScale,
      TEXT_SCALE_PRESETS.map((s) => ({ value: String(s), label: `${Math.round(s * 100)}%` })),
      config.textScale
    );
    populateSelect(
      els.ctrlLanguage,
      [
        { value: "en", label: "English (EN)" },
        { value: "bg", label: "Български (BG)" },
      ],
      config.locale
    );
  }

  function fitStageToWindow() {
    const res = getResolution(config.resolutionId);
    if (config.hideChrome) {
      els.shell.classList.add("chrome-hidden");
      els.btnShowChrome.hidden = Boolean(config.captureMode);
      const availW = window.innerWidth;
      const availH = window.innerHeight;
      const scale = Math.min(1, availW / res.width, availH / res.height);
      els.stageFrame.style.transform = scale < 0.999 ? `scale(${scale.toFixed(4)})` : "none";
      return;
    }

    els.shell.classList.remove("chrome-hidden");
    els.btnShowChrome.hidden = true;
    const rect = els.main.getBoundingClientRect();
    const availW = Math.max(240, rect.width - 40);
    const availH = Math.max(240, rect.height - 40);
    const scale = Math.min(1, availW / res.width, availH / res.height);
    els.stageFrame.style.transform = `scale(${scale.toFixed(4)})`;
  }

  function computeCurrentState() {
    const scenario = SCENARIOS[config.scenarioId];
    const scaledCutoffMs = uiState.elapsedMs / config.speed;
    const res = getResolution(config.resolutionId);
    const animDur =
      config.direction === "precision_assembly"
        ? MOTION_TOKENS.directionAAssemblyMs
        : MOTION_TOKENS.directionBSatinMs;

    let state = replayBootEvents(scenario.events, {
      upToMs: scaledCutoffMs,
      initialMetadata: {
        framebufferResolution: `${res.width}x${res.height}`,
        timingReliable: config.motionMode !== "static",
      },
      options: { activeAnimationDurationMs: animDur },
    });

    for (const extra of uiState.injectedEvents) {
      state = applyBootEvent(state, extra, { activeAnimationDurationMs: animDur });
    }
    return state;
  }

  function updateTelemetry(state) {
    const rows = [
      [t("studio.telemetryPhase"), t(`phases.${state.phase}`)],
      [t("studio.telemetryElapsed"), `${Math.round(uiState.elapsedMs)} ms`],
      [t("studio.telemetryEvents"), String(state.stats.acceptedEvents)],
      [t("studio.telemetryHandoff"), `${state.handoffHoldMs} ms`],
      [t("studio.telemetryOrigin"), state.hasSimulatedEvents ? "M1D + SIM" : "M1D VERIFIED"],
    ];
    els.telemetryDl.innerHTML = rows.map(([k, v]) => `<dt>${k}</dt><dd>${v}</dd>`).join("");
  }

  function renderIfChanged(force = false) {
    const state = computeCurrentState();
    const res = getResolution(config.resolutionId);
    const layout = computeLayoutMetrics({
      width: res.width,
      height: res.height,
      textScale: config.textScale,
      displayMode: config.displayMode,
    });
    const tokens = resolveThemeTokens(config.theme, config.displayMode);

    const signature = JSON.stringify({
      phase: state.phase,
      diag: state.diagnosticMode,
      rend: state.rendererAvailable,
      stages: state.stages.map((s) => `${s.id}:${s.status}`),
      warns: state.warnings.length,
      prog: state.progress,
      config,
      panicExp: uiState.panicDetailsExpanded,
      errExp: uiState.errorDetailsExpanded,
      recSel: uiState.selectedRecoveryAction,
      recConf: uiState.pendingConfirmActionId,
      recOut: uiState.recoveryOutcome,
      recInt: uiState.integrityProgress,
    });

    if (force || signature !== uiState.lastRenderSignature) {
      uiState.lastRenderSignature = signature;
      renderDisplayViewport(els.viewport, { state, config, layout, tokens, translator, uiState });
      fitStageToWindow();
    }

    const motionFrame = computeMotionFrame({
      direction: config.direction,
      motionMode: config.motionMode,
      phase: state.phase,
      elapsedMs: uiState.elapsedMs,
      timingReliable: state.timingReliable,
    });
    applyMotionFrameToDom(els.viewport, motionFrame);
    updateTelemetry(state);
  }

  function resetScenario(scenarioId, applyScenarioDefaults = true) {
    if (uiState.integrityTimerId) {
      clearInterval(uiState.integrityTimerId);
      uiState.integrityTimerId = null;
    }
    config.scenarioId = scenarioId;
    if (applyScenarioDefaults) {
      const sc = SCENARIOS[scenarioId];
      if (sc.recommendedMode) config.displayMode = sc.recommendedMode;
      if (sc.recommendedMotion) config.motionMode = sc.recommendedMotion;
    }
    uiState.elapsedMs = 0;
    uiState.paused = false;
    uiState.lastFramePerfMs = performance.now();
    uiState.injectedEvents = [];
    uiState.pendingConfirmActionId = null;
    uiState.recoveryOutcome = null;
    uiState.integrityProgress = null;
    syncStudioStrings();
    renderIfChanged(true);
  }

  function injectRuntimeEvent(event) {
    const seq = 900 + uiState.injectedEvents.length;
    uiState.injectedEvents.push({
      schemaVersion: 1,
      seq,
      timestampMs: Math.round(uiState.elapsedMs),
      ...event,
    });
    renderIfChanged(true);
  }

  // Event wiring for studio controls.
  els.ctrlScenario.addEventListener("change", (e) => resetScenario(e.target.value, true));
  els.ctrlSpeed.addEventListener("change", (e) => {
    config.speed = Number(e.target.value);
    renderIfChanged(true);
  });
  els.ctrlDirection.addEventListener("change", (e) => {
    config.direction = e.target.value;
    uiState.elapsedMs = 0;
    uiState.lastFramePerfMs = performance.now();
    renderIfChanged(true);
  });
  els.ctrlMode.addEventListener("change", (e) => {
    config.displayMode = e.target.value;
    renderIfChanged(true);
  });
  els.ctrlTheme.addEventListener("change", (e) => {
    config.theme = e.target.value;
    renderIfChanged(true);
  });
  els.ctrlMotion.addEventListener("change", (e) => {
    config.motionMode = e.target.value;
    renderIfChanged(true);
  });
  els.ctrlResolution.addEventListener("change", (e) => {
    config.resolutionId = e.target.value;
    renderIfChanged(true);
  });
  els.ctrlTextScale.addEventListener("change", (e) => {
    config.textScale = Number(e.target.value);
    renderIfChanged(true);
  });
  els.ctrlLanguage.addEventListener("change", (e) => {
    config.locale = e.target.value;
    translator.setLocale(config.locale);
    syncStudioStrings();
    renderIfChanged(true);
  });

  els.btnReplay.addEventListener("click", () => resetScenario(config.scenarioId, false));
  els.btnPause.addEventListener("click", () => {
    uiState.paused = !uiState.paused;
    uiState.lastFramePerfMs = performance.now();
    syncStudioStrings();
    renderIfChanged(true);
  });

  els.btnInjectWarning.addEventListener("click", () => {
    injectRuntimeEvent({
      type: "warning_issued",
      origin: "simulated_future",
      code: "WARN_INJECTED_PERIPHERAL",
      detail: "Injected simulated warning: optional peripheral unavailable; startup continues safely.",
    });
  });

  els.btnInjectFatal.addEventListener("click", () => {
    injectRuntimeEvent({
      type: "fatal_failure",
      origin: "kernel_verified",
      code: "MALRYNTH_M0_BOOT_FAIL",
      stageId: "initializing_memory",
      detail: "Injected fatal failure: critical kernel boot invariant violated.",
      evidence: ["Injected via preview studio", "Terminal marker: MALRYNTH_M0_BOOT_FAIL"],
    });
  });

  els.btnInjectUnsupported.addEventListener("click", () => {
    injectRuntimeEvent({
      type: "unsupported_hardware",
      origin: "kernel_verified",
      code: "ERR_HW_NO_NX_BIT",
      requirement: "x86-64 Execute Disable (CPUID.80000001H:EDX.NX = 1)",
      detail: "Injected unsupported hardware refusal: processor lacks mandatory NX page-table enforcement.",
      evidence: ["ADR-0007 mandatory W^X invariant", "Terminal marker: MALRYNTH_M0_BOOT_FAIL"],
    });
  });

  els.btnInjectPanic.addEventListener("click", () => {
    injectRuntimeEvent({
      type: "kernel_panic",
      origin: "kernel_verified",
      code: "EXC_0E_PAGE_FAULT",
      category: "Kernel Page Fault (#PF · Injected Preview)",
      reference: "MLR-PF-INJECTED",
      detail: "Injected simulated kernel exception to inspect Malrynth panic presentation.",
      exception: {
        vector: "0x0E (#PF)",
        errorCode: "0x0000000000000003 (P=1, W=1, U=0)",
        faultAddress: "0xFFFF_FFFF_8001_2040",
        rip: "0xFFFF_FFFF_8000_4A18",
        rsp: "0xFFFF_E000_0001_3F40",
        cs: "0x0008",
        rflags: "0x0000000000010046",
        stack: "boot_stack (guarded, IST1 ready)",
        serialMirrored: true,
      },
    });
  });

  els.btnOpenRecovery.addEventListener("click", () => resetScenario("H_recovery_mode", true));
  els.btnToggleDiag.addEventListener("click", () => {
    config.displayMode = config.displayMode === "diagnostic" ? "standard" : "diagnostic";
    els.ctrlMode.value = config.displayMode;
    renderIfChanged(true);
  });

  els.btnCleanView.addEventListener("click", () => {
    config.hideChrome = true;
    fitStageToWindow();
  });
  els.btnShowChrome.addEventListener("click", () => {
    config.hideChrome = false;
    fitStageToWindow();
  });

  // Delegated interactive handlers inside the simulated display viewport.
  els.viewport.addEventListener("click", (e) => {
    const btn = e.target.closest("[data-action]");
    if (!btn) return;
    const action = btn.dataset.action;

    if (action === "toggle-panic-details") {
      const res = getResolution(config.resolutionId);
      const layout = computeLayoutMetrics({ width: res.width, height: res.height, textScale: config.textScale, displayMode: config.displayMode });
      const current = uiState.panicDetailsExpanded ?? layout.defaultExpandedPanicDetails;
      uiState.panicDetailsExpanded = !current;
      renderIfChanged(true);
    } else if (action === "toggle-error-details") {
      const res = getResolution(config.resolutionId);
      const layout = computeLayoutMetrics({ width: res.width, height: res.height, textScale: config.textScale, displayMode: config.displayMode });
      const current = uiState.errorDetailsExpanded ?? layout.tier !== "compact";
      uiState.errorDetailsExpanded = !current;
      renderIfChanged(true);
    } else if (action === "open-diagnostics") {
      config.displayMode = "diagnostic";
      els.ctrlMode.value = "diagnostic";
      renderIfChanged(true);
    } else if (action === "open-recovery-preview") {
      resetScenario("H_recovery_mode", true);
    } else if (action === "select-recovery") {
      const recId = btn.dataset.recoveryId;
      const meta = RECOVERY_ACTIONS.find((a) => a.id === recId);
      if (!meta) return;
      uiState.selectedRecoveryAction = recId;
      uiState.pendingConfirmActionId = null;

      if (meta.requiresConfirm) {
        uiState.pendingConfirmActionId = recId;
        renderIfChanged(true);
        return;
      }
      if (recId === "view_diagnostics") {
        config.displayMode = "diagnostic";
        els.ctrlMode.value = "diagnostic";
        uiState.injectedEvents.push({ schemaVersion: 1, seq: 999, timestampMs: 420, type: "boot_phase_changed", phase: "initializing" });
        renderIfChanged(true);
        return;
      }
      if (recId === "continue_startup") {
        resetScenario("B_normal_boot", true);
        return;
      }
      if (meta.demonstratesDeterminateProgress) {
        if (uiState.integrityTimerId) clearInterval(uiState.integrityTimerId);
        uiState.integrityProgress = 0;
        uiState.recoveryOutcome = null;
        renderIfChanged(true);
        uiState.integrityTimerId = setInterval(() => {
          uiState.integrityProgress = Math.min(64, (uiState.integrityProgress || 0) + 8);
          if (uiState.integrityProgress >= 64) {
            clearInterval(uiState.integrityTimerId);
            uiState.integrityTimerId = null;
            uiState.recoveryOutcome = t(`recovery.actions.${recId}.outcome`);
          }
          renderIfChanged(true);
        }, 120);
        return;
      }
      uiState.recoveryOutcome = t(`recovery.actions.${recId}.outcome`);
      renderIfChanged(true);
    } else if (action === "cancel-recovery-confirm") {
      uiState.pendingConfirmActionId = null;
      renderIfChanged(true);
    } else if (action === "confirm-recovery-action") {
      const recId = btn.dataset.recoveryId;
      uiState.pendingConfirmActionId = null;
      uiState.recoveryOutcome = t(`recovery.actions.${recId}.outcome`);
      renderIfChanged(true);
    }
  });

  window.addEventListener("resize", fitStageToWindow);

  // Keyboard shortcut inside preview studio (F2 toggles diagnostic mode).
  window.addEventListener("keydown", (e) => {
    if (e.key === "F2") {
      e.preventDefault();
      config.displayMode = config.displayMode === "diagnostic" ? "standard" : "diagnostic";
      els.ctrlMode.value = config.displayMode;
      renderIfChanged(true);
    }
  });

  // Expose deterministic inspection hook for automated evidence capture & QA scripts.
  window.__MALRYNTH_PREVIEW__ = {
    getSnapshot() {
      const state = computeCurrentState();
      return {
        config: { ...config },
        elapsedMs: uiState.elapsedMs,
        phase: state.phase,
        acceptedEvents: state.stats.acceptedEvents,
        handoffHoldMs: state.handoffHoldMs,
        domNodesInViewport: els.viewport.querySelectorAll("*").length,
      };
    },
    seekMs(ms) {
      uiState.paused = true;
      uiState.elapsedMs = Math.max(0, Number(ms) || 0);
      renderIfChanged(true);
    },
  };

  syncStudioStrings();
  fitStageToWindow();
  renderIfChanged(true);

  function tick(nowPerfMs) {
    if (!uiState.paused) {
      const dt = Math.max(0, Math.min(100, nowPerfMs - uiState.lastFramePerfMs));
      uiState.elapsedMs += dt;
    }
    uiState.lastFramePerfMs = nowPerfMs;
    renderIfChanged(false);
    requestAnimationFrame(tick);
  }
  requestAnimationFrame(tick);
}

main().catch((err) => {
  const viewport = document.getElementById("display-viewport");
  if (viewport) {
    viewport.innerHTML = `<pre style="padding:24px;color:#DC8282;">Preview initialization failed: ${String(err)}</pre>`;
  }
});
