# Malrynth Boot Experience — Performance Engineering & Integration Roadmap

**Status:** PROPOSED (R0)  
**Owner:** Argon (`feature/boot-experience-r0`, aligned with `docs/roadmap/MASTER-ROADMAP.md`)  

---

## 1. Performance Engineering Principles

Boot visuals exist to inform and reassure the user; they must **never** add latency to startup or compete with kernel initialization for CPU/memory bandwidth.

### Core Rules
1. **Elapsed-time monotonic motion:** All animations compute state from `now - startTime` rather than incrementing per-frame counters (immune to 30 Hz, 60 Hz, 120 Hz, or stalled software framebuffers).
2. **Bounded dirty-region updates:** Early software framebuffer rendering must never redraw the entire screen per frame. After initial clear + single static emblem blit, active indeterminate progress updates **only** the `140×4 px` rail (`560 px` = `2,240 bytes` per frame on 32-bit GOP).
3. **Zero expensive effects:** Real-time Gaussian blur, dynamic drop shadows, procedural particle fields, runtime SVG/PNG decoding, and per-frame font rasterization are banned from early boot.
4. **Automatic degradation:** Static mode performs exactly one draw pass (0 ongoing CPU). If no reliable monotonic timer exists, animation is disabled automatically.

---

## 2. Host Preview Measurements vs Proposed Native Budgets

> **Honesty rule:** Host browser preview measurements are **never** presented as native kernel performance. They validate only that the preview itself is lightweight, leak-free, and free of layout thrashing.

### A. Measured Host Preview Performance (Windows 11, Local Chromium Headless CDP)
*Measured verbatim via `node tools/boot-preview/capture_evidence.mjs` across 60 deterministic elapsed-time animation frames at `1280×720` (Direction B — Satin Reveal, Standard Mode):*

- **DOM node count (Standard Mode viewport):** `62` nodes.
- **Asset payload (total HTML + CSS + ES modules + 3 SVGs + 2 JSON locales):** `~88 KiB` uncompressed (zero third-party bundles, zero external network fetches).
- **Per-frame update latency (60 frames):** `min = 0.200 ms`, `avg = 0.345 ms`, `p95 = 0.500 ms`, `max = 0.600 ms`.
- **Layout & style thrashing delta across 60 frames:** `LayoutCount delta = 1`, `RecalcStyleCount delta = 1` (pure SVG transform/opacity updates; zero per-frame layout reflows).
- **Host browser JS heap used:** `14.04 MiB` (`14,718,840 B`, browser engine baseline + preview studio).
- **Overflow audit (30 deterministic captures across 640×480..3840×2160, EN + BG):** `0` horizontal overflows; `0` vertical overflows on all standard 720p/1080p/4K/ultrawide/portrait views (expected vertical scroll only on `640×480` panic and `150%` magnified accessible Bulgarian error view).
- **Sanitized machine-readable summary:** `docs/ui/boot-experience/EVIDENCE-MANIFEST.json`.

### B. Proposed Native Early-Boot Framebuffer Budgets (`WriteThrough` Linear MMIO, No GPU)

These are **proposed engineering budgets** (unmeasured on native hardware until LATER native renderer implementation):

| Metric | Proposed Budget (1080p `1920×1080×4`) | Proposed Budget (4K `3840×2160×4`) | Rationale |
|---|---|---|---|
| Static asset `.rodata` footprint | `<= 16 KiB` (emblem + 8×16 Latin/Cyrillic glyphs) | `<= 24 KiB` (adds 128px/176px emblem tier) | Fits comfortably inside L1/L2 cache and M1B 2 MiB bootstrap span |
| Dynamic heap allocation | **`0 B`** (mandatory for panic & early boot) | **`0 B`** | Stack-only scanline buffers (`<= 1 KiB`) |
| Initial full-screen clear (`1920×1080×4` = 7.91 MiB) | `<= 12 ms` (single `WriteThrough` / WC pass) | `<= 48 ms` (or WC PAT optimization researched) | Drawn once at firmware handoff; never repeated per frame |
| Single static emblem blit (`112×112×4` = 49 KiB) | `<= 0.5 ms` | `<= 1.2 ms` (`176×176×4` = 121 KiB) | Drawn once; static fallback complete immediately |
| Per-tick indeterminate rail dirty rect (`140×4×4` = 2.24 KiB) | `<= 0.05 ms` at `<= 15–30 Hz` | `<= 0.15 ms` (`280×6×4` = 6.7 KiB) | `< 0.2%` CPU utilization; zero full-screen redraws |
| Panic banner + summary draw | `<= 4 ms` (bounded header + text region) | `<= 12 ms` | Must complete deterministically before halting CPU |
| Total artificial splash hold | **`0 ms`** | **`0 ms`** | `handoff_ready` cancels presentation immediately |

### C. Framebuffer Bandwidth Reality Check
At `3840×2160×32bpp`, one full framebuffer is `33.18 MiB`. On uncached (`UC`) or `WriteThrough` (`WT`) PCIe BAR MMIO without Write-Combining (`PAT WC`), full-screen 60 Hz redraws would require `~1.99 GiB/s` — guaranteed to stall early boot! That mathematical reality is the primary architectural reason why:
1. **Direction B (static emblem) + Direction C (tiny dirty-rect rail)** was chosen over full-screen animations.
2. **PAT Write-Combining (`WC`)** for framebuffer MMIO (currently `WriteThrough` in `core/kernel/src/framebuffer.rs`) is flagged below as a targeted **RESEARCH** item before scaling animated native graphics to 4K displays.

