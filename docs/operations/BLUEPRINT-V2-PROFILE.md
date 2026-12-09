# Malrynth systems-engineering profile

**Status:** Adoption guidance for Engineering Blueprint v2.0.0.

Use [Engineering Blueprint v2.0.0](https://github.com/macmma322/engineering-blueprint/tree/40ddc01ec763a0626c70b10eac29e00502bfdaa9)
for knowledge retrieval, capability selection and handoffs. Malrynth's
[governance](../../GOVERNANCE.md), accepted ADRs, [milestone roadmap](../roadmap/MASTER-ROADMAP.md)
and [unsafe Rust policy](../security/UNSAFE-RUST-POLICY.md) govern the project.
Keep changes within the assigned milestone and follow the existing ADR gates for
architecture, boot ABI and privileged dependencies. The release process follows
[ADR-0002](../adr/ADR-0002-branching-and-release-model.md).

## Start work

1. Confirm the repository, worktree, branch, exact commit and owned milestone lane.
   Check the current claim and handoff before editing.
2. In the installed knowledge system, open the `malrynth` namespace for that
   checkout. Use a focused Graphify query or symbol lookup. Start at depth 1
   within the configured token budget and check the returned scope and freshness.
   If retrieval exceeds the budget, use the symbol lookup and inspect the cited
   path and revision directly. Graph links are leads for source verification.
3. Choose capabilities for the task. Use the pinned Rust toolchain for Cargo
   and Clippy. Use QEMU and OVMF for virtual boot and controlled-fault checks.
   Hardware qualification follows its own milestone procedure and approval gates.

## Maintain knowledge

Scope the graph to tracked boot, ABI and kernel sources and the corresponding ADRs,
roadmap, architecture and policy documents. Add selected tooling paths only when
the task needs them. Keep branch and worktree graph snapshots in the existing local
knowledge system. Exclude credentials, device inventories, raw serial logs, crash
dumps, firmware blobs and generated build output under the
[artifact policy](ARTIFACT-POLICY.md).

At closeout, record the accepted decision, source revision and verification result
in the existing knowledge system, then refresh affected graph scopes. Include task
ownership, exact revision and evidence in handoffs. Review confidentiality and
obtain authorization before transferring private records to another provider.

## Verify and release

Start with the exact-commit build, lints and relevant host tests from
[Contributing](../../CONTRIBUTING.md) and the
[development environment guide](DEVELOPMENT-ENVIRONMENT.md). Record the build and
artifact identity, target, toolchain, QEMU or hardware environment and observed
gate result as applicable. Report healthy boot and controlled-fault verification
separately. A virtual boot establishes evidence for the tested QEMU configuration.
Physical hardware qualification requires its own approved run and evidence.
