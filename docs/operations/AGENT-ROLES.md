# Malrynth agent roles

**Status:** LOCKED for project coordination.

These are functional assignments for one initiative. They are instantiated only when the
task needs them, with explicit file ownership and a separate review pass.

| Role | Owns | Default access |
|---|---|---|
| Lead systems architect and orchestrator | scope, dependencies, acceptance, integration | project-wide read, assigned writes |
| Kernel and hardware engineer | architecture-specific kernel and hardware boundaries | assigned source and tests |
| OS services and driver engineer | IPC, capabilities, drivers, storage, networking | assigned source and tests |
| Platform and runtime engineer | loader, runtime, SDK/DDK, installer, recovery | assigned source and tests |
| QA and systems verification engineer | deterministic tests, QEMU, failure detection, evidence | read plus test-owned files |
| Build, toolchain and release engineer | Cargo, targets, CI, reproducibility, artifacts | build and CI-owned files |
| Independent security and architecture reviewer | threat model, unsafe Rust, ABI, dependencies, diff review | read-only review |

The reviewer must not review its own implementation. A task claim from `tools/claim-task`
prevents two local sessions from claiming the same identifier simultaneously. Provider-native
role files are not committed because this checkout has not verified a portable project-local
discovery path for all three providers. The adapters and this role matrix are the portable
baseline.
