/**
 * Renderer-independent Malrynth Boot & Recovery visual tokens.
 *
 * Palette aligns with Codex's Malrynth USB Creator tonal family
 * (#171A1F / #22262C / #E6E9ED / #8299AD / #D0B181 / #8DB29B / #C97878)
 * deepened to matte obsidian-graphite (#0D0F13) for full-screen boot luminance control.
 */

export const THEMES = Object.freeze({
  dark_graphite: Object.freeze({
    id: "dark_graphite",
    bgCanvas: "#0D0F13",
    bgSurface: "#16191F",
    bgElevated: "#1F242C",
    borderSubtle: "#2E343E",
    borderStrong: "#47505E",
    textPrimary: "#ECEFF3",
    textSecondary: "#A7B0BC",
    textMuted: "#8A94A3",
    accentTitanium: "#94AABB",
    accentWarm: "#D2B484",
    statusOk: "#86B89A",
    statusWarn: "#D9B67A",
    statusError: "#DC8282",
    panicCanvas: "#120D0F",
    panicHeaderBg: "#6E2228",
    panicHeaderText: "#FFFFFF",
    focusRing: "#D2B484",
  }),
  high_contrast: Object.freeze({
    id: "high_contrast",
    bgCanvas: "#000000",
    bgSurface: "#101216",
    bgElevated: "#1B1F26",
    borderSubtle: "#8A95A5",
    borderStrong: "#FFFFFF",
    textPrimary: "#FFFFFF",
    textSecondary: "#E2E7EE",
    textMuted: "#CBD4E0",
    accentTitanium: "#A8D4FF",
    accentWarm: "#FFD666",
    statusOk: "#7CE8A8",
    statusWarn: "#FFD25A",
    statusError: "#FF8F8F",
    panicCanvas: "#000000",
    panicHeaderBg: "#9E1C24",
    panicHeaderText: "#FFFFFF",
    focusRing: "#FFD666",
  }),
});

export const MOTION_TOKENS = Object.freeze({
  directionAAssemblyMs: 520,
  directionBSatinMs: 680,
  directionCIndicatorDelayMs: 120,
  indeterminateCycleMs: 1600,
  reducedPulseCycleMs: 2400,
  crossfadeMs: 160,
  handoffHoldMs: 0, // Architectural invariant: zero artificial delay.
});

export const ANIMATION_DIRECTIONS = Object.freeze([
  "precision_assembly",
  "satin_reveal",
  "minimal_signature",
]);

export const RECOMMENDED_DIRECTION = "satin_reveal";

export const DISPLAY_MODES = Object.freeze(["standard", "diagnostic", "accessible"]);

export const MOTION_MODES = Object.freeze(["normal", "reduced", "static"]);

/**
 * Computes WCAG 2.x relative luminance for an #RRGGBB hex color.
 */
export function relativeLuminance(hex) {
  const clean = hex.replace("#", "");
  const r = parseInt(clean.slice(0, 2), 16) / 255;
  const g = parseInt(clean.slice(2, 4), 16) / 255;
  const b = parseInt(clean.slice(4, 6), 16) / 255;
  const lin = (c) => (c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4);
  return 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
}

/**
 * Computes WCAG 2.x contrast ratio between two #RRGGBB colors.
 */
export function contrastRatio(hexA, hexB) {
  const l1 = relativeLuminance(hexA);
  const l2 = relativeLuminance(hexB);
  const bright = Math.max(l1, l2);
  const dark = Math.min(l1, l2);
  return (bright + 0.05) / (dark + 0.05);
}

export function resolveThemeTokens(themeId, displayMode) {
  if (displayMode === "accessible" || themeId === "high_contrast") {
    return THEMES.high_contrast;
  }
  return THEMES.dark_graphite;
}
