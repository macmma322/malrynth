# Malrynth Boot & Recovery Experience — Visual, Interaction, and Systems Specification

**Status:** PROPOSED (R0 — Offline Host Preview & Architectural Foundation)  
**Owner:** Argon (`feature/boot-experience-r0`, base `e2c6fe5`)  
**Targets:** Host preview (NOW), Minimal native GOP framebuffer renderer (LATER / post-M1F), Offline recovery & accelerated session handoff (FURTHER LATER / M5–M6)  
**Policy Alignment:** `docs/ui/DESIGN-SYSTEM-ARCHITECTURE.md`, `docs/ui/ACCESSIBILITY-ARCHITECTURE.md`, `docs/ui/TEXT-ARCHITECTURE.md`, `docs/graphics/GRAPHICS-STACK.md`, `docs/operations/ENGINEERING-POLICY.md`

---

## 1. Design Intent & Brand Positioning

Malrynth's startup experience introduces an independent, capability-oriented operating system. Its first visual impression must communicate:

- **Precision** — aligned geometry, crisp hairlines, disciplined spacing, honest system telemetry.
- **Reliability** — deterministic fallback from animation to static frame to serial text; never blocks handoff.
- **User ownership** — plain-language diagnostics, transparent recovery controls, zero forced cloud or AI dependencies, explicit confirmation before destructive actions.
- **Calm craftsmanship** — matte graphite surfaces, satin titanium highlights, warm neutral accents, restrained luminance.

### References & Anti-References

- **Design principles drawn from:** precision acoustic/optical hardware instruments (machined chamfered bezels, anodized matte graphite, satin titanium), minimalist workstation firmware/OS boot surfaces that preserve dark-room eye comfort, and clear industrial fault annunciation where color is never the sole indicator.
- **Explicit anti-references (forbidden):** cyberpunk neon outlines, blooming cyan/magenta glows, particle clouds, faux-BIOS "hacking" telemetry scrolls, spinning 3D emblems, Windows-style solid-blue crash screens, fabricated percentage progress bars, or artificial splash-screen holds.

### Material & Semantic Token System

Aligned with Codex's Malrynth USB Creator tonal family (`#171A1F` / `#22262C` / `#E6E9ED` / `#8299AD` / `#D0B181` / `#8DB29B` / `#C97878`) and deepened for full-screen boot luminance control:

| Semantic Token | Standard Dark Graphite | Accessible High-Contrast | Role & Contrast (vs Canvas) |
|---|---|---|---|
| `bg.canvas` | `#0D0F13` | `#000000` | Full-bleed boot canvas; prevents harsh IPS/OLED flash |
| `bg.surface` | `#16191F` | `#101216` | Diagnostic & recovery cards / panels |
| `bg.elevated` | `#1F242C` | `#1B1F26` | Interactive controls, selected recovery items |
| `border.subtle` | `#2E343E` | `#8A95A5` | 1px architectural hairline framing |
| `border.strong` | `#47505E` | `#FFFFFF` | Focus separation, panel rules, table headers |
| `text.primary` | `#ECEFF3` (**16.5:1**) | `#FFFFFF` (**21.0:1**) | Headings, primary status, wordmark |
| `text.secondary` | `#A7B0BC` (**8.7:1**) | `#E2E7EE` (**16.7:1**) | Secondary explanations, stage names |
| `text.muted` | `#8A94A3` (**6.1:1**) | `#CBD4E0` (**13.6:1**) | Technical metadata, timestamps, build IDs |
| `accent.titanium` | `#94AABB` (**8.0:1**) | `#A8D4FF` (**13.4:1**) | Indeterminate activity segment, active stage indicator |
| `accent.warm` | `#D2B484` (**9.9:1**) | `#FFD666` (**14.6:1**) | Keyboard focus ring, keystone chamfer accent |
| `status.ok` | `#86B89A` (**8.9:1**) | `#7CE8A8` (**13.8:1**) | Verified stage (`[OK]` + check glyph) |
| `status.warn` | `#D9B67A` (**10.3:1**) | `#FFD25A` (**14.2:1**) | Recoverable warning (`[WARN]` + triangle glyph) |
| `status.error` | `#DC8282` (**6.9:1**) | `#FF8F8F` (**9.3:1**) | Unsupported hardware / fatal failure (`[FAIL]` + stop glyph) |
| `panic.canvas` | `#120D0F` | `#000000` | Distinct Malrynth dark-graphite panic surface |
| `panic.header` | `#6E2228` | `#9E1C24` | Restrained oxide-crimson top rule with `#FFFFFF` text (**9.8:1+**) |

