# PR #4 capability verification closeout (draft)

Status: **Partial evidence; not qualified.** This record does not change the active capability manifest, approve the ADR or authorize a merge.

## Identity and record boundary

- Implementation commit: `503dcd8c01b5e933739d96e6501e30ebaf484ed8`.
- Implementation tree and exact focused Linux checkout tree: `991ee8868471c6f55563fe4ee2536aebf33924b4`.
- Follow-up parent (the #4 head at review): `562467a33eae2c3c44017d4c4a1fc6fa47411d20`.
- Proposed integration base at review: `455c7b1faae60e32869f13e4ec6dabed56928cad`.
- Historical local-tools verification: `14fedda9cf3ed33882ec963a699bdd606220e59a`, retained under its original scope. It is not evidence for the later USB GUI/backend.
- Keep this documentation-only record distinct from its implementation. If implementation, tests, or the integration base change, record the new identity and re-run affected gates. For an Actions synthetic merge, record actual checkout SHA/tree and head/base inputs.

## Admitted scope and proposed permissions wording

| Scope | Intended effects and limits |
|---|---|
| Engineering coordination | Repository reads; claim metadata mutations within the shared Git claim store, only with working flock. No protection or policy edits. |
| Build tooling | Run configured local build and test subprocesses; write disposable target, staging and evidence artifacts. No privilege elevation or global tools/settings. |
| QEMU qualification | Run configured QEMU/OVMF using isolated images and serial outputs. Never substitute synthetic refusal or a host/harness failure for real kernel evidence. |
| USB Creator | Create and verify disposable mock images and sidecars; no physical disk writes. Existing #4 GUI/backend only. The local visual UX work is preserved separately and is not included in this attestation. |
| Hardware inspection | Read-only host inventory and compatibility hints; no firmware or OS configuration writes. Reference observations are not broad compatibility certification. |
| ELF validation | Offline validation/host test harness with bounded disposable artifacts; no physical or production target interaction. |

The six lines above are evidence scope, **not** six new schema entries in this PR. Keep the existing schema; split entries after #4 as a separate task.

## Verification evidence

| Check | Result and boundary |
|---|---|
| Exact implementation checkout (Linux) | Shell syntax, engineering-tool regressions, adoption checks, 11 panic-tooling tests, worktree/staged scanner and diff hygiene passed on the candidate tree. Panic tests validate the tooling contract, not actual boot or CPU faults. |
| Historical merge CI | [Linux](https://github.com/macmma322/malrynth/actions/runs/46407840883) and [Windows](https://github.com/macmma322/malrynth/actions/runs/46407840937) tested `84554af0229e70cb15b1469165aaf3b445cd618a` (then #4 and main). Linux used two boots. Windows tested build/tooling, not QEMU or interactive GUI. Neither verifies this implementation. |
| Current Linux build and runtime | Not qualified: the headless review host lacks Rust/Cargo, the required targets, QEMU and OVMF. A Python full-suite attempt also could not pass toolchain-dependent checks; the focused 11 tests are the result above. Require three consecutive normal boots, panic/fault gates and reproducibility on the current integration tree. |
| Current Windows build/tooling and native QEMU | Both pending separately. Record actual Windows host/run and image identities; a green native build does not prove a QEMU run. |
| Current interactive USB GUI | Pending; separately exercise the admitted GUI on an appropriate host without physical writes. |
| Hardware and independent review | Bare metal not attempted. Request independent review of the exact candidate; self-tests are not approval. |

## Record-only completion gate

After the remaining scoped checks are evidenced and the USB inclusion decision is reflected in the implementation, update the existing manifest using a later record-only commit. Point `revision` at the earlier verified implementation SHA, and `verification` at the evidence above after it is complete. Confirm the follow-up changes no covered implementation or tests. Preserve ADR-0007 as PROPOSED until the maintainer decides; this proposal covers only bounded M1, not a general ABI/physical hardware guarantee.
