/**
 * Renderer-independent logical layout constraint solver.
 *
 * Adapts emblem size, typography, safe margins, and multi-column breakpoints
 * from arbitrary framebuffer dimensions (width x height) and text scaling
 * without hardcoding assumptions for a single display resolution.
 */

export const RESOLUTION_PRESETS = Object.freeze([
  Object.freeze({ id: "640x480", width: 640, height: 480, label: "640 × 480 (VGA 4:3)" }),
  Object.freeze({ id: "800x600", width: 800, height: 600, label: "800 × 600 (SVGA 4:3)" }),
  Object.freeze({ id: "1024x768", width: 1024, height: 768, label: "1024 × 768 (XGA 4:3)" }),
  Object.freeze({ id: "1280x720", width: 1280, height: 720, label: "1280 × 720 (HD 16:9)" }),
  Object.freeze({ id: "1920x1080", width: 1920, height: 1080, label: "1920 × 1080 (FHD 16:9)" }),
  Object.freeze({ id: "2560x1440", width: 2560, height: 1440, label: "2560 × 1440 (QHD 16:9)" }),
  Object.freeze({ id: "3840x2160", width: 3840, height: 2160, label: "3840 × 2160 (4K UHD)" }),
  Object.freeze({ id: "2560x1080", width: 2560, height: 1080, label: "2560 × 1080 (Ultrawide 21:9)" }),
  Object.freeze({ id: "1080x1920", width: 1080, height: 1920, label: "1080 × 1920 (Portrait 9:16)" }),
]);

export const TEXT_SCALE_PRESETS = Object.freeze([1.0, 1.25, 1.5, 2.0]);

function clamp(value, min, max) {
  return Math.max(min, Math.min(max, value));
}

/**
 * Computes bounded logical layout constraints for a given framebuffer geometry.
 */
export function computeLayoutMetrics({
  width,
  height,
  textScale = 1.0,
  displayMode = "standard",
}) {
  const safeW = Math.max(320, Math.round(Number(width) || 1280));
  const safeH = Math.max(240, Math.round(Number(height) || 720));
  const clampedScale = clamp(Number(textScale) || 1.0, 0.85, 2.0);
  const modeMultiplier = displayMode === "accessible" ? 1.2 : 1.0;

  const minDim = Math.min(safeW, safeH);
  const aspectRatio = safeW / safeH;
  const isPortrait = safeH > safeW;
  const isUltrawide = aspectRatio >= 2.1;

  // Logical density factor scales UI smoothly from 640x480 up to 4K UHD.
  const densityScale = clamp(minDim / 900, 0.72, 2.05);
  const effectiveTextScale = clamp(clampedScale * modeMultiplier, 0.85, 2.25);

  let tier = "standard";
  if (minDim <= 600 || safeW <= 800) {
    tier = "compact";
  } else if (safeW >= 3200 && safeH >= 1800) {
    tier = "uhd";
  } else if (isPortrait) {
    tier = "portrait";
  } else if (isUltrawide) {
    tier = "ultrawide";
  } else if (safeW >= 2400) {
    tier = "spacious";
  } else if (safeW >= 1600) {
    tier = "comfortable";
  }

  const safeMarginPx = Math.round(clamp(minDim * 0.055, 20, 112));
  const emblemSizePx = Math.round(clamp(minDim * 0.125, 64, 176));
  const railWidthPx = Math.round(clamp(emblemSizePx * 1.45, 112, 260));
  const railHeightPx = Math.max(2, Math.round(2 * densityScale));

  const baseFontPx = Math.round(clamp(14 * densityScale * effectiveTextScale, 12, 34));
  const headingFontPx = Math.round(clamp(baseFontPx * 1.48, 17, 52));
  const wordmarkFontPx = Math.round(clamp(emblemSizePx * 0.19 * Math.min(effectiveTextScale, 1.35), 14, 38));
  const monoFontPx = Math.round(clamp(12.5 * densityScale * Math.min(effectiveTextScale, 1.55), 11, 26));

  // Content max width prevents unreadably wide lines on QHD/4K/ultrawide displays.
  const maxContentWidthPx = Math.min(
    safeW - safeMarginPx * 2,
    Math.round(clamp(1080 * densityScale, 592, 2160))
  );

  // Two-column diagnostic/recovery layout activates only when width comfortably fits it
  // without crowding enlarged text scales.
  const effectiveWidthBudget = maxContentWidthPx / Math.max(1.0, effectiveTextScale * 0.9);
  const diagnosticColumns = !isPortrait && effectiveWidthBudget >= 820 ? 2 : 1;
  const recoveryColumns = !isPortrait && effectiveWidthBudget >= 820 ? 2 : 1;

  return Object.freeze({
    width: safeW,
    height: safeH,
    aspectRatio: Number(aspectRatio.toFixed(3)),
    isPortrait,
    isUltrawide,
    tier,
    densityScale: Number(densityScale.toFixed(3)),
    effectiveTextScale: Number(effectiveTextScale.toFixed(3)),
    safeMarginPx,
    emblemSizePx,
    emblemAspectRatio: 1, // Strict 1:1 square lock; never stretched.
    railWidthPx,
    railHeightPx,
    baseFontPx,
    headingFontPx,
    wordmarkFontPx,
    monoFontPx,
    maxContentWidthPx,
    diagnosticColumns,
    recoveryColumns,
    // Compact displays default to collapsed register dumps to prevent clipping.
    defaultExpandedPanicDetails: tier === "comfortable" || tier === "spacious" || tier === "uhd",
  });
}