Every text foreground/background pair is programmatically validated against WCAG 2.2 AA (>= 4.5:1 normal text, >= 3.0:1 large text / non-text graphics) in `tests/boot-preview/test_boot_preview_assets.py`.

---

## 2. Three Boot-Animation Direction Studies

All three directions share the exact same Malrynth emblem geometry (provisional replaceable SVG until Neon delivers the approved master), typography, spacing grid, and graphite/titanium material palette so the brand stays unified.

### Direction A — Precision Assembly
- **Concept:** The emblem forms from its five constituent geometric facets and precision outer chamfer bezel.
- **Choreography:** Outer chamfer ring fades in (0–220ms) while left/right pillars and central apex wedge translate along tight 6–8px axial vectors (`cubic-bezier(0.22, 1, 0.36, 1)`) and lock into 0.5px alignment by 520ms. Zero bounce, zero overshoot, zero particles.
- **Strengths:** Distinctive engineered feel; communicates modular isolation and assembly.
- **Trade-offs:** If boot finishes at 120ms, assembly must abort cleanly; software framebuffer rendering would require multi-sprite compositing or full emblem dirty-rect reblitting (higher early-boot complexity).

### Direction B — Satin Reveal *(Recommended Primary)*
- **Concept:** The complete emblem is present in exact final geometry from frame 0; a restrained directional satin-titanium luminance reveal settles calmly across the brushed facets over 680ms (`cubic-bezier(0.25, 0.1, 0.25, 1)`), accompanied by Direction C's minimal 140×2px bounded hairline activity rail once initialization runs beyond 150ms.
- **Choreography:** Frame 0 displays the full emblem at calm 0.72 matte luminance (never a blank screen); satin specular sheen sweeps gently once across the chamfered titanium surfaces (0–680ms) and settles to static equilibrium. During ongoing work, only the tiny bounded `140×2px` activity rail animates.
- **Strengths:** Highest material craftsmanship and calm maturity; zero geometric motion (ideal for fast-boot interruption and vestibular comfort); frame 0 and settled frame share an identical silhouette; static fallback is visually indistinguishable from the settled state.
- **Trade-offs:** Subtle specular sweep is an accelerated/host-side enhancement — early UEFI GOP software rendering cleanly collapses the sheen to a single pre-baked static raster blit plus the tiny `140×2px` hairline rail.

### Direction C — Minimal Signature
- **Concept:** Full-luminance static emblem appears immediately at frame 0; after 120ms of active work, a razor-thin 140×2px titanium hairline indicator appears underneath.
- **Choreography:** Zero emblem animation; sole animated element is a bounded indeterminate bar (or real determinate bar only when exact byte/unit counts exist).
- **Strengths:** Ultra-low rendering complexity (`560 px` = `2.24 KiB` dirty-rect write per frame on 32-bit GOP framebuffer), instant legibility on sub-200ms NVMe boots, zero risk on slow or ancient hardware.
- **Trade-offs:** Slightly less tactile material storytelling on capable desktop displays than Direction B.

### Comparative Evaluation Matrix

| Criterion | Direction A (Precision Assembly) | Direction B (Satin Reveal) | Direction C (Minimal Signature) |
|---|---|---|---|
| Visual identity | Strong (engineered) | **Strongest (craft + calm authority)** | Clean, understated |
| Perceived responsiveness | Moderate (reads as "still forming" if interrupted early) | **High (complete mark from frame 0)** | **Highest (instant full mark)** |
| Rendering complexity (software FB) | High (multi-part transforms/alpha) | **Low (1 static blit + 140×2px dirty rect)** | **Lowest (1 static blit + 140×2px dirty rect)** |
| Accessibility & vestibular safety | Moderate (requires displacement strip in reduced-motion) | **High (zero translation; smooth settle)** | **Highest (minimal/static)** |
| Scalability (640×480 to 4K) | Good (vector) | **Excellent (stable silhouette)** | **Excellent (stable silhouette)** |
| Static fallback quality | Good (settled frame) | **Identical to settled frame** | **Identical by definition** |
| Framebuffer suitability | Poor for early M1–M4 software FB | **Excellent (gracefully drops sheen in SW)** | **Native fit for early SW FB** |
| Maintainability | Medium (per-part keyframes) | **High (single asset + optional sheen)** | **Highest** |
| Fast & slow boot compatibility | Fast boot interrupts assembly | **Seamless at 50ms and at 60s** | **Seamless at 50ms and at 60s** |