---

## 3. Bounded Future Integration Roadmap

Aligned strictly with Malrynth's canonical dependency-gated horizons (`docs/roadmap/MASTER-ROADMAP.md` — H0–H11, M0–M7). No arbitrary calendar dates are invented.

### NOW (R0 — Delivered on `feature/boot-experience-r0`)
- Offline cross-platform host preview (`tools/boot-preview/`) with all 3 animation studies, 3 display modes, 10 scenarios (A–J), EN/BG localization, 9 resolution profiles, and deterministic capture.
- Renderer-independent boot event contract and deterministic state machine (`src/event_contract.mjs`).
- Provisional replaceable Malrynth emblem SVGs + Neon swap-in manifest.
- Automated state-machine, localization, contrast, and asset validation tests.
- Actual Chromium screenshots, animated GIF recordings, and host performance telemetry.

### LATER (Post-M1F / H1–H2, gated on M1D/M1F merge & Neon master assets)
- **Prerequisite gates:** Merge of M1B–M1F to `main`; maintainer sign-off on `ADR-0007`; Neon-approved master emblem SVG; ADR for any `BOOT_ABI_VERSION` extension (e.g., passing boot display-mode preference from `malboot`).
- **Scope:**
  - Build-time offline rasterizer converting Neon's approved SVG into bounded `.rodata` indexed/1-bit assets.
  - Minimal native static emblem + bounded `140×4px` hairline progress renderer inside a dedicated framebuffer presentation module (zero heap, checked `FramebufferGeometry`, respects stride & `BGRX8888`/`RGBX8888`).
  - Wire real `MALRYNTH_M1*` boot stages directly to the presentation state machine without altering kernel initialization order.
  - Upgrade native `render_fatal_banner` / `render_panic_banner` visual hierarchy to Malrynth's graphite/oxide panic design (preserving zero-alloc, `FB_FATAL_CLAIMED`, and serial-first guarantees).
  - Pre-`ExitBootServices` UEFI keyboard hotkey in `malboot` (`F2` for Diagnostic Mode) once ABI extension is approved.

### FURTHER LATER (H3 / M5 — Command-line OS & H4 / M6 — Graphical Platform)
- **Prerequisite gates:** M4 real hardware drivers (USB HID/PS/2 keyboard, NVMe storage, IOMMU); M5 VFS, package transactions, and offline snapshot rollback; M6 Vulkan-first compositor (`docs/graphics/GRAPHICS-STACK.md`) and sandboxed text stack (`docs/ui/TEXT-ARCHITECTURE.md`).
- **Scope:**
  - Real offline recovery environment (M5) backed by actual transactional snapshots, integrity verification (determinate progress), and read-only hardware diagnostics.
  - Accelerated compositor session handoff (M6) implementing Direction B's smooth satin sheen and seamless transition from early boot surface to login/desktop session.
  - Optional post-session user greeting (only after user-space authentication and optional intelligence services genuinely exist — never in early boot or recovery).

### RESEARCH (Open Technical Investigations)
1. **Early software-rendering bandwidth & PAT `Write-Combining` (`WC`):** Benchmark `WT` vs `WC` MMIO writes on physical Haswell/modern UEFI GOP hardware at 1080p and 4K, ensuring ADR-0006/ADR-0007 cache-aliasing invariants remain strictly enforced.
2. **Compact first-party Latin + Cyrillic `8×16` bitmap glyph set:** Clean-room design and legibility testing on 4:3 (640×480) through 4K displays.
3. **Emergency renderer fault isolation:** Formal review of double-fault (`IST1`) stack consumption during panic framebuffer rendering (`<= 2 KiB` stack budget).
4. **Hardware-specific GOP quirks:** Unaligned physical bases (already handled by `PhysicalFramebuffer::intra_page_offset`), non-width strides (`stride_px > width`), `BitMask` pixel formats, and multi-monitor primary display selection.
5. **Reliable early input handoff:** Pre-`ExitBootServices` UEFI key polling vs M4 post-boot USB HID/PS/2 input latency and accessibility switch-access compatibility.
6. **Secure recovery authorization:** Defining physical-presence / credential gating for destructive recovery actions in M5 without weakening Secure Boot or capability confinement.

---

## 4. Known Limitations & Dependencies

- **Provisional visual branding:** Emblem SVGs await Neon's approved master assets.
- **Host preview vs native rendering:** Host preview runs in standard browser engines (DirectWrite/Skia/FreeType + CSS/SVG); native kernel framebuffer rendering will use pre-baked raster bitmaps and first-party bitmap fonts with no CSS/SVG engine.
- **Simulated future states:** M4–M6 boot stages (devices, services, desktop handoff), hardware compatibility inspection data, and all recovery actions are explicitly simulated in R0.
- **Platform verification gap:** Screenshots, GIFs, and tests in this assignment were executed on Windows 11 (Node 24, Python 3.14, Chromium/Edge, FFmpeg). Native Linux browser rendering and physical bare-metal UEFI GOP hardware rendering remain unverified in this session.
- **No kernel changes:** Production `core/` remains 100% unmodified per Section 22 boundaries.
