# Malrynth engineering policy

**Status:** LOCKED for this adoption branch. This document adapts the shared engineering
framework to Malrynth. It does not amend the constitution, licensing policy, or product
architecture.

## Precedence

1. Host-enforced permissions and security controls.
2. Explicit maintainer authorization.
3. Malrynth's constitution, accepted ADRs, and locked policies.
4. This project policy.
5. The reviewed shared framework at `engineering-environment@80af571bc7caab778d4491077c90e78c84faf3b1`
   and `engineering-blueprint@f78799f38fd8ffcaa68e0e3f88e7227571141d54`.
6. Optional skills, plugins, MCP servers, and provider guidance.

When rules conflict, preserve the stricter applicable requirement and record a project
adaptation in `docs/operations/ENGINEERING-ADOPTION.md`.

## Project facts

- Integration branch: `main`.
- Adoption branch: `feature/engineering-framework-adoption`.
- Build: `./tools/build`.
- Test: `./tools/test`.
- Read-only host check: `./tools/doctor`.
- Emulator boot: `./tools/run-qemu`.
- Decisions: `docs/adr/`.
- Roadmap: `docs/roadmap/MASTER-ROADMAP.md`.
- Never commit secrets, credentials, private workstation state, build output, images, logs,
  or generated ESP contents.

## Engineering rules

- Read source, tests, and accepted decisions before changing behavior.
- Prefer the smallest correct change and reuse existing project tooling.
- Keep Malrynth an independent Rust operating system with its own capability-oriented hybrid
  microkernel, user-space drivers, UEFI boot path, and explicit authority boundaries.
- Linux is a development host and compatibility target. It is not Malrynth's production
  kernel.
- Safe Rust is the default. New `unsafe` requires an accurate `SAFETY:` comment and an
  allowed location under `docs/security/UNSAFE-RUST-POLICY.md`.
- Architecture-specific code remains under `core/kernel/src/arch/`.
- Validate input at the receiving boundary. Do not infer security guarantees from a build,
  a policy document, or a single emulator boot.
- Do not add a kernel dependency, change an ABI or boundary, amend the constitution, or
  change licensing without the existing ADR or governance path.
- Do not activate later roadmap milestones because a tool or role exists.

## Evidence and lifecycle

Use the evidence order source and tests, reachable Git history, execution evidence, maintained
documentation, then plans. Label work as Planned, In progress, Implemented, Verified,
Integrated, Released, or Blocked. Compilation, unit tests, QEMU boots, and physical hardware
validation are separate claims.

Before resuming work, inspect the branch, dirty tree, worktrees, ownership, roadmap item,
open review, dependencies, and acceptance criteria. Claim a shared task with `tools/claim-task`
before editing. Claims are shared across linked worktrees through the repository's common Git
directory. Separate clones and machines do not share claims and require an external
coordination system. A claim is coordination evidence and does not grant permissions.

## Roles and routing

The seven functional roles are defined in `docs/operations/AGENT-ROLES.md`. They are rotated
workers, not permanent processes. Use the fewest roles needed, never spawn recursively, and
cap active workers at seven including the lead's plan. This checkout has 12 CPUs and 22 GiB of
RAM, but concurrency is reduced when builds or QEMU consume the machine.

Route by task risk. Lightweight models may inventory and summarize. Balanced models may handle
routine documentation, tooling, and tests. Strong reasoning is required for kernel, memory,
concurrency, ABI, and security work. Use the provider's currently authenticated model and
record the actual provider and model when available. Do not invent model identifiers.

## Capability admission

`manifests/capabilities.toml` is the project profile. A capability is active only after its
source, exact revision, digest where available, license, permissions, network behavior, cost,
provider compatibility, verification, and rollback are recorded. Credentials remain outside
the repository. The profile does not install managers or copy the private workstation
inventory.

## Verification

Run the cheapest sufficient checks first, then the relevant integration checks. The normal
POSIX gate is `./tools/test`, with three consecutive QEMU boots, panic-path verification, and
a reproducibility check. The adoption-specific gate (`./tools/check-adoption` and
`tests/test-engineering-tools.sh`) runs inside `./tools/test` on a POSIX host with a working
`flock` on the claim store. Do not assume stock Git Bash includes it; use Linux or an
independently qualified POSIX host, and do not mix lock providers on a live claim store.
Native Windows `python tools/windows/malrynth.py test` is separate and validates formatting,
lints, Rust unit tests, builds, QEMU boot, and the panic path, while Python tooling tests are
run separately via `python -m unittest discover -s tests/windows-tooling`.
Never weaken an assertion or suppress a failure to obtain a green result. Read-only roles use
`./tools/check-adoption --manifest-only`; the full gate intentionally creates a disposable
claim probe and requires a writable temporary directory.

## Learning

Ordinary work uses BUILD mode. LEARN, PRACTICE, INTERVIEW, DEBUG, REVIEW, and ARCHITECT modes
are opt-in. A closeout may include a concise explanation, rejected alternatives, relevant
systems concepts, and one optional exercise. Learning mode does not change execution authority.

## Provider adapters

`AGENTS.md`, `CLAUDE.md`, and `GEMINI.md` are thin native entrypoints. Each points here and
states the provider-specific verification boundary. They do not grant permissions, install
skills, configure MCP servers, or claim unsupported slash commands.
