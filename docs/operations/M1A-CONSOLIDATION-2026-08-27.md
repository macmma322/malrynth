# M1A Consolidation Record — 2026-08-27

**Type:** operational consolidation record. Not an architecture document.
**Operation:** verify the already-completed remote fast-forward, validate the exact `main`
tree locally, reconstruct the canonical workspace, and retire only worktrees that pass the
preservation gate. This pass did **not** merge or move `main`.

> **Tracked-tree note.** This file is deliberately left **untracked**. The consolidation
> contract required `main` to end **exactly** at `e2732a4`, so no commit was created on top
> of the reviewed tree. Promoting this record — and the backlog entries in sections 7 and 8 —
> into tracked planning documents is a follow-up commit that requires founder approval,
> because it necessarily moves `main` off `e2732a4`.

---

## 1. Current remote state

| Ref | Required | Observed | Result |
|---|---|---|---|
| `origin/main` | `e2732a4fd54a072f06762cfc077a681c696f53b3` | same | match |
| `origin/integration/m1a-final` | `e2732a4fd54a072f06762cfc077a681c696f53b3` | same | match |
| refs identical | yes | yes | match |
| previous `main` (`7a421b4e86cdb9114bf2657536a3643c50e2558d`) ancestor of current `main` | yes | yes | fast-forward verified |

`git fetch --all --tags --prune` completed before these checks. No remote tip differed.

## 2. Worktree inventory at the start of this verification pass

Reference for ancestry: `origin/main = e2732a4`.

| Path | Branch | HEAD | Clean | Upstream | Ahead/Behind | Ancestor of `origin/main` | Remote counterpart |
|---|---|---|---|---|---|---|---|
| `D:\Malrynth` | `main` | `e2732a4` | tracked clean; `.omc/` and this record untracked | `origin/main` | 0/0 | yes | `origin/main` at same SHA |
| `D:\Malrynth-Codex-PreM1-Review` | `review/pre-m1-security` | `b1e4daa` | yes | none | — | **no** | **none** |

Worktree count before: **2**. Earlier cleanup had already reduced the historical set from 15
to these two; this pass did not reconstruct or repeat those removals.

### Local-only state classified and preserved

