/**
 * Malrynth Boot & Recovery Visual Renderer (Host Preview Backend).
 *
 * Strictly decoupled from state reduction: consumes only immutable state snapshots,
 * renderer-independent layout metrics, semantic tokens, and translator lookups.
 * All animation states are pure functions of monotonic elapsed time `elapsedMs`
 * for zero-drift playback and deterministic frame capture.
 */

import { MOTION_TOKENS } from "./tokens.mjs";
import { RECOVERY_ACTIONS } from "./scenarios.mjs";

function escapeHtml(text) {
  return String(text ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

function easeOutCubic(x) {
  const t = Math.max(0, Math.min(1, x));
  return 1 - (1 - t) ** 3;
}

function easeInOutSine(x) {
  const t = Math.max(0, Math.min(1, x));
  return -(Math.cos(Math.PI * t) - 1) / 2;
}

/**
 * Pure emblem markup builder.
 * Uses the exact geometry of provisional-argon-r0 (`assets/malrynth-emblem-provisional.svg`)
 * so Neon's future approved SVG drops cleanly into the same 128x128 viewBox contract.
 */
export function buildEmblemSvg({ sizePx, monochrome = false, compact = false, idPrefix = "ml" }) {
  if (compact) {
    return `
      <svg class="ml-emblem-svg ml-emblem-compact" xmlns="http://www.w3.org/2000/svg"
           viewBox="0 0 32 32" width="${sizePx}" height="${sizePx}" role="img" aria-label="Malrynth emblem (provisional)">
        <path d="M 8 2 L 24 2 L 30 8 L 30 24 L 24 30 L 8 30 L 2 24 L 2 8 Z"
              fill="${monochrome ? "none" : "#191D23"}" stroke="${monochrome ? "currentColor" : "#9AA5B4"}" stroke-width="${monochrome ? "2" : "1.5"}"/>
        <path d="M 8 23 L 8 9 L 12 9 L 16 14.5 L 20 9 L 24 9 L 24 23 L 20.5 23 L 20.5 14 L 16 19.5 L 11.5 14 L 11.5 23 Z"
              fill="${monochrome ? "currentColor" : "#ECEFF3"}"/>
        ${monochrome ? "" : '<polygon points="16,13.5 18,16 16,19.5 14,16" fill="#D2B484"/>'}
      </svg>
    `;
  }

  if (monochrome) {
    return `
      <svg class="ml-emblem-svg ml-emblem-mono" xmlns="http://www.w3.org/2000/svg"
           viewBox="0 0 128 128" width="${sizePx}" height="${sizePx}" role="img" aria-label="Malrynth monochrome emblem (provisional)">
        <g data-part="bezel">
          <path d="M 32 8 L 96 8 L 120 32 L 120 96 L 96 120 L 32 120 L 8 96 L 8 32 Z"
                fill="none" stroke="currentColor" stroke-width="4"/>
        </g>
        <g data-part="left-pillar"><polygon points="32,34 45,34 45,94 32,94" fill="currentColor"/></g>
        <g data-part="left-diag"><polygon points="45,34 64,59 64,74 45,50" fill="currentColor"/></g>
        <g data-part="right-diag"><polygon points="83,34 83,50 64,74 64,59" fill="currentColor"/></g>
        <g data-part="right-pillar"><polygon points="83,34 96,34 96,94 83,94" fill="currentColor"/></g>
        <g data-part="apex"><polygon points="64,53 71,62 64,74 57,62" fill="currentColor"/></g>
      </svg>
    `;
  }

  return `
    <svg class="ml-emblem-svg" xmlns="http://www.w3.org/2000/svg"
         viewBox="0 0 128 128" width="${sizePx}" height="${sizePx}" role="img" aria-label="Malrynth emblem (provisional)">
      <defs>
        <linearGradient id="${idPrefix}-chassis" x1="16%" y1="10%" x2="86%" y2="92%">
          <stop offset="0%" stop-color="#272C34"/>
          <stop offset="52%" stop-color="#191D23"/>
          <stop offset="100%" stop-color="#12151A"/>
        </linearGradient>
        <linearGradient id="${idPrefix}-bezel" x1="12%" y1="8%" x2="88%" y2="92%">
          <stop offset="0%" stop-color="#9AA5B4"/>
          <stop offset="45%" stop-color="#4B5360"/>
          <stop offset="100%" stop-color="#6F7A88"/>
        </linearGradient>
        <linearGradient id="${idPrefix}-ti-light" x1="15%" y1="0%" x2="85%" y2="100%">
          <stop offset="0%" stop-color="#E8ECF1"/>
          <stop offset="48%" stop-color="#B6BFC9"/>
          <stop offset="100%" stop-color="#76808E"/>
        </linearGradient>
        <linearGradient id="${idPrefix}-ti-mid" x1="0%" y1="0%" x2="100%" y2="100%">
          <stop offset="0%" stop-color="#CBD3DD"/>
          <stop offset="55%" stop-color="#909AA8"/>
          <stop offset="100%" stop-color="#606976"/>
        </linearGradient>
        <linearGradient id="${idPrefix}-keystone" x1="20%" y1="0%" x2="80%" y2="100%">
          <stop offset="0%" stop-color="#E2CCA4"/>
          <stop offset="55%" stop-color="#C2A679"/>
          <stop offset="100%" stop-color="#8B7552"/>
        </linearGradient>
        <linearGradient id="${idPrefix}-sheen" x1="0%" y1="0%" x2="100%" y2="100%">
          <stop offset="0%" stop-color="#FFFFFF" stop-opacity="0"/>
          <stop offset="42%" stop-color="#F2F5F9" stop-opacity="0.24"/>
          <stop offset="52%" stop-color="#FFFFFF" stop-opacity="0.34"/>
          <stop offset="62%" stop-color="#F2F5F9" stop-opacity="0.16"/>
          <stop offset="100%" stop-color="#FFFFFF" stop-opacity="0"/>
        </linearGradient>
        <clipPath id="${idPrefix}-octagon-clip">
          <path d="M 32 8 L 96 8 L 120 32 L 120 96 L 96 120 L 32 120 L 8 96 L 8 32 Z"/>
        </clipPath>
      </defs>
      <g data-part="emblem-root">
        <g data-part="bezel">
          <path d="M 32 8 L 96 8 L 120 32 L 120 96 L 96 120 L 32 120 L 8 96 L 8 32 Z"
                fill="url(#${idPrefix}-chassis)" stroke="url(#${idPrefix}-bezel)" stroke-width="1.5"/>
          <path d="M 37 16 L 91 16 L 112 37 L 112 91 L 91 112 L 37 112 L 16 91 L 16 37 Z"
                fill="#0F1216" stroke="#2B313B" stroke-width="1"/>
          <line x1="20" y1="64" x2="25" y2="64" stroke="#424A58" stroke-width="1.25"/>
          <line x1="103" y1="64" x2="108" y2="64" stroke="#424A58" stroke-width="1.25"/>
        </g>
        <g data-part="left-pillar"><polygon points="32,34 45,34 45,94 32,94" fill="url(#${idPrefix}-ti-light)"/></g>
        <g data-part="left-diag"><polygon points="45,34 64,59 64,74 45,50" fill="url(#${idPrefix}-ti-mid)"/></g>
        <g data-part="right-diag"><polygon points="83,34 83,50 64,74 64,59" fill="url(#${idPrefix}-ti-light)"/></g>
        <g data-part="right-pillar"><polygon points="83,34 96,34 96,94 83,94" fill="url(#${idPrefix}-ti-mid)"/></g>
        <g data-part="apex"><polygon points="64,53 71,62 64,74 57,62" fill="url(#${idPrefix}-keystone)"/></g>
        <g clip-path="url(#${idPrefix}-octagon-clip)" data-part="sheen-layer" opacity="0">
          <rect data-part="sheen-band" x="-90" y="-90" width="90" height="310"
                transform="rotate(24 64 64)" fill="url(#${idPrefix}-sheen)"/>
        </g>
      </g>
    </svg>
  `;
}

/**
 * Pure elapsed-time motion evaluator.
 * Computes exact emblem & indicator transforms for any millisecond `elapsedMs`.
 */
export function computeMotionFrame({ direction, motionMode, phase, elapsedMs, timingReliable = true }) {
  const effectiveStatic =
    motionMode === "static" ||
    !timingReliable ||
    phase === "initial_static" ||
    phase === "ready" ||
    phase === "failed" ||
    phase === "unsupported_hardware" ||
    phase === "panicked";

  if (effectiveStatic) {
    return {
      rootOpacity: 1,
      sheenOpacity: 0,
      sheenOffsetPx: 140,
      parts: {
        bezel: { tx: 0, ty: 0, opacity: 1 },
        "left-pillar": { tx: 0, ty: 0, opacity: 1 },
        "left-diag": { tx: 0, ty: 0, opacity: 1 },
        "right-diag": { tx: 0, ty: 0, opacity: 1 },
        "right-pillar": { tx: 0, ty: 0, opacity: 1 },
        apex: { tx: 0, ty: 0, opacity: 1 },
      },
      indicatorVisible: phase === "initializing",
      indicatorLeftPct: 28,
      indicatorWidthPct: 44,
      indicatorOpacity: phase === "initializing" ? 0.92 : 0,
    };
  }

  const t = Math.max(0, elapsedMs);
  const reduced = motionMode === "reduced";

  // Indeterminate indicator motion (monotonic elapsed-time).
  const cycle = reduced ? MOTION_TOKENS.reducedPulseCycleMs : MOTION_TOKENS.indeterminateCycleMs;
  const phaseNorm = (t % cycle) / cycle;
  const indicatorVisible =
    phase === "initializing" &&
    (direction !== "minimal_signature" || t >= MOTION_TOKENS.directionCIndicatorDelayMs);

  let indicatorLeftPct = 0;
  let indicatorWidthPct = 34;
  let indicatorOpacity = indicatorVisible ? 1 : 0;

  if (reduced) {
    indicatorLeftPct = 24;
    indicatorWidthPct = 52;
    indicatorOpacity = indicatorVisible ? 0.45 + 0.55 * easeInOutSine(Math.sin(phaseNorm * Math.PI)) : 0;
  } else {
    const sweep = easeInOutSine(phaseNorm);
    indicatorLeftPct = -28 + sweep * 128;
    indicatorWidthPct = 32;
  }

  if (direction === "precision_assembly") {
    const dur = MOTION_TOKENS.directionAAssemblyMs;
    const pBezel = easeOutCubic(t / 220);
    const pLeft = easeOutCubic((t - 40) / 340);
    const pRight = easeOutCubic((t - 70) / 340);
    const pDiagL = easeOutCubic((t - 130) / 340);
    const pDiagR = easeOutCubic((t - 160) / 340);
    const pApex = easeOutCubic((t - 230) / (dur - 230));

    return {
      rootOpacity: 1,
      sheenOpacity: 0,
      sheenOffsetPx: 140,
      parts: {
        bezel: { tx: 0, ty: 0, opacity: 0.35 + 0.65 * pBezel },
        "left-pillar": { tx: reduced ? 0 : -7 * (1 - pLeft), ty: 0, opacity: pLeft },
        "right-pillar": { tx: reduced ? 0 : 7 * (1 - pRight), ty: 0, opacity: pRight },
        "left-diag": {
          tx: reduced ? 0 : -4 * (1 - pDiagL),
          ty: reduced ? 0 : -5 * (1 - pDiagL),
          opacity: pDiagL,
        },
        "right-diag": {
          tx: reduced ? 0 : 4 * (1 - pDiagR),
          ty: reduced ? 0 : -5 * (1 - pDiagR),
          opacity: pDiagR,
        },
        apex: { tx: 0, ty: reduced ? 0 : 5 * (1 - pApex), opacity: pApex },
      },
      indicatorVisible,
      indicatorLeftPct,
      indicatorWidthPct,
      indicatorOpacity,
    };
  }

  if (direction === "satin_reveal") {
    const dur = MOTION_TOKENS.directionBSatinMs;
    const progress = Math.min(1, t / dur);
    const eased = easeInOutSine(progress);
    // Complete silhouette visible at frame 0 (0.72 matte luminance -> 1.0 satin settled).
    const rootOpacity = reduced ? 0.86 + 0.14 * eased : 0.72 + 0.28 * eased;
    const sheenWindow = !reduced && progress < 1 ? Math.sin(progress * Math.PI) : 0;
    const sheenOffsetPx = -85 + eased * 255;

    return {
      rootOpacity,
      sheenOpacity: sheenWindow * 0.9,
      sheenOffsetPx,
      parts: {
        bezel: { tx: 0, ty: 0, opacity: 1 },
        "left-pillar": { tx: 0, ty: 0, opacity: 1 },
        "left-diag": { tx: 0, ty: 0, opacity: 1 },
        "right-diag": { tx: 0, ty: 0, opacity: 1 },
        "right-pillar": { tx: 0, ty: 0, opacity: 1 },
        apex: { tx: 0, ty: 0, opacity: 1 },
      },
      indicatorVisible,
      indicatorLeftPct,
      indicatorWidthPct,
      indicatorOpacity,
    };
  }

  // Direction C — Minimal Signature: instant frame-0 full emblem, ultra-lightweight rail only.
  return {
    rootOpacity: 1,
    sheenOpacity: 0,
    sheenOffsetPx: 140,
    parts: {
      bezel: { tx: 0, ty: 0, opacity: 1 },
      "left-pillar": { tx: 0, ty: 0, opacity: 1 },
      "left-diag": { tx: 0, ty: 0, opacity: 1 },
      "right-diag": { tx: 0, ty: 0, opacity: 1 },
      "right-pillar": { tx: 0, ty: 0, opacity: 1 },
      apex: { tx: 0, ty: 0, opacity: 1 },
    },
    indicatorVisible,
    indicatorLeftPct,
    indicatorWidthPct,
    indicatorOpacity,
  };
}

/**
 * Applies pure motion frame transforms to the rendered emblem & indicator DOM nodes
 * without triggering DOM re-creation or layout reflows.
 */
export function applyMotionFrameToDom(container, frame) {
  if (!container || !frame) return;
  const root = container.querySelector('[data-part="emblem-root"]');
  if (root) {
    root.style.opacity = String(frame.rootOpacity.toFixed(3));
  }
  for (const [partName, vals] of Object.entries(frame.parts)) {
    const el = container.querySelector(`[data-part="${partName}"]`);
    if (el) {
      el.setAttribute("transform", `translate(${vals.tx.toFixed(2)} ${vals.ty.toFixed(2)})`);
      el.style.opacity = String(vals.opacity.toFixed(3));
    }
  }
  const sheenLayer = container.querySelector('[data-part="sheen-layer"]');
  const sheenBand = container.querySelector('[data-part="sheen-band"]');
  if (sheenLayer && sheenBand) {
    sheenLayer.setAttribute("opacity", frame.sheenOpacity.toFixed(3));
    sheenBand.setAttribute("x", frame.sheenOffsetPx.toFixed(1));
  }

  const railWrap = container.querySelector("[data-indeterminate-rail]");
  const railBar = container.querySelector("[data-indeterminate-segment]");
  if (railWrap && railBar) {
    railWrap.style.opacity = frame.indicatorVisible ? "1" : "0.18";
    railBar.style.left = `${frame.indicatorLeftPct.toFixed(2)}%`;
    railBar.style.width = `${frame.indicatorWidthPct.toFixed(2)}%`;
    railBar.style.opacity = String(frame.indicatorOpacity.toFixed(3));
  }
}

function statusSymbol(status) {
  switch (status) {
    case "completed":
      return "✓";
    case "active":
      return "›";
    case "skipped":
      return "–";
    case "failed":
      return "×";
    case "warning":
      return "!";
    default:
      return "·";
  }
}

function renderProgressBar(state, t, layout, effectiveMotion) {
  if (state.phase === "ready") {
    return "";
  }
  if (state.progress.mode === "determinate" && state.progress.total > 0) {
    const pct = Math.round((state.progress.completed / state.progress.total) * 100);
    return `
      <div class="ml-progress-block" role="progressbar"
           aria-valuemin="0" aria-valuemax="${state.progress.total}"
           aria-valuenow="${state.progress.completed}"
           aria-label="${escapeHtml(t("boot.determinateLabel", { completed: state.progress.completed, total: state.progress.total, unit: state.progress.unit, percent: pct }))}">
        <div class="ml-rail ml-rail-determinate" style="width:${Math.max(layout.railWidthPx, 220)}px; height:${Math.max(4, layout.railHeightPx + 2)}px;">
          <div class="ml-rail-fill" style="width:${pct}%"></div>
        </div>
        <div class="ml-progress-caption">
          ${escapeHtml(t("boot.determinateLabel", { completed: state.progress.completed, total: state.progress.total, unit: state.progress.unit, percent: pct }))}
        </div>
      </div>
    `;
  }

  const isStatic = effectiveMotion === "static" || !state.timingReliable;
  return `
    <div class="ml-progress-block" role="status" aria-live="polite">
      <div class="ml-rail" data-indeterminate-rail
           style="width:${layout.railWidthPx}px; height:${layout.railHeightPx}px;">
        <div class="ml-rail-segment ${isStatic ? "is-static" : ""}" data-indeterminate-segment></div>
      </div>
      ${isStatic ? `<div class="ml-static-note">[${escapeHtml(t("statusBadges.pending"))}] ${escapeHtml(t("boot.staticNotice"))}</div>` : ""}
    </div>
  `;
}

function renderStageCaption(state, t) {
  if (state.phase === "firmware_handoff") {
    return t("boot.firmwareNotice");
  }
  if (state.phase === "initial_static") {
    return t("boot.starting");
  }
  if (state.activeStageId) {
    const activeStage = state.stages.find((s) => s.id === state.activeStageId);
    const label = t(`stages.${state.activeStageId}`);
    if (activeStage?.origin === "simulated_future") {
      return `${label} (${t("statusBadges.simulated")})`;
    }
    return label;
  }
  if (state.stages.length > 0) {
    const last = state.stages[state.stages.length - 1];
    return t(`stages.${last.id}`);
  }
  return t("boot.indeterminateLabel");
}

function renderRendererUnavailableView(state, t, layout) {
  const lines = state.serialLog.length
    ? state.serialLog.join("\n")
    : "[    0 ms] malboot: serial console active (COM1 115200 8N1)";

  return `
    <div class="ml-screen ml-screen-fallback" style="padding:${layout.safeMarginPx}px;">
      <div class="ml-container" style="max-width:${layout.maxContentWidthPx}px;">
        <div class="ml-fallback-header">
          <span class="ml-badge ml-badge-warn">[${escapeHtml(t("statusBadges.warning"))}]</span>
          <span class="ml-badge ml-badge-verified">${escapeHtml(t("brand.verifiedBadge"))}</span>
        </div>
        <h1 class="ml-heading">${escapeHtml(t("fallback.heading"))}</h1>
        <p class="ml-lead">${escapeHtml(t("fallback.lead"))}</p>
        <div class="ml-kv-row">
          <span class="ml-kv-label">${escapeHtml(t("fallback.reasonLabel"))}:</span>
          <code class="ml-code-inline">${escapeHtml(state.rendererUnavailableReason || "FramebufferError::NotPresent")}</code>
        </div>
        <div class="ml-terminal-panel">
          <div class="ml-terminal-bar">${escapeHtml(t("fallback.serialHeader"))}</div>
          <pre class="ml-terminal-body">${escapeHtml(lines)}</pre>
        </div>
        <p class="ml-muted-note">${escapeHtml(t("fallback.contractNote"))}</p>
      </div>
    </div>
  `;
}

function renderPanicView(state, t, layout, uiState) {
  const panic = state.panic || {};
  const exc = panic.exception || {};
  const expanded = uiState.panicDetailsExpanded ?? layout.defaultExpandedPanicDetails;

  return `
    <div class="ml-screen ml-screen-panic" role="alert" aria-live="assertive">
      <div class="ml-panic-topbar" style="padding: 12px ${layout.safeMarginPx}px;">
        <div class="ml-panic-brand">
          ${buildEmblemSvg({ sizePx: Math.max(24, Math.round(layout.baseFontPx * 1.6)), monochrome: true, compact: true })}
          <span class="ml-panic-bar-label">[${escapeHtml(t("statusBadges.panic"))}] ${escapeHtml(t("panic.barLabel"))}</span>
        </div>
        <span class="ml-mono-meta">${escapeHtml(state.metadata.kernelVersion)} · ${escapeHtml(state.metadata.buildIdentity)}</span>
      </div>

      <div class="ml-panic-body" style="padding:${layout.safeMarginPx}px;">
        <div class="ml-container" style="max-width:${layout.maxContentWidthPx}px;">
          <h1 class="ml-heading ml-panic-heading">${escapeHtml(t("panic.heading"))}</h1>
          <p class="ml-lead">${escapeHtml(t("panic.lead"))}</p>

          ${
            panic.nestedCount > 0
              ? `<div class="ml-inline-alert ml-alert-error">[${escapeHtml(t("statusBadges.panic"))}] ${escapeHtml(t("panic.nestedNotice", { count: panic.nestedCount }))}</div>`
              : ""
          }

          <div class="ml-meta-grid">
            <div class="ml-meta-cell">
              <div class="ml-meta-label">${escapeHtml(t("panic.categoryLabel"))}</div>
              <div class="ml-meta-value">${escapeHtml(panic.category || "Unhandled Exception")}</div>
            </div>
            <div class="ml-meta-cell">
              <div class="ml-meta-label">${escapeHtml(t("panic.codeLabel"))}</div>
              <div class="ml-meta-value ml-mono">${escapeHtml(panic.code || "ERR_KERNEL_PANIC")}</div>
            </div>
            <div class="ml-meta-cell">
              <div class="ml-meta-label">${escapeHtml(t("panic.stageLabel"))}</div>
              <div class="ml-meta-value">${escapeHtml(t(`stages.${panic.stageId || "initializing_exceptions"}`))}</div>
            </div>
            <div class="ml-meta-cell">
              <div class="ml-meta-label">${escapeHtml(t("panic.referenceLabel"))}</div>
              <div class="ml-meta-value ml-mono">${escapeHtml(panic.reference || "MLR-PANIC-0001")}</div>
            </div>
            ${
              exc.faultAddress
                ? `<div class="ml-meta-cell">
                    <div class="ml-meta-label">${escapeHtml(t("panic.faultAddressLabel"))}</div>
                    <div class="ml-meta-value ml-mono">${escapeHtml(exc.faultAddress)}</div>
                  </div>`
                : ""
            }
            <div class="ml-meta-cell">
              <div class="ml-meta-label">${escapeHtml(t("panic.buildLabel"))}</div>
              <div class="ml-meta-value ml-mono">${escapeHtml(state.metadata.buildIdentity)}</div>
            </div>
          </div>

          <div class="ml-guidance-box">
            <h2 class="ml-subheading">${escapeHtml(t("panic.guidanceHeading"))}</h2>
            <p class="ml-body-text">${escapeHtml(t("panic.guidanceBody"))}</p>
          </div>

          <div class="ml-disclosure">
            <button type="button" class="ml-btn ml-btn-secondary" data-action="toggle-panic-details"
                    aria-expanded="${expanded ? "true" : "false"}">
              ${escapeHtml(expanded ? t("errors.toggleDetailsHide") : t("errors.toggleDetailsShow"))}
            </button>
            ${
              expanded
                ? `<div class="ml-tech-panel">
                    <div class="ml-tech-title">${escapeHtml(t("panic.techHeading"))}</div>
                    <p class="ml-tech-detail">${escapeHtml(panic.detail || "")}</p>
                    <pre class="ml-tech-pre">${escapeHtml(
                      [
                        `VECTOR: ${exc.vector || "N/A"}`,
                        `ERROR_CODE: ${exc.errorCode || "N/A"}`,
                        `CR2: ${exc.faultAddress || "N/A"}   RIP: ${exc.rip || "N/A"}`,
                        `RSP: ${exc.rsp || "N/A"}   CS: ${exc.cs || "0x0008"}   RFLAGS: ${exc.rflags || "N/A"}`,
                        `STACK: ${exc.stack || "guarded kernel stack"}`,
                        `SERIAL: ${exc.serialMirrored !== false ? "MIRRORED TO COM1 BEFORE FRAMEBUFFER DRAW" : "UNAVAILABLE"}`,
                      ].join("\n")
                    )}</pre>
                  </div>`
                : ""
            }
          </div>

          <div class="ml-contract-footnote">${escapeHtml(t("panic.constraintsBadge"))}</div>
        </div>
      </div>
    </div>
  `;
}

function renderUnsupportedOrFatalView(state, t, layout, uiState) {
  const isUnsupported = state.phase === "unsupported_hardware";
  const payload = isUnsupported ? state.unsupportedHardware : state.failure;
  const expanded = uiState.errorDetailsExpanded ?? (layout.tier !== "compact");
  const evidenceLines = payload?.evidence?.length ? payload.evidence : [payload?.detail || ""];

  return `
    <div class="ml-screen ml-screen-error" style="padding:${layout.safeMarginPx}px;" role="alert" aria-live="assertive">
      <div class="ml-container" style="max-width:${layout.maxContentWidthPx}px;">
        <div class="ml-error-header">
          ${buildEmblemSvg({ sizePx: Math.max(32, Math.round(layout.emblemSizePx * 0.48)), monochrome: true })}
          <div class="ml-error-badges">
            <span class="ml-badge ml-badge-error">× [${escapeHtml(t("statusBadges.failed"))}]</span>
            <span class="ml-badge ml-badge-verified">${escapeHtml(t("brand.verifiedBadge"))}</span>
          </div>
        </div>

        <h1 class="ml-heading">${escapeHtml(t(isUnsupported ? "errors.unsupportedHeading" : "errors.fatalHeading"))}</h1>
        <p class="ml-lead">${escapeHtml(t(isUnsupported ? "errors.unsupportedLead" : "errors.fatalLead"))}</p>

        <div class="ml-meta-grid">
          <div class="ml-meta-cell">
            <div class="ml-meta-label">${escapeHtml(t("errors.errorCodeLabel"))}</div>
            <div class="ml-meta-value ml-mono">${escapeHtml(payload?.code || "MALRYNTH_M0_BOOT_FAIL")}</div>
          </div>
          ${
            isUnsupported
              ? `<div class="ml-meta-cell">
                  <div class="ml-meta-label">${escapeHtml(t("errors.unsupportedRequirementLabel"))}</div>
                  <div class="ml-meta-value">${escapeHtml(payload?.requirement || "")}</div>
                </div>`
              : `<div class="ml-meta-cell">
                  <div class="ml-meta-label">${escapeHtml(t("errors.stageLabel"))}</div>
                  <div class="ml-meta-value">${escapeHtml(t(`stages.${payload?.stageId || "preparing_startup"}`))}</div>
                </div>`
          }
          <div class="ml-meta-cell">
            <div class="ml-meta-label">${escapeHtml(t("errors.buildLabel"))}</div>
            <div class="ml-meta-value ml-mono">${escapeHtml(state.metadata.kernelVersion)} · ${escapeHtml(state.metadata.buildIdentity)}</div>
          </div>
        </div>

        <div class="ml-guidance-box">
          <h2 class="ml-subheading">${escapeHtml(t(isUnsupported ? "errors.unsupportedGuidanceTitle" : "errors.fatalGuidanceTitle"))}</h2>
          <ul class="ml-guidance-list">
            <li>${escapeHtml(t(isUnsupported ? "errors.unsupportedGuidance1" : "errors.fatalGuidance1"))}</li>
            <li>${escapeHtml(t(isUnsupported ? "errors.unsupportedGuidance2" : "errors.fatalGuidance2"))}</li>
          </ul>
        </div>

        <div class="ml-action-row">
          <button type="button" class="ml-btn ml-btn-secondary" data-action="toggle-error-details"
                  aria-expanded="${expanded ? "true" : "false"}">
            ${escapeHtml(expanded ? t("errors.toggleDetailsHide") : t("errors.toggleDetailsShow"))}
          </button>
          <button type="button" class="ml-btn ml-btn-secondary" data-action="open-diagnostics">
            ${escapeHtml(t("errors.openDiagBtn"))}
          </button>
          ${
            !isUnsupported
              ? `<button type="button" class="ml-btn ml-btn-secondary" data-action="open-recovery-preview">
                  ${escapeHtml(t("errors.openRecoveryBtn"))}
                </button>`
              : ""
          }
        </div>

        ${
          expanded
            ? `<div class="ml-tech-panel">
                <div class="ml-tech-title">${escapeHtml(t("errors.evidenceLabel"))}</div>
                <p class="ml-tech-detail">${escapeHtml(payload?.detail || "")}</p>
                <pre class="ml-tech-pre">${escapeHtml(evidenceLines.join("\n"))}</pre>
              </div>`
            : ""
        }

        <p class="ml-muted-note">${escapeHtml(t("errors.recoveryUnavailableNote"))}</p>
      </div>
    </div>
  `;
}

function renderRecoveryView(state, t, layout, uiState) {
  const safeActions = RECOVERY_ACTIONS.filter((a) => a.group === "safe");
  const primarySafe = safeActions.slice(0, 6);
  const secondarySafe = safeActions.slice(6);
  const protectedActions = RECOVERY_ACTIONS.filter((a) => a.group === "protected");
  const selectedId = uiState.selectedRecoveryAction || "continue_startup";
  const lastOutcome = uiState.recoveryOutcome || null;
  const pendingConfirmId = uiState.pendingConfirmActionId || null;

  const badgeFor = (action) => {
    if (action.status === "unavailable") {
      return `<span class="ml-badge ml-badge-locked">[${escapeHtml(t("statusBadges.locked"))}] ${escapeHtml(t("recovery.badgeUnavailable"))}</span>`;
    }
    if (action.status === "readonly") {
      return `<span class="ml-badge ml-badge-ok">${escapeHtml(t("recovery.badgeReadOnly"))}</span>`;
    }
    return `<span class="ml-badge ml-badge-sim">${escapeHtml(t("recovery.badgeAvailable"))}</span>`;
  };

  const renderCard = (action) => {
    const isSelected = selectedId === action.id;
    const isUnavailable = action.status === "unavailable";
    return `
      <button type="button"
              class="ml-recovery-item ${isSelected ? "is-selected" : ""} ${isUnavailable ? "is-unavailable" : ""}"
              data-action="select-recovery"
              data-recovery-id="${action.id}"
              aria-pressed="${isSelected ? "true" : "false"}">
        <div class="ml-recovery-item-head">
          <span class="ml-recovery-item-title">${escapeHtml(t(`recovery.actions.${action.id}.title`))}</span>
          ${badgeFor(action)}
        </div>
        <div class="ml-recovery-item-desc">${escapeHtml(t(`recovery.actions.${action.id}.desc`))}</div>
      </button>
    `;
  };

  const integrityProgressHtml =
    uiState.integrityProgress != null
      ? `
      <div class="ml-progress-block ml-recovery-progress" role="progressbar"
           aria-valuemin="0" aria-valuemax="64" aria-valuenow="${uiState.integrityProgress}">
        <div class="ml-rail ml-rail-determinate" style="width:100%; height:6px;">
          <div class="ml-rail-fill" style="width:${Math.round((uiState.integrityProgress / 64) * 100)}%"></div>
        </div>
        <div class="ml-progress-caption">
          ${escapeHtml(t("boot.determinateLabel", { completed: uiState.integrityProgress, total: 64, unit: "blocks", percent: Math.round((uiState.integrityProgress / 64) * 100) }))}
        </div>
      </div>`
      : "";

  return `
    <div class="ml-screen ml-screen-recovery" style="padding:${layout.safeMarginPx}px;">
      <div class="ml-container" style="max-width:${layout.maxContentWidthPx}px;">
        <div class="ml-sim-banner">
          <span class="ml-badge ml-badge-sim">[${escapeHtml(t("statusBadges.simulated"))}]</span>
          <span>${escapeHtml(t("recovery.banner"))}</span>
        </div>

        <div class="ml-recovery-header">
          ${buildEmblemSvg({ sizePx: Math.max(32, Math.round(layout.emblemSizePx * 0.44)), monochrome: false, compact: true })}
          <div>
            <h1 class="ml-heading">${escapeHtml(t("recovery.heading"))}</h1>
            <p class="ml-lead">${escapeHtml(t("recovery.lead"))}</p>
          </div>
        </div>

        <div class="ml-safety-strip">${escapeHtml(t("recovery.safetyNote"))}</div>

        <div class="ml-recovery-layout ${layout.recoveryColumns === 2 ? "is-two-col" : "is-one-col"}">
          <section class="ml-recovery-group" aria-label="${escapeHtml(t("recovery.sectionSafe"))}">
            <h2 class="ml-subheading">${escapeHtml(t("recovery.sectionSafe"))}</h2>
            <div class="ml-recovery-list">
              ${primarySafe.map(renderCard).join("")}
            </div>
          </section>

          <section class="ml-recovery-group" aria-label="${escapeHtml(t("recovery.sectionProtected"))}">
            <h2 class="ml-subheading">${escapeHtml(t("recovery.sectionProtected"))}</h2>
            <div class="ml-recovery-list">
              ${secondarySafe.map(renderCard).join("")}
              ${protectedActions.map(renderCard).join("")}
            </div>

            ${integrityProgressHtml}

            ${
              pendingConfirmId
                ? `<div class="ml-confirm-box" role="dialog" aria-label="${escapeHtml(t("recovery.confirmHeading"))}">
                    <div class="ml-confirm-title">! ${escapeHtml(t("recovery.confirmHeading"))}</div>
                    <p class="ml-body-text">${escapeHtml(t(`recovery.actions.${pendingConfirmId}.title`))}: ${escapeHtml(t(`recovery.actions.${pendingConfirmId}.desc`))}</p>
                    <div class="ml-action-row">
                      <button type="button" class="ml-btn ml-btn-primary" data-action="cancel-recovery-confirm">
                        ${escapeHtml(t("recovery.confirmCancel"))}
                      </button>
                      <button type="button" class="ml-btn ml-btn-danger" data-action="confirm-recovery-action" data-recovery-id="${pendingConfirmId}">
                        ${escapeHtml(t("recovery.confirmProceed"))}
                      </button>
                    </div>
                  </div>`
                : ""
            }

            ${
              lastOutcome
                ? `<div class="ml-outcome-box" role="status" aria-live="polite">
                    <div class="ml-meta-label">${escapeHtml(t("recovery.simulationOutcome"))}</div>
                    <p class="ml-body-text">${escapeHtml(lastOutcome)}</p>
                  </div>`
                : ""
            }
          </section>
        </div>
      </div>
    </div>
  `;
}

function renderDiagnosticView(state, config, t, layout) {
  const highContrast = config.displayMode === "accessible" || config.theme === "high_contrast";
  const hwChecks = [
    { id: "uefi_gop", status: state.rendererAvailable ? "ok" : "failed" },
    { id: "paging_4level", status: "ok" },
    {
      id: "lapic",
      status: state.unsupportedHardware?.code === "ERR_CPU_LACKS_LOCAL_APIC" ? "failed" : "ok",
    },
    { id: "madt_ioapic", status: state.stages.some((s) => s.id === "initializing_interrupts" && s.status === "completed") ? "ok" : "pending" },
  ];

  const stagesHtml = state.stages.length
    ? state.stages
        .map((stage) => {
          const badgeKey =
            stage.status === "completed"
              ? "ok"
              : stage.status === "active"
                ? "active"
                : stage.status === "skipped"
                  ? "skipped"
                  : stage.status === "failed"
                    ? "failed"
                    : "pending";
          const originBadge =
            stage.origin === "simulated_future"
              ? `<span class="ml-badge ml-badge-sim">${escapeHtml(t("statusBadges.simulated"))}</span>`
              : `<span class="ml-badge ml-badge-verified">${escapeHtml(t("statusBadges.verified"))}</span>`;
          const duration =
            stage.completedAtMs != null && stage.startedAtMs != null
              ? `${Math.max(0, Math.round(stage.completedAtMs - stage.startedAtMs))} ms`
              : stage.status === "active"
                ? "…"
                : "";
          return `
            <li class="ml-stage-row is-${stage.status}">
              <span class="ml-stage-status ml-badge ml-badge-${badgeKey}">
                ${statusSymbol(stage.status)} ${escapeHtml(t(`statusBadges.${badgeKey}`))}
              </span>
              <div class="ml-stage-main">
                <div class="ml-stage-title">
                  <span>${escapeHtml(t(`stages.${stage.id}`))}</span>
                  ${originBadge}
                </div>
                ${stage.detail ? `<div class="ml-stage-detail">${escapeHtml(stage.detail)}</div>` : ""}
              </div>
              <span class="ml-stage-time ml-mono">${escapeHtml(duration)}</span>
            </li>
          `;
        })
        .join("")
    : `<li class="ml-stage-row"><span class="ml-muted-note">${escapeHtml(t("boot.firmwareNotice"))}</span></li>`;

  const warningsHtml =
    state.warnings.length || state.anomalies.length
      ? [
          ...state.warnings.map(
            (w) =>
              `<div class="ml-inline-alert ml-alert-warn">! [${escapeHtml(w.code)}] ${escapeHtml(w.detail)}</div>`
          ),
          ...state.anomalies.map(
            (a) => `<div class="ml-inline-alert ml-alert-warn">! [${escapeHtml(a.kind)}] ${escapeHtml(a.detail)}</div>`
          ),
        ].join("")
      : `<div class="ml-muted-note">${escapeHtml(t("boot.noWarnings"))}</div>`;

  return `
    <div class="ml-screen ml-screen-diagnostic" style="padding:${layout.safeMarginPx}px;">
      <div class="ml-container" style="max-width:${layout.maxContentWidthPx}px;">
        <header class="ml-diag-header">
          <div class="ml-diag-brand">
            ${buildEmblemSvg({ sizePx: Math.max(26, Math.round(layout.baseFontPx * 1.8)), monochrome: highContrast, compact: true })}
            <div>
              <div class="ml-diag-title">${escapeHtml(t("brand.wordmark"))} · ${escapeHtml(t("boot.diagnosticTitle"))}</div>
              <div class="ml-diag-sub">
                ${escapeHtml(t(`phases.${state.phase}`))}
                ${state.hasSimulatedEvents ? ` · <span class="ml-text-warn">${escapeHtml(t("brand.simulatedBadge"))}</span>` : ""}
              </div>
            </div>
          </div>
          <div class="ml-diag-meta-pills">
            <span class="ml-badge ml-badge-verified">${escapeHtml(state.metadata.kernelVersion)}</span>
            <span class="ml-badge ml-badge-neutral">ABI v${escapeHtml(state.metadata.bootAbiVersion)}</span>
            <span class="ml-badge ml-badge-neutral">${layout.width}×${layout.height}</span>
          </div>
        </header>

        <div class="ml-diag-grid ${layout.diagnosticColumns === 2 ? "is-two-col" : "is-one-col"}">
          <div class="ml-diag-col">
            <section class="ml-panel">
              <h2 class="ml-panel-title">${escapeHtml(t("boot.diagnosticStages"))}</h2>
              <ol class="ml-stage-list">${stagesHtml}</ol>
            </section>

            <section class="ml-panel">
              <h2 class="ml-panel-title">${escapeHtml(t("boot.diagnosticWarnings"))}</h2>
              ${warningsHtml}
            </section>
          </div>

          <div class="ml-diag-col">
            <section class="ml-panel">
              <h2 class="ml-panel-title">${escapeHtml(t("boot.diagnosticMetadata"))}</h2>
              <dl class="ml-dl">
                <div><dt>${escapeHtml(t("boot.metaKernel"))}</dt><dd class="ml-mono">${escapeHtml(state.metadata.kernelVersion)}</dd></div>
                <div><dt>${escapeHtml(t("boot.metaBuild"))}</dt><dd class="ml-mono">${escapeHtml(state.metadata.buildIdentity)}</dd></div>
                <div><dt>${escapeHtml(t("boot.metaAbi"))}</dt><dd class="ml-mono">v${escapeHtml(state.metadata.bootAbiVersion)} (EXPERIMENTAL)</dd></div>
                <div><dt>${escapeHtml(t("boot.metaFramebuffer"))}</dt><dd class="ml-mono">${layout.width}×${layout.height} · ${escapeHtml(state.metadata.pixelFormat)}</dd></div>
                <div><dt>${escapeHtml(t("boot.metaMotion"))}</dt><dd class="ml-mono">${escapeHtml(config.motionMode)}</dd></div>
                <div><dt>${escapeHtml(t("boot.metaRenderer"))}</dt><dd class="ml-mono">${state.rendererAvailable ? "GOP / Host Preview" : "Serial Fallback"}</dd></div>
              </dl>
            </section>

            <section class="ml-panel">
              <h2 class="ml-panel-title">${escapeHtml(t("boot.diagnosticHardware"))}</h2>
              <ul class="ml-hw-list">
                ${hwChecks
                  .map(
                    (item) => `
                  <li class="ml-hw-row">
                    <span class="ml-badge ml-badge-${item.status === "ok" ? "ok" : item.status === "failed" ? "failed" : "pending"}">
                      ${statusSymbol(item.status === "ok" ? "completed" : item.status)} ${escapeHtml(
                        item.status === "ok" ? t("boot.hwPass") : item.status === "failed" ? t("boot.hwFail") : t("statusBadges.pending")
                      )}
                    </span>
                    <span>${escapeHtml(t(`boot.hwItems.${item.id}`))}</span>
                  </li>
                `
                  )
                  .join("")}
              </ul>
            </section>

            <section class="ml-panel">
              <h2 class="ml-panel-title">${escapeHtml(t("boot.diagnosticSerial"))}</h2>
              <pre class="ml-serial-box">${escapeHtml(state.serialLog.join("\n") || "[    0 ms] awaiting markers...")}</pre>
            </section>
          </div>
        </div>
      </div>
    </div>
  `;
}

function renderAccessibleBootView(state, config, t, layout) {
  const effectiveMotion = config.motionMode === "normal" ? "reduced" : config.motionMode;
  const activeCaption = renderStageCaption(state, t);

  return `
    <div class="ml-screen ml-screen-accessible" style="padding:${layout.safeMarginPx}px;">
      <div class="ml-container ml-accessible-stack" style="max-width:${Math.min(layout.maxContentWidthPx, 920)}px;">
        <div class="ml-accessible-brand">
          ${buildEmblemSvg({ sizePx: Math.round(layout.emblemSizePx * 0.9), monochrome: true })}
          <div>
            <div class="ml-wordmark" style="font-size:${layout.wordmarkFontPx}px;">${escapeHtml(t("brand.wordmark"))}</div>
            <div class="ml-accessible-mode-tag">[${escapeHtml(t("modes.accessible").toUpperCase())}] · ${escapeHtml(t(`phases.${state.phase}`))}</div>
          </div>
        </div>

        ${
          state.phase === "ready"
            ? `<div class="ml-ready-box" role="status" aria-live="polite">
                <div class="ml-badge ml-badge-ok">✓ [${escapeHtml(t("statusBadges.ok"))}]</div>
                <h1 class="ml-heading">${escapeHtml(t("boot.readyHeading"))}</h1>
                <p class="ml-lead">${escapeHtml(t("boot.readyDetail"))}</p>
                <p class="ml-body-text">${escapeHtml(t(state.handoffTarget === "simulated_desktop_session" ? "boot.readyTargetDesktop" : "boot.readyTargetKernel"))}</p>
              </div>`
            : `<div class="ml-accessible-status" role="status" aria-live="polite">
                <div class="ml-status-pill-row">
                  <span class="ml-badge ml-badge-active">› [${escapeHtml(t("statusBadges.active"))}]</span>
                  <span class="ml-accessible-caption">${escapeHtml(activeCaption)}</span>
                </div>
                ${renderProgressBar(state, t, layout, effectiveMotion)}
              </div>`
        }

        ${
          state.warnings.length > 0
            ? `<div class="ml-inline-alert ml-alert-warn" role="alert">
                <strong>! [${escapeHtml(t("statusBadges.warning"))}] ${escapeHtml(t("boot.warningBannerTitle"))}:</strong>
                ${escapeHtml(state.warnings[state.warnings.length - 1].detail)}
              </div>`
            : ""
        }

        <ol class="ml-stage-list ml-accessible-stages">
          ${state.stages
            .map((stage) => {
              const badgeKey =
                stage.status === "completed"
                  ? "ok"
                  : stage.status === "active"
                    ? "active"
                    : stage.status === "skipped"
                      ? "skipped"
                      : stage.status === "failed"
                        ? "failed"
                        : "pending";
              return `
                <li class="ml-stage-row is-${stage.status}">
                  <span class="ml-stage-status ml-badge ml-badge-${badgeKey}">
                    ${statusSymbol(stage.status)} ${escapeHtml(t(`statusBadges.${badgeKey}`))}
                  </span>
                  <span class="ml-stage-title">${escapeHtml(t(`stages.${stage.id}`))}</span>
                </li>
              `;
            })
            .join("")}
        </ol>
      </div>
    </div>
  `;
}

function renderStandardBootView(state, config, t, layout) {
  const highContrast = config.theme === "high_contrast";
  const caption = renderStageCaption(state, t);

  return `
    <div class="ml-screen ml-screen-standard" style="padding:${layout.safeMarginPx}px;">
      <div class="ml-standard-top">
        ${
          state.hasSimulatedEvents
            ? `<span class="ml-badge ml-badge-sim">${escapeHtml(t("brand.simulatedBadge"))}</span>`
            : `<span class="ml-badge ml-badge-verified">${escapeHtml(t("brand.verifiedBadge"))}</span>`
        }
        <span class="ml-provisional-chip">${escapeHtml(t("brand.provisionalTag"))}</span>
      </div>

      <div class="ml-standard-center">
        <div class="ml-emblem-frame" style="width:${layout.emblemSizePx}px; height:${layout.emblemSizePx}px;">
          ${buildEmblemSvg({ sizePx: layout.emblemSizePx, monochrome: highContrast, idPrefix: "ml-std" })}
        </div>

        <div class="ml-wordmark" style="font-size:${layout.wordmarkFontPx}px;">${escapeHtml(t("brand.wordmark"))}</div>

        ${
          state.phase === "ready"
            ? `<div class="ml-ready-card" role="status" aria-live="polite">
                <div class="ml-ready-title">
                  <span class="ml-badge ml-badge-ok">✓ ${escapeHtml(t("statusBadges.ok"))}</span>
                  <span>${escapeHtml(t("boot.readyHeading"))}</span>
                </div>
                <p class="ml-ready-detail">${escapeHtml(t("boot.readyDetail"))}</p>
                <p class="ml-ready-target">${escapeHtml(t(state.handoffTarget === "simulated_desktop_session" ? "boot.readyTargetDesktop" : "boot.readyTargetKernel"))}</p>
                ${
                  state.animationInterruptedOnReady
                    ? `<p class="ml-ready-fast">${escapeHtml(t("boot.skippedAnimation"))}</p>`
                    : ""
                }
              </div>`
            : `
              ${renderProgressBar(state, t, layout, config.motionMode)}
              <div class="ml-stage-caption" role="status" aria-live="polite">${escapeHtml(caption)}</div>
            `
        }

        ${
          state.warnings.length > 0
            ? `<div class="ml-warning-strip" role="status" aria-live="polite">
                <span class="ml-badge ml-badge-warn">! ${escapeHtml(t("statusBadges.warning"))}</span>
                <div class="ml-warning-copy">
                  <strong>${escapeHtml(t("boot.warningBannerTitle"))}</strong>
                  <span>${escapeHtml(state.warnings[state.warnings.length - 1].detail)}</span>
                </div>
              </div>`
            : ""
        }
      </div>

      <div class="ml-standard-footer">
        <span class="ml-footer-hint">${escapeHtml(t("boot.futureKeyHint"))}</span>
        <span class="ml-footer-meta ml-mono">${escapeHtml(t(`directions.${config.direction}`))} · ${escapeHtml(config.motionMode.toUpperCase())}</span>
      </div>
    </div>
  `;
}

/**
 * Renders the complete simulated Malrynth display viewport HTML string and applies
 * theme + typography CSS custom properties onto the viewport root.
 */
export function renderDisplayViewport(viewportEl, { state, config, layout, tokens, translator, uiState }) {
  const { t } = translator;

  viewportEl.style.width = `${layout.width}px`;
  viewportEl.style.height = `${layout.height}px`;
  viewportEl.style.setProperty("--ml-bg-canvas", tokens.bgCanvas);
  viewportEl.style.setProperty("--ml-bg-surface", tokens.bgSurface);
  viewportEl.style.setProperty("--ml-bg-elevated", tokens.bgElevated);
  viewportEl.style.setProperty("--ml-border-subtle", tokens.borderSubtle);
  viewportEl.style.setProperty("--ml-border-strong", tokens.borderStrong);
  viewportEl.style.setProperty("--ml-text-primary", tokens.textPrimary);
  viewportEl.style.setProperty("--ml-text-secondary", tokens.textSecondary);
  viewportEl.style.setProperty("--ml-text-muted", tokens.textMuted);
  viewportEl.style.setProperty("--ml-accent-titanium", tokens.accentTitanium);
  viewportEl.style.setProperty("--ml-accent-warm", tokens.accentWarm);
  viewportEl.style.setProperty("--ml-status-ok", tokens.statusOk);
  viewportEl.style.setProperty("--ml-status-warn", tokens.statusWarn);
  viewportEl.style.setProperty("--ml-status-error", tokens.statusError);
  viewportEl.style.setProperty("--ml-panic-canvas", tokens.panicCanvas);
  viewportEl.style.setProperty("--ml-panic-header-bg", tokens.panicHeaderBg);
  viewportEl.style.setProperty("--ml-panic-header-text", tokens.panicHeaderText);
  viewportEl.style.setProperty("--ml-focus-ring", tokens.focusRing);
  viewportEl.style.setProperty("--ml-font-base", `${layout.baseFontPx}px`);
  viewportEl.style.setProperty("--ml-font-heading", `${layout.headingFontPx}px`);
  viewportEl.style.setProperty("--ml-font-mono", `${layout.monoFontPx}px`);
  viewportEl.dataset.tier = layout.tier;
  viewportEl.dataset.theme = tokens.id;
  viewportEl.dataset.mode = config.displayMode;
  viewportEl.dataset.phase = state.phase;

  // Priority routing: Renderer unavailable -> Panic -> Unsupported/Fatal -> Recovery -> Diagnostic/Accessible/Standard
  if (!state.rendererAvailable) {
    viewportEl.innerHTML = renderRendererUnavailableView(state, t, layout);
    return;
  }
  if (state.phase === "panicked") {
    viewportEl.innerHTML = renderPanicView(state, t, layout, uiState);
    return;
  }
  if (state.phase === "unsupported_hardware" || state.phase === "failed") {
    viewportEl.innerHTML = renderUnsupportedOrFatalView(state, t, layout, uiState);
    return;
  }
  if (state.phase === "recovery") {
    viewportEl.innerHTML = renderRecoveryView(state, t, layout, uiState);
    return;
  }
  if (config.displayMode === "diagnostic" || state.diagnosticMode) {
    viewportEl.innerHTML = renderDiagnosticView(state, config, t, layout);
    return;
  }
  if (config.displayMode === "accessible") {
    viewportEl.innerHTML = renderAccessibleBootView(state, config, t, layout);
    return;
  }
  viewportEl.innerHTML = renderStandardBootView(state, config, t, layout);
}
