# Engineering framework adoption checkpoint

**Status:** In progress on `feature/engineering-framework-adoption`.

This is the project-local record for adopting the reviewed engineering operating model. It
does not claim that a provider, skill, permission boundary, hardware feature, or future
milestone is implemented merely because it is documented.

## Source revisions reviewed

- Private engineering environment: `engineering-environment@80af571bc7caab778d4491077c90e78c84faf3b1`.
- Public engineering blueprint: `engineering-blueprint@f78799f38fd8ffcaa68e0e3f88e7227571141d54`.
- Both references were fetched from their public GitHub repositories on 2026-11-29. Their
  requested revisions were the current `main` heads at inspection time.

## Current Malrynth state

- Pre-reconciliation adoption tip: `eff67b8`, clean, four commits ahead and 38 commits
  behind the then-current remote `main`.
- Current remote base: `origin/main` at `455c7b1`.
- Reconciliation merge: `8e80e3f`, preserving the adoption commits and the integrated M1A
  implementation. Backup refs `backup/engineering-framework-adoption-eff67b88` and
  `backup/main-455c7b1` preserve the pre-merge tips.
- Adoption branch: `feature/engineering-framework-adoption`.
- Worktrees discovered: `/media/Data/Malrynth` and `/media/Data/Malrynth-Codex-R0`.
- Pull request: [#2](https://github.com/macmma322/malrynth/pull/2), open against `main`.
- At the initial inspection there was no pull request for the branch, and no review requests
  were reported by `gh pr status`.
- Implemented stages: M1A physical-memory ownership, M1B higher-half page tables with W^X alias
  checks, and M1C descriptor tables with guarded IST1 exception handling. The loader/kernel ABI
  is version 3 with checked wire enum decoding and the ELF loader has bounded arithmetic and
  entry-point validation. User mode, capabilities, IPC, drivers, filesystems, networking,
  graphics, and applications remain unimplemented.
- Host evidence: Ubuntu 26.04.1, Linux 7.0.0-43-generic, x86-64, 12 CPUs, 22 GiB RAM,
  VT-x, Rust 1.97.1, QEMU 10.2.1, KVM available. The repository is on `fuseblk` with
  `core.fileMode=false`.

## Conflict matrix

| Shared framework expectation | Malrynth rule | Adoption decision |
|---|---|---|
| Generic project policy | Constitution, accepted ADRs, locked security and dependency policies | Malrynth rules take precedence |
| Multi-provider agents | No provider may grant permissions or bypass host controls | Thin adapters only. Native activation remains provider-verified |
| Web-oriented design/runtime guidance | Native OS layers and explicit platform boundaries | Apply only to future installer, recovery, shell, and tooling layers |
| Flexible dependencies | Zero kernel dependencies and ADR for privileged additions | Keep the existing dependency policy |
| Broad hardware promises | Evidence-based M0 QEMU scope | No physical hardware claims |
| Shared lifecycle slash names | Existing shell tooling and provider-specific CLIs | `tools/workflow` provides documented mappings, not slash commands |
| Private workstation capability inventory | Public repository independence | Curated manifest only. No private inventory or credentials |

## Implemented project mechanisms

- `docs/operations/ENGINEERING-POLICY.md` is the canonical Malrynth adaptation.
- `AGENTS.md`, `CLAUDE.md`, and `GEMINI.md` are provider-native thin entrypoints.
- `docs/operations/AGENT-ROLES.md` defines seven rotating functional roles and the
  independent-review boundary.
- `manifests/capabilities.toml` records one active local capability, two guidance-only
  managers from the reviewed framework, and one rejected duplicate secret scanner.
- `tools/claim-task` atomically claims a task identifier in the repository's shared Git common
  directory, which is visible to linked worktrees. Each claim has a unique owner token,
  owner-checked release, and recovery for interrupted temporary records. Separate clones or
  machines do not share this metadata and require an external coordination system.
- `tools/workflow` maps lifecycle names to existing read-only project checks and labels
  unsupported provider/session operations as guidance-only.
- `tools/check-adoption` validates adapters, policy references, explicit capability admission
  fields without assertion statements, invalid task identifiers, duplicate claims, owner-safe
  release, and interrupted-claim recovery. `tools/test` runs it as an adoption gate.
- `tests/test-engineering-tools.sh` uses two actual linked worktrees to exercise duplicate
  claim rejection and checks staged and untracked credential-shaped files in disposable repos.

## Provider and capability evidence

| Provider or capability | Evidence | State |
|---|---|---|
| Codex CLI | `codex --help` exposed native `exec`, model, sandbox, approval, MCP, plugin, and multi-agent controls. A read-only `codex exec --ephemeral` smoke test returned this policy path and `main` as the integration branch using model `gpt-6.2-sol` at high effort. | adapter and instruction loading verified |
| Claude Code | `claude --help` exposed native project-agent, permission, model, effort, and tool controls. A live smoke test was refused because the local OAuth session is expired. | adapter present; loading unverified |
| Gemini CLI | `gemini --help` exposed native policy, agent, sandbox, approval-mode, and model controls. A live smoke test was refused because no auth method is configured. | adapter present; loading unverified |
| Vercel Skills 1.9.1 | exact reviewed framework record and license recorded | guidance-only, not installed |
| Skillfish 1.0.39 | exact reviewed framework record and AGPL-3.0 recorded | guidance-only, not installed |
| Gitleaks | existing `tools/scan-secrets` is the current local control | rejected as duplicate and unpinned |

No provider-specific slash command, model identifier, MCP server, plugin, skill manager, or
credential cache was activated by this adoption.

## Acceptance and verification

The project-local acceptance checks are:

1. `tools/check-adoption` confirms all three adapters contain the canonical policy reference
   and parses the capability manifest with explicit conditionals. Codex instruction loading is
   separately smoke-tested.
2. `tools/claim-task` accepts one synthetic claim, rejects duplicates and wrong-owner release,
   rejects traversal and special-directory identifiers, and recovers interrupted records.
3. The role matrix names an independent reviewer and keeps the reviewer read-only by policy.
4. `tools/workflow` exposes the lifecycle mappings and labels guidance-only operations.
5. Existing `tools/doctor` and `tools/test` remain the canonical build and verification paths.
6. `tools/scan-secrets` remains the local secret control, with no private workstation data in
   the adoption files.

The historical pre-reconciliation baseline passed the M0-only checks, but it is not evidence
for the current M1C tree. The integration candidate passes `./tools/test`, including adoption
and linked-worktree regressions, formatting, Clippy for normal, panic-test, and fault-test
builds, 6 ABI tests, 10 loader/ELF tests, 30 kernel tests, three M1C QEMU boots, M1C
panic-path verification, and reproducibility across build paths. The ten-case M1C fault suite
and Linux-host Windows tooling unit tests also pass. `tools/scan-secrets --worktree` and
`--staged` both pass. Native Windows execution and physical hardware remain pending.

## Independent review

A separate read-only reviewer found a portability blocker because the new tools were initially
committed without executable Git modes. It also found stale PR wording, a non-exact active
capability revision, and an incomplete usage hint. These were fixed in commits `22dc18c` and
`9f32673`. The reviewer found no secret, privacy, architecture-scope, or shell-race issue.
Fresh `git archive HEAD` extraction reports mode `775` for all three tools and passes
`./tools/check-adoption --manifest-only`.

The reconciled review additionally found the new linked-worktree test script had lost its
executable Git mode and that the polish workflow missed staged whitespace. Both were fixed in
`a82f5f6`. The review found no further claim, recovery, capability, secret-audit, or M1A issue.

A subsequent PR #2 review on `554761f` raised 12 findings, all addressed on this branch:
- `tools/claim-task` now serializes `claim`, `release`, and non-blocking `recover` with a
  per-task OS file lock (`flock`) so delayed releases and concurrent recoveries cannot corrupt
  active or subsequent claims.
- `tools/scan-secrets --staged` now includes staged renames (`ACMR`) and inspects staged index
  blobs directly even when the working-tree path was deleted.
- `tools/run-qemu` and `tools/check-panic-path` match `MALRYNTH_M0_BOOT_OK`,
  `MALRYNTH_M1A_MEMORY_OK`, and `MALRYNTH_M0_BOOT_FAIL` as complete logical lines after CR/ANSI
  stripping, and Windows `malrynth_tooling/runner.py` and `panic.py` require
  `MALRYNTH_M1A_MEMORY_OK` as well.
- `manifests/capabilities.toml` records `permissions` scopes, enforced by `tools/check-adoption`
  for active capabilities.
- `tools/workflow` checks untracked non-binary files for whitespace errors in `polish-audit` and
  `security-audit`.
- `tests/test-engineering-tools.sh` uses unique per-run task IDs, releases claims in cleanup, and
  covers delayed release, active-lock recovery rejection, staged rename/deleted secrets, and
  untracked whitespace errors.
- `docs/operations/ENGINEERING-POLICY.md` documents the POSIX-only adoption gate scope relative
  to Windows `malrynth.py test`, and `docs/architecture/SYSTEM-OVERVIEW.md` reflects M1A.
- On the combined integration candidate `feature/m1c-hardware-readiness`, `tools/scan-secrets --worktree`
  additionally inspects Git-ignored credential-named paths (`.env`, `*.pem`, `id_ed25519`, `secrets.toml`,
  excluding build output directories) with a `.env` regression case in `tests/test-engineering-tools.sh`,
  and `manifests/capabilities.toml` updates `malrynth-local-tools` to `14fedda9cf3ed33882ec963a699bdd606220e59a`.

## Remaining work and blockers

- Maintainer review and merge authorization remain pending on PR #2. The integration candidate
  is pushed as `feature/m1c-hardware-readiness`.
- Windows-native validation remains a separate handoff because this laptop cannot provide the
  unavailable workstation. Existing Windows tooling and CI were preserved.
- Physical hardware, firmware, USB, installer, secure boot, signing, updates, and user-mode
  capability enforcement remain roadmap work.

## Next actionable Malrynth task

After this branch is reviewed, begin M1D local APIC discovery and timer architecture on a fresh
task claim. Keep M1E MADT topology as the dependency for I/O APIC routing and preserve the
physical USB and firmware restrictions.

### Claim host prerequisite

Claim, release, and recovery require a working `flock` on the shared claim store.
Hosts without it may inspect the project, but must not mutate claims through a
different lock protocol. Use a configured claim host; do not install host tools
as an implicit part of project adoption.


### Recovery format transition

Existing published claim files and per-task lock paths are unchanged. New pending
records are separated by task and owner under `.pending/<task>/<owner>/`.
Recovery only removes its own recognized pending files while holding the same
per-task lock. It does not interpret old flat temporary names or automatically
remove legacy incomplete claim directories; leave those for manual review.

Quiesce all claim operations and update every mutating worktree that uses the
store before enabling the new format there. Do not mix old and new claim writers:
older recovery code does not honor the new namespace. Read-only inspection can
continue, and existing complete claim files can be released by their owner using
the updated helper. Do not delete or replace lock files as part of this transition.