### Recommendation
**Adopt Direction B (Satin Reveal) as the primary Malrynth visual direction**, explicitly combining:
1. **Direction B's** stationary satin-titanium material presence and gentle single-pass entrance settle (host preview / future M6 accelerated compositor).
2. **Direction C's** immediate frame-0 silhouette legibility and bounded `140×2px` hairline activity rail (directly portable to early software GOP framebuffer rendering with a single static emblem blit).
3. **Direction A** retained in the preview studio as an explored study and comparative benchmark.

---

## 3. Adaptive Boot Sequence Architecture

The visual sequence is **strictly reactive** to authoritative OS boot events (`BOOT-EVENT-CONTRACT.md`):

1. **Firmware Handoff (`firmware_handoff`):** Malrynth never claims control of the motherboard OEM splash. The first Malrynth frame draws only after `ExitBootServices` + validated GOP framebuffer mapping (`MappedFramebuffer` in `core/kernel/src/framebuffer.rs`).
2. **Initial Static State (`initial_static`):** Emblem + optional wordmark on matte graphite (`#0D0F13`). Requires **zero** animation, zero reliable timer, zero complex font engine, and zero input drivers.
3. **Initialization (`initializing`):** When monotonic timing (e.g., Local APIC verified) is available and motion is enabled, runs the selected subtle animation. Boot duration never alters correctness.
4. **Honest Startup Progress:**
   - **Current verified kernel stages (`e2c6fe5`):** `preparing_startup` (`malboot` ABI v3), `initializing_memory` (`MALRYNTH_M1A_MEMORY_OK` + `MALRYNTH_M1B_VMEM_OK`), `initializing_exceptions` (`MALRYNTH_M1C_EXCEPTIONS_OK`), `initializing_time` (`MALRYNTH_M1D_LOCAL_TIMER_OK`), `initializing_interrupts` (`MALRYNTH_M1D_IOAPIC_OK` + `MALRYNTH_M1E_MADT_OK`).
   - **Future simulated stages (explicitly tagged `SIMULATED — FUTURE MILESTONE` in preview):** `preparing_devices` (M4), `starting_services` (M5), `preparing_desktop` (M6). Never presented as implemented kernel capabilities.
5. **Ready State (`ready`):** Upon `handoff_ready` (`MALRYNTH_M0_BOOT_OK` today; future session compositor ready in M6), transitions **immediately** (0ms artificial hold). If boot finishes in 60ms, animations are cancelled immediately without blocking handoff.
6. **Diagnostic / Renderer Fallback (`renderer_unavailable`):** If GOP is absent, unmapped, or fails validation (`FramebufferError::*`), kernel boot continues unimpeded and emits canonical structured diagnostics over serial (`COM1` / UART), verified in Scenario J.

---

## 4. Progress Indicators & Motion Contract

### Progress Types
- **Indeterminate (default during kernel/service init):** Bounded `140×2px` titanium hairline rail with a smooth low-contrast sliding segment (`1600ms` monotonic cycle) when motion is `normal`, gentle static-position low-frequency pulse (`2400ms`, zero translation) when `reduced`, or static crisp `[WAIT]` emblem badge when `static`. Never implies a percentage.
- **Determinate (strictly gated):** Rendered **only** when the event stream supplies `progress: { completed, total, unit }` with `total > 0` and `0 <= completed <= total` (e.g., future integrity verification or package restore). Never fabricated from elapsed time or milestone count.
- **Stage-based:** Hidden in default Standard Mode (calm single-line status only); fully visible in Diagnostic Mode and Accessible Mode showing `[OK]`, `[ACTIVE]`, `[SKIP]`, `[WARN]`, `[FAIL]` states.

### Motion Rules & Early Software vs Accelerated Matrix

| Effect | Normal (Host / M6 GPU) | Reduced Motion | Static Mode | Early Software GOP FB (LATER) |
|---|---|---|---|---|
| Emblem satin sheen | Single 680ms pass | Disabled (final frame) | Disabled | Disabled (pre-baked static raster) |
| Precision Assembly translation | 520ms axial lock | Opacity-only 180ms | Disabled | Not used |
| Indeterminate 140×2px rail | Smooth elapsed-time sweep | Gentle 2.4s opacity pulse (no motion) | Static bar + status text | Bounded 140×4px dirty-rect fill at <=15 Hz |
| Mode / view transitions | 160ms opacity crossfade | Instant (0ms) | Instant (0ms) | Instant full-region redraw |
| Blur / dynamic shadow / particles | **Forbidden** | **Forbidden** | **Forbidden** | **Forbidden** |

