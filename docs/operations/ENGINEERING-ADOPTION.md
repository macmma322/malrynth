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

- Checkout before adoption: `docs/platform-foundation` at `a3ce182`, clean, two commits
  behind its remote tracking branch.
- Adoption branch: `feature/engineering-framework-adoption`.
- Integration branch: `main`, currently at local `7a421b4`.
- Worktrees discovered: `/media/Data/Malrynth` and `/media/Data/Malrynth-Codex-R0`.
- Pull request: [#2](https://github.com/macmma322/malrynth/pull/2), open against `main`.
- At the initial inspection there was no pull request for the branch, and no review requests
  were reported by `gh pr status`.
- Implemented milestone: M0 boot and diagnostics. The source and roadmap confirm that memory
  management, user mode, capabilities, IPC, drivers, filesystems, networking, graphics, and
  applications remain unimplemented.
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
- `tools/claim-task` atomically claims a task identifier in Git's private metadata directory.
  It refuses duplicate claims and supports an explicit release.
- `tools/workflow` maps lifecycle names to existing read-only project checks and labels
  unsupported provider/session operations as guidance-only.
- `tools/check-adoption` validates adapters, policy references, the capability manifest, the
  recorded framework revision strings, and duplicate-claim rejection. `tools/test` runs it as
  an adoption gate.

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
   and parses the capability manifest. Codex instruction loading is separately smoke-tested.
2. `tools/claim-task` accepts one synthetic claim and rejects a duplicate.
3. The role matrix names an independent reviewer and keeps the reviewer read-only by policy.
4. `tools/workflow` exposes the lifecycle mappings and labels guidance-only operations.
5. Existing `tools/doctor` and `tools/test` remain the canonical build and verification paths.
6. `tools/scan-secrets` remains the local secret control, with no private workstation data in
   the adoption files.

Baseline before adoption passed `./tools/doctor` and `./tools/test --skip-boot`. The latter
passed formatting, ABI and host Clippy, loader and kernel Clippy including `panic-test`, five
ABI tests, and a release build. Final `./tools/test` passed the adoption gate, formatting,
all Clippy targets, five ABI tests, the release build, three consecutive QEMU boots, the
panic path with six frames and symbol resolution, and reproducibility across build paths.
Final `./tools/scan-secrets` passed with no findings.

## Independent review

A separate read-only reviewer found a portability blocker because the new tools were initially
committed without executable Git modes. It also found stale PR wording, a non-exact active
capability revision, and an incomplete usage hint. These were fixed in commits `22dc18c` and
`9f32673`. The reviewer found no secret, privacy, architecture-scope, or shell-race issue.
Fresh `git archive HEAD` extraction reports mode `775` for all three tools and passes
`./tools/check-adoption --manifest-only`.

## Remaining work and blockers

- Maintainer review and merge authorization remain pending on PR #2.
- Windows-native validation remains a separate handoff because this laptop cannot provide the
  unavailable workstation. No Windows workflow was replaced.
- Physical hardware, firmware, USB, installer, secure boot, signing, updates, and user-mode
  capability enforcement remain roadmap work.

## Next actionable Malrynth task

After this branch is reviewed, resume the highest-priority M1 physical-memory item on a fresh
task claim, beginning with its accepted ADRs, dependency graph, and targeted host tests before
any architecture-specific implementation.
