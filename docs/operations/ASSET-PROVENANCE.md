# First-Party Font and Diagnostic Asset Provenance

**Status:** ACCEPTED for M1 early diagnostics.

## Embedded early-boot 8x8 bitmap font (`core/kernel/src/framebuffer.rs`)

- **Asset:** `malrynth_kernel::framebuffer::glyph_8x8` (60 uppercase ASCII, digit, and punctuation
  8x8 monochrome glyph bitmasks).
- **Origin:** 100% first-party clean-room hand-authored numeric bitmasks written directly in source
  for Malrynth's non-allocating UEFI GOP boot and fatal-exception console.
- **External dependencies or copied tables:** None. No third-party bitmap font (`VGA`, `IBM`,
  `Terminus`, `Unscii`, `PSF`, or `TTF`) was copied or converted.
- **License impact:** Zero third-party obligations (`THIRD_PARTY.md` unchanged; complies with
  `docs/legal/LICENSING-STATUS.md` and `THIRD_PARTY_POLICY.md`).
- **Scope:** Early diagnostic console only (M1–M5). Full Unicode text shaping, OpenType fonts, and
  anti-aliased rasterization belong to L5/M6 (`docs/ui/TEXT-ARCHITECTURE.md`).
