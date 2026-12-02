# Malrynth Boot Experience — Asset & Font Provenance Documentation

**Status:** PROVISIONAL (R0 Host Preview Foundation; coordinated with `docs/operations/ASSET-PROVENANCE.md` and `THIRD_PARTY_POLICY.md`)  
**Owner:** Argon (`feature/boot-experience-r0`)  
**Visual Identity Owner:** Neon (master brand assets pending)  

---

## 1. Branding Ownership & Provisional Substitution Contract

As verified in `RECONCILIATION-REPORT.md`, Neon has not yet committed approved master Malrynth logo SVGs or system icon assets to the repository as of 2026-12-02.

Accordingly:
- All emblem SVG files created in `tools/boot-preview/assets/` are **100% first-party, clean-room, provisional replaceable placeholders** authored directly by Argon for R0 preview and architecture validation.
- Every provisional asset is explicitly tagged `"status": "provisional-argon-r0"` in `tools/boot-preview/assets/assets-manifest.json` and labeled in the preview studio header so provisional branding is **never** mistaken for final Neon-approved branding.
- When Neon publishes approved master SVGs, swapping them into the boot preview requires replacing only the referenced SVG files and updating `assets-manifest.json` (zero renderer architecture changes, because all layout rules consume normalized `viewBox="0 0 128 128"` vector coordinates and semantic CSS variables).

---

## 2. Asset Inventory, Provenance & Memory Estimates

| Asset Path | Status & Origin | Dimensions / Format | File Size (Source) | Expected Early-FB Prebaked Raster Cost |
|---|---|---|---|---|
| `tools/boot-preview/assets/malrynth-emblem-provisional.svg` | `provisional-argon-r0` · 100% first-party hand-authored SVG | `128×128` viewBox, vector (5 precision facets + chamfer bezel) | ~3.4 KiB | At `96×96` 32-bit BGRX/RGBX: `36.0 KiB` raw (~6–9 KiB RLE/indexed); at `128×128`: `64.0 KiB` raw |
| `tools/boot-preview/assets/malrynth-emblem-mono.svg` | `provisional-argon-r0` · 100% first-party monochrome silhouette | `128×128` viewBox, 1-color vector (Accessible High-Contrast & Panic header) | ~1.4 KiB | At `64×64` 1-bit alpha/mask: `512 B`; at `96×96` 1-bit: `1.125 KiB` |
| `tools/boot-preview/assets/malrynth-emblem-small.svg` | `provisional-argon-r0` · 100% first-party optical small-size variant | `32×32` viewBox, simplified stroke weights for `16–40px` rendering (Diagnostic / Panic headers) | ~1.1 KiB | At `32×32` 1-bit mask: `128 B`; 32-bit raw: `4.0 KiB` |
| `core/kernel/src/framebuffer.rs::glyph_8x8` *(existing)* | `ACCEPTED` (M1 early diagnostics, `docs/operations/ASSET-PROVENANCE.md`) | `8×8` monochrome bitmap, 60 uppercase ASCII glyphs | 480 B table in `.rodata` | `480 B` (zero allocation, zero external deps) |

### Licensing & Copyright Verification
- **Third-party visual assets incorporated:** None (`0`).
- **AI-generated raster artwork used as production source:** None (`0`).
- **License obligations added to `THIRD_PARTY.md`:** None (`0`).

---

## 3. Font Architecture & Licensing Strategy

### A. Host Preview Fonts (NOW)
The offline host preview intentionally bundles **zero** redistributed third-party `.ttf`/`.otf`/`.woff2` font files (avoiding both binary bloat under `docs/operations/ARTIFACT-POLICY.md` and unreviewed font redistribution under `THIRD_PARTY_POLICY.md`). Instead, it uses a deterministic cross-platform system-UI font stack with full Latin + Cyrillic coverage on Windows and Linux:

- **UI / Display Stack:** `"Segoe UI Variable", "Segoe UI", "Noto Sans", "Ubuntu", "Cantarell", "DejaVu Sans", system-ui, -apple-system, sans-serif`
- **Monospace / Technical Diagnostics Stack:** `"Cascadia Mono", "Consolas", "JetBrains Mono", "DejaVu Sans Mono", "Liberation Mono", ui-monospace, monospace`
- **Cyrillic Coverage Verified:** Both Windows (`Segoe UI` / `Consolas`) and standard Linux (`Noto Sans` / `DejaVu Sans` / `DejaVu Sans Mono`) include complete Bulgarian Cyrillic glyph coverage (`U+0400..U+04FF`). The preview also tests missing-glyph resilience and long Bulgarian string expansion (`+22%` to `+38%` over English strings) without clipping.

### B. Early Native Kernel / Framebuffer Font Strategy (LATER — M2–M5)
The early kernel must **never** include a runtime SVG parser, PNG/JPEG decoder, or OpenType/TrueType font parser (untrusted parsing in ring 0 violates `docs/ui/TEXT-ARCHITECTURE.md` and `docs/security/THREAT-MODEL.md`).

Instead, early native boot will consume **build-time-validated, compact, static `.rodata` assets**:

1. **Emergency Panic & Serial-Mirror Font:** Retain and extend Malrynth's existing 100% first-party `8×8` (and optional first-party `8×16` high-legibility) monochrome bitmap table for ring-0 panic/exception screens. Memory footprint:
   - ASCII printable (95 glyphs × 16 B): **`1.52 KiB`**
   - Optional Bulgarian Cyrillic subset (66 glyphs × 16 B): **`1.06 KiB`**
   - Total emergency Latin + Cyrillic `8×16` bitmap font: **`2.58 KiB`** in `.rodata` (zero heap, zero parser!).
2. **Pre-baked Boot Emblem Asset:** Build-time offline tool (`tools/` host script, never in kernel) rasterizes Neon's future approved SVG into a deterministic, checksummed palette-indexed (`4-bit` or `8-bit` grayscale + alpha LUT, 16-level satin shading) or `1-bit` monochrome static array for `64px`, `96px`, and `128px` tiers:
   - `96×96` 8-bit grayscale/alpha + 16-entry graphite/titanium LUT: **`9.2 KiB`** raw (~3–4 KiB RLE-compressed), decoded line-by-line into a stack scanline buffer (`384 B`) with zero heap allocation!
3. **Full Desktop Typography (M6 / H4):** Sandboxed user-space font service using reused HarfBuzz-class shaping and FreeType-class rasterization (`docs/ui/TEXT-ARCHITECTURE.md`), with open-licensed system typeface selected jointly with Neon and audited in `THIRD_PARTY.md` prior to bundling.