* `D:\Malrynth\.omc\` — untracked, **not** git-ignored, 141 KiB. Agent-orchestration state,
  not Git project content. Preserved; never staged, never committed.
* `D:\Malrynth\docs\operations\M1A-CONSOLIDATION-2026-08-27.md` — this operational record,
  deliberately untracked so canonical `main` remains at the reviewed SHA.
* No untracked content exists in `D:\Malrynth-Codex-PreM1-Review`.

## 3. Already-completed remote fast-forward

* Previous `main`: `7a421b4e86cdb9114bf2657536a3643c50e2558d`.
* Reviewed M1A candidate: `e2732a4fd54a072f06762cfc077a681c696f53b3`.
* Current `origin/main`: `e2732a4fd54a072f06762cfc077a681c696f53b3`.
* Merge type: fast-forward, verified because `7a421b4` is an ancestor of `e2732a4`.
* This verification session performed no merge, push, reset, synthetic merge, or ref movement.

## 4. Validation performed against `main` itself

Executed in `D:\Malrynth` with `HEAD = e2732a4`. Not inherited from branch validation.

| Area | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| clippy — ABI (host, `--all-targets`, `-D warnings`) | pass |
| clippy — loader (`x86_64-unknown-uefi`) | pass |
| clippy — kernel (`x86_64-unknown-none`) | pass |
| clippy — kernel `--features panic-test` | pass |
| ABI unit tests | 5 passed / 0 failed |
| Loader memory-map tests | 6 passed / 0 failed |
| M1A kernel host tests | 11 passed / 0 failed |
| Windows tooling suite (`unittest discover`) | **67 tests, OK** (discovered, not hard-coded) |
| `doctor` | **BUILD READY: YES / BOOT READY: YES** |
| Native Windows build | loader 42496 B (PE32+), kernel 328536 B (ELF64 ET_EXEC) |
| Structural artifact verification | pass — PE/COFF and ELF64 `ET_EXEC` validated |
| Normal QEMU boot | 3/3, `MALRYNTH_M0_BOOT_OK` (2.68 s / 2.56 s / 2.51 s) |
| Panic path | pass — panic reached, source location, message, backtrace header, failure marker, **success marker absent**, multiple frames, plausible frame chain, symbolizer-bound kernel SHA-256 `3a92e06678e254ffbf1efe3e6b3b8a6e94ff7256a9d9ad1a0f3e75d780246348`, symbolization resolved |
| Panic artifact isolation / cleanup | pass — built into an isolated temp ESP; no `malrynth-panic-*` temp directories left behind |
| Reproducibility | pass (`test_reproducible_across_directories`, included in the 67-test discovered suite) |
| Linux CI on `main` @ `e2732a4` | success (run 33057971709) |
| Windows native M0 CI on `main` @ `e2732a4` | success (run 33057971648) |

### M1A RAM matrix

Every run asserted both `MALRYNTH_M0_BOOT_OK` and `MALRYNTH_M1A_MEMORY_OK`.

| Guest RAM | Result |
|---|---|
| 512 MiB | 3/3 pass |
| 1 GiB | 3/3 pass |
| 4 GiB | 3/3 pass |

### Memory-map negative contract

All five classes are asserted by green tests:

| Contract | Mechanism |
|---|---|
| exact capacity accepted | `preflight_accepts_a_map_that_still_fits_with_headroom` |
| oversized rejected | `rejects_input_larger_than_handoff_capacity`; `MapError::TooManyInputRegions`, `MapError::EndpointCapacity`, `MapError::OutputCapacity` |
| arithmetic overflow rejected | `rejects_byte_and_end_overflow`, `preflight_addition_cannot_wrap`; `MapError::AddressOverflow`, `MapError::AlignmentOverflow` |
| missing map fatal | `MapError::Empty` — asserted by `canonical(&[]) == Err(MapError::Empty)` |
| no usable RAM fatal | `MapError::NoUsableMemory` — asserted in `hostile_map_validation_and_alignment` and `one_frame_and_no_allocatable_memory` |

### Hygiene

| Check | Result |
|---|---|
| `git diff --check` (worktree, and across all 48 merged commits) | clean |
| Secret scan (tracked content) | no credential-shaped signatures or forbidden credential filenames detected |
| Tracked build-output scan | none; the only lexical path match is the source script `tools/build` |
| Machine-specific paths in code / build / config / tests | none; two non-research matches are explanatory documentation examples only |
| Machine-specific paths in `research/` | present, expected — verbatim diagnostic transcripts in historical research records, not build inputs |

## 5. CRLF — false debt retired

**There is no repository CRLF debt.**

Independent verification: every tracked blob was read from the object database and its CR
bytes counted.

* Tracked files scanned: **196**
* Files containing any `CR` byte: **0**

The earlier report was a scanner artifact. `grep -c $'\r'` was interpreted as an
empty-pattern match in that environment, which matches every line and therefore reports a
non-zero count for every file.

`git add --renormalize .` was **not** run and must **not** be run.

No claim requiring CRLF renormalization exists anywhere in the tracked tree. The
CRLF-related matches that do exist are the *preventive* configuration that keeps the
repository at zero CR bytes, and are correct as written:

* `.gitattributes` — `* text=auto eol=lf`
* `docs/operations/DEVELOPMENT-ENVIRONMENT.md` — documents `core.autocrlf=false`, `core.eol=lf`
* `tools/bootstrap`, `discovery.py`, `doctor.py` — set and report that configuration
* `core/kernel/src/serial/mod.rs` — translates newline to CRLF for terminal rendering; unrelated to storage

## 6. Worktree cleanup

### Current verification pass

| Path | Classification | Preservation proof | Action in this pass |
|---|---|---|---|
| `D:\Malrynth` | E — active canonical | `main` and `origin/main` are identical at `e2732a4`; tracked tree clean | retained; `.omc/` and this report preserved |
| `D:\Malrynth-Codex-PreM1-Review` | F — investigate | clean, but `b1e4daa` is not reachable from `origin/main`, has no upstream, and has no remote counterpart | retained; removal forbidden because the commit is local-only |

No worktree qualified for removal during this pass. `git worktree prune` was run and the
two registered worktrees remained. No dirty worktree or unmerged commit was lost.

### Historical cleanup completed before this verification pass

The table below records removals already completed during the earlier consolidation work. It
is retained as operational provenance; this session did not repeat those actions.

Removal gate — **all** conditions required, evaluated per worktree at removal time against
`main = e2732a4`:

1. worktree clean, **and**
2. branch has a preserved Git reference, **and**
3. either the branch HEAD is an ancestor of `main`, **or** the branch is intentionally
   preserved on origin as research / review / handoff history.

`git worktree remove` was used without `--force`. No branch was deleted, locally or remotely.

| Path | Branch | HEAD | Class | Preservation proof | Action |
|---|---|---|---|---|---|
| `D:\Malrynth` | `main` | `e2732a4` | E — active canonical | — | **retained** |
| `D:\Malrynth-Claude-H05` | `docs/platform-foundation` | `3428b5b` | A — merged implementation | ancestor of `main` + on origin | removed |
| `D:\Malrynth-Codex-H05-Evidence` | `fix/h05-validated-windows-evidence` | `a15a0ca` | B — review / validation history | ancestor of `main` + on origin | removed |
| `D:\Malrynth-Codex-M1A` | `feature/m1a-physical-memory` | `29ec8e8` | A — merged implementation | ancestor of `main` + on origin | removed |
| `D:\Malrynth-Codex-M1A-Final` | `integration/m1a-final` | `e2732a4` | A — merged implementation | is `main` + on origin | removed |
| `D:\Malrynth-Codex-NativeBoot` | `fix/windows-native-boot-validation` | `d208d38` | B — review / validation history | ancestor of `main` + on origin | removed |
| `D:\Malrynth-Codex-PreM1` | `integration/pre-m1-foundation` | `0f25552` | A — merged implementation | ancestor of `main` + on origin | removed |
| `D:\Malrynth-Codex-PreM1-BootFix` | `fix/pre-m1-boot-reporting` | `635c585` | A — merged implementation | ancestor of `main` + on origin | removed |
| `D:\Malrynth-Codex-PreM1-Fixed` | `review/pre-m1-gate-reconciled` | `46d57a2` | B — review history | not an ancestor; preserved on origin at the same SHA | removed |
| `D:\Malrynth-Codex-PreM1-Fixes` | `fix/pre-m1-correctness-blockers` | `3468d40` | B — review history | not an ancestor; preserved on origin at the same SHA | removed |
| `D:\Malrynth-Codex-PreM1-Followups` | `fix/pre-m1-review-followups` | `b42c080` | A — merged implementation | ancestor of `main` + on origin | removed |
| `D:\Malrynth-Codex-PreM1-Review` | `review/pre-m1-security` | `b1e4daa` | **F — investigate** | **gate failed** — neither an ancestor of `main` nor present on origin | **retained** |
| `D:\Malrynth-Codex-WindowsCI` | `ci/windows-native-m0` | `191a802` | B — review / CI history | not an ancestor; preserved on origin at the same SHA | removed |
| `D:\Malrynth-Codex-WindowsCI-Hardened` | `ci/windows-native-m0-hardened` | `e727acf` | A — merged implementation | ancestor of `main` + on origin | removed |
| `D:\Malrynth-Gemini-WindowsTools` | `feature/windows-native-tooling-spike` | `a016b10` | C/A — research spike, merged | ancestor of `main` + on origin at the same SHA | removed |

Historical worktree count: **15 → 2**. The earlier session ran `git worktree prune` after
those removals.

### Open item: `review/pre-m1-security`

`b1e4daa` is **not** an ancestor of `main`, and the branch has **no** counterpart on origin.
It therefore fails the preservation gate: the work exists nowhere but this machine. The
worktree was retained rather than removed, so the commit keeps a second local anchor.

Founder decision required. The natural resolution is to push it for provenance
(`git push -u origin review/pre-m1-security`) and then remove the worktree in a later pass.
Pushing creates a new remote branch, which was outside this task's authority, so it was not done.

### Branches — untouched by design

No branch was deleted. Research branches were **not** merged in order to tidy worktrees, and
both remain on origin untouched:

* `research/reference-hardware-r0`
* `research/reference-hardware-r0-polish`

`integration/pre-m1-fixed` exists on origin with no local worktree and was left alone.
16 local branches and 18 remote branches remain, exactly as before this operation.

## 7. Required before M1B — 2 fixes, NOT implemented

Recorded only. Neither was implemented; neither blocks the `main` merge.

### PRE-M1B-1 — allocator metadata mapping transition

**Current.** `BitmapAllocator` owns `&'static mut` bitmap slices built from identity-mapped
physical RAM. `AllocatorMetadata` is selected from a usable contiguous physical range during
M1A bootstrap.

