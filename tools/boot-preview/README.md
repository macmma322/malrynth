# Malrynth Boot & Recovery Offline Preview (`tools/boot-preview`)

**Status:** R0 Offline Host Preview (Windows & Linux · Zero external runtime dependencies)  
**Owner:** Argon (`feature/boot-experience-r0`)  

## Quick Start (Offline)

```bash
python tools/boot-preview/serve.py --open
```

Then open `http://127.0.0.1:4173/` in any modern browser (Chrome, Edge, Firefox).

## Deterministic URL Parameters (Reproducible QA & Capture)

- `scenario`: `A_fast_boot` .. `J_renderer_unavailable`
- `dir`: `precision_assembly` | `satin_reveal` | `minimal_signature`
- `mode`: `standard` | `diagnostic` | `accessible`
- `theme`: `dark_graphite` | `high_contrast`
- `motion`: `normal` | `reduced` | `static`
- `res`: `640x480`, `800x600`, `1024x768`, `1280x720`, `1920x1080`, `2560x1440`, `3840x2160`, `2560x1080`, `1080x1920`
- `scale`: `1`, `1.25`, `1.5`, `2`
- `lang`: `en` | `bg`
- `chrome`: `0` (hide development studio chrome to inspect exact simulated display)
- `t`: freeze deterministic playback at exact millisecond (e.g. `t=520`)
- `details`: `1` (expand panic/error technical details)

## Automated Tests

```bash
node --test tests/boot-preview/state_machine.test.mjs
python -m unittest discover -s tests/boot-preview -p "test_*.py" -v
```

## Boundaries

- Strictly separated from `core/` production kernel, bootloader, ABI, and panic handler.
- All emblem SVGs are clearly marked `provisional-argon-r0` pending Neon's approved master branding.
- Simulated future milestones (M4–M6) and simulated recovery actions never modify host disks, firmware, or security settings.