- **No artificial boot delay.** Zero minimum splash duration.
- **Monotonic timing only** (`performance.now()` on host; Local APIC monotonic clock on native). Absence of reliable timing falls back automatically to static mode.
- **Zero flashing** (no transitions > 3 Hz, no high-luminance strobe).

---

## 5. Presentation Modes

1. **Standard Mode (`standard`):** Calm default user view — centered emblem, understated wordmark, bounded activity rail, single concise current-stage caption (and subtle non-alarming warning banner only if a recoverable warning occurs).
2. **Diagnostic Mode (`diagnostic`):** Split architectural layout — top status strip (kernel version `0.0.1-dev`, build identity `ABI-V3 RELEASE`, boot ABI `v3`, active mode), left structured stage ledger (real `MALRYNTH_*` markers vs clearly labeled simulated future stages, timestamps, warnings, hardware qualification capability checklist), right bounded raw serial diagnostic stream. Designed for future keyboard toggle (`F2` / `Esc` once M4 input drivers exist; explicitly noted as preview-only until input path is implemented).
3. **Accessible Mode (`accessible`):** High-contrast obsidian/white palette (`>= 13.6:1` text contrast), enlarged typographic scale (`1.25x` base multiplier, stackable with user text scale up to `200%`), reduced/disabled motion by default, explicit textual + geometric status prefixes (`[OK]`, `[ACTIVE]`, `[WARN]`, `[FAIL]`) on every stage and banner, and uncluttered linear vertical reading order.

---

## 6. Startup Outcomes, Failure Hierarchy, and Kernel Panic Design

### Outcome Hierarchy

| Severity | Visual Cue (Color + Symbol + Text) | Startup Continuation | Example |
|---|---|---|---|
| **Info** | Titanium `[INFO]` `i` | Continues normally | Hardware feature notice |
| **Recoverable Warning** | Warm amber `[WARN]` `!` | Continues with degraded/optional feature; warning retained in diagnostics | Optional peripheral / non-essential service unavailable (simulated future scenario) |
| **Unsupported Hardware** | Oxide red `[UNSUPPORTED]` `×` | Halts safely (never fakes success) | Missing Local APIC / `LA57` 5-level paging / missing `NX` bit (`CpuLacksLocalApic` / `UnsupportedHardware`) |
| **Fatal Startup Failure** | Oxide red `[FATAL]` `■` | Halts safely; static layout, no animation dependency | Critical memory-map validation or page-table initialization failure |
| **Kernel Panic** | Oxide top rule + dark graphite `[PANIC]` | Terminal emergency presentation | Unhandled CPU exception (`#PF`, `#GP`, `#DF` on `IST1`) or Rust `#[panic_handler]` |

### Unsupported Hardware Rules
- States exact missing hardware capability, error identifier (e.g., `ERR_HW_NO_LAPIC` / `MALRYNTH_M0_BOOT_FAIL`), available technical evidence, and safe next steps (verify hardware compatibility or firmware update).
- **Never** advises casually disabling Secure Boot or security features, and never promises that changing a firmware toggle will resolve incompatible silicon.

### Malrynth Kernel Panic Visual Design & Emergency Constraints
- **Visual Identity:** Distinct dark-graphite panic canvas (`#120D0F`) crowned by a crisp, restrained oxide-crimson structural bar (`#6E2228`) with the monochrome Malrynth emblem, clear heading (`Fatal System Error`), human-readable failure category (e.g., `Kernel Page Fault (#PF)`), error code, build identity (`0.0.1-dev · ABI-V3 RELEASE`), active boot stage, concise safe recovery guidance, and diagnostic reference code.
- **Progressive Technical Disclosure:** Ordinary users see the clear summary first. Register dump (`RIP`, `CR2`, `RSP`, `RFLAGS`, error code bits) and stack trace live in a clearly bounded collapsible/secondary technical details panel (in preview, toggleable via keyboard; in native early panic, emitted simultaneously to `COM1` serial console and compact lower-band framebuffer text).
- **Mandatory Future Native Panic Renderer Constraints (aligned with `core/kernel/src/framebuffer.rs` & `core/kernel/src/main.rs`):**
  - **Zero heap allocation** (`LineBuf<N>` stack-only formatting).
  - **Zero dependency** on normal startup animation, timers, user-space services, networking, or AI.
  - **Lock-free / one-shot reentrancy guard** (`PANIC_IN_PROGRESS` + `FB_FATAL_CLAIMED` atomics; nested fault aborts framebuffer draw and logs `KERNEL PANIC (NESTED)` to serial).
  - **Post-`CR3` MMIO validation only** (`FB_MMIO_READY` release/acquire fence; never dereference stale firmware identity pointers).
  - **Bounded rendering** (fixed maximum line/character count, checked `pixel_index` bounds, direct `WriteThrough` writes).
  - **Independent serial fallback** (serial writes precede framebuffer drawing so a display failure never silences crash evidence).