**Required before switching to Malrynth-owned page tables.**

* Allocator metadata must remain mapped across the transition.
* `AllocatorMetadata` must be included in the appropriate RAM / direct-map mapping.
* The allocator needs an explicit metadata-pointer rebasing / transition mechanism —
  physical-identity pointers cannot silently survive a change of address space.

**Validation requirement.** After switching to Malrynth page tables, physical allocation and
free must still operate correctly.

### PRE-M1B-2 — kernel stack ownership before BootServices reclamation

**Current.** Early kernel code executes on the stack inherited from firmware.

**Consequence.** `BootServices` memory **must not** be reclaimed while the live stack may
still reside inside it.

**Required before reclamation** — either:

* create and switch to a kernel-owned stack, or
* explicitly reserve the live inherited stack.

Prefer the architecture that naturally fits M1B/M1C — a kernel-owned, guarded stack — over
permanently tracking a firmware stack.

**Validation requirement.** The active kernel stack range must not be able to appear
`Allocatable` at any point during the transition.

## 8. Deferred M1A debt — record only

Candidates for a small post-merge hardening branch. Deliberately **not** mixed into the
reviewed M1A merge.

| ID | Item | Detail |
|---|---|---|
| A | `early_buffers()` take-once | Relies on call-once discipline for `&'static mut` scratch buffers; the `SAFETY` note asserts single-core early boot. Wants a deterministic take-once guard before concurrency can exist. |
| B | `Accounting::total_represented` | Documented as "frames represented from zero through the highest described frame" but computed as `allocatable + reserved`. The two disagree for a sparse map with holes. Diagnostic correctness only. |
| C | `FrameRange` encapsulation | Fields are `pub`, so the constructor invariant can be bypassed by direct construction. |
| D | `allocate()` transition ordering | Mutates bitmap and accounting before a theoretically fallible `ordinal_to_frame`, leaving state advanced on a path that can still fail. |

## 9. Final state

* `main` = `e2732a4fd54a072f06762cfc077a681c696f53b3`
* `origin/main` = `e2732a4fd54a072f06762cfc077a681c696f53b3`
* `D:\Malrynth` on `main`, clean except preserved local-only `.omc/` and this untracked record
* Worktrees: 2 — `D:\Malrynth` (main), `D:\Malrynth-Codex-PreM1-Review` (retained, open item)
* M1B **not** started. No page tables, no direct map, no higher-half move, no kernel stack,
  no BootServices reclamation, no M1B branch or worktree.
* No tag created.