---

## 7. Offline Future-State Recovery Experience (Simulated Concept)

Explicitly labeled **FUTURE-STATE RECOVERY PREVIEW (SIMULATED — M5/H3 TARGET)** so it is never confused with current M1D kernel capability.

### Recovery Actions & Availability Honesty

| Action | Availability Status in R0 Preview | Safety Classification |
|---|---|---|
| Continue normal startup | Simulated (safe) | Default safe focus option |
| Restart system | Simulated (safe) | Safe, non-destructive |
| View startup diagnostics | Interactive in preview (read-only) | Safe, preserves full event log |
| Boot with reduced functionality | Simulated — requires M5 service manager | Safe diagnostic mode |
| Select previous known-good configuration | Simulated — requires M5 transactional snapshots | Safe, data-preserving |
| Inspect hardware compatibility | Interactive read-only mock profile (aligned with `hardware.py` schema) | Safe, offline, zero telemetry |
| Review update history | Simulated — requires M5 package transaction log | Safe, read-only |
| Verify system integrity | Simulated — demonstrates real determinate progress bar (`blocks verified / total`) | Safe, read-only |
| Restore previous system state | **Unavailable / Locked (requires M5 + explicit authorization)** | Data-impacting — never preselected |
| Recovery terminal | **Unavailable / Locked (requires M4 input + M5 shell)** | Privileged — explicitly unavailable |
| Shut down | Simulated (safe) | Safe |

### Recovery Safety Principles Enforced
- Destructive or state-mutating actions are **never** focused or selected by default and are visibly marked `[LOCKED / UNAVAILABLE]` or gated behind explicit two-step confirmation naming exact consequences.
- Personal data is never uploaded automatically; recovery operates 100% offline with zero AI or cloud dependency.
- Security policies (Secure Boot, W^X, IOMMU, capability confinement) are never silently weakened.

---

## 8. Display Resolutions, Aspect Ratios, and Scaling Constraints

Logical layout solver (`tools/boot-preview/src/layout.mjs`) derives all geometry from `(width, height, textScale)` with zero single-resolution hardcoding:

| Resolution | Aspect | Layout Tier | Safe Margin | Emblem Size | Notes |
|---|---|---|---|---|---|
| `640 × 480` | 4:3 | `compact` | `24px` | `64px` | Single-column diagnostic/recovery stack; panic hides verbose register dump behind summary |
| `800 × 600` | 4:3 | `compact` | `32px` | `76px` | Clean comfortable spacing at 100%–125% text scale |
| `1024 × 768` | 4:3 | `standard` | `40px` | `88px` | Balanced desktop XGA baseline |
| `1280 × 720` | 16:9 | `standard` | `44px` | `92px` | Widescreen HD; matches QEMU 1280×800 GOP testing envelope |
| `1920 × 1080` | 16:9 | `comfortable` | `64px` | `112px` | Primary desktop Full HD reference |
| `2560 × 1440` | 16:9 | `spacious` | `80px` | `136px` | High-density QHD; max content measure capped (`1080px`) so lines never over-stretch |
| `3840 × 2160` | 16:9 | `uhd` | `112px` | `176px` | 4K UHD; logical 2x UI scale prevents microscopic text |
| `2560 × 1080` | 21:9 | `ultrawide` | `72px` | `112px` | Centered optical column (`max-width: 1120px`); avoids edge-to-edge text sprawl |
| `1080 × 1920` | 9:16 | `portrait` | `48px` | `104px` | Vertical stack layout; diagnostic/recovery panels flow top-to-bottom cleanly |

### Early Boot Input Availability Note
- **Before `ExitBootServices`:** UEFI `SimpleTextInputProtocol` / `SimpleTextInputExProtocol` is available inside `malboot` (suitable for an eventual early boot menu or diagnostic-mode hotkey before kernel handoff).
- **After `ExitBootServices`:** Firmware input protocols are permanently terminated. Until Malrynth implements native PS/2 or USB HID input drivers (M4/H2), the early kernel has **no keyboard input**. Therefore, post-handoff presentation must be 100% self-sufficient without requiring user keypresses (boot flags/mode selection passed via future `BootInfo` fields or automatic serial+framebuffer diagnostic display on failure).
