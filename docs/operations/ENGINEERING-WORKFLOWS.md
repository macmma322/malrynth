# Engineering workflow mapping

**Status:** LOCKED for project coordination.

The shared names below are portable workflow labels. They are not advertised as provider
slash commands. Invoke them through `./tools/workflow <name>` where a project command exists.

| Workflow | Project invocation | State |
|---|---|---|
| adopt-project | `./tools/workflow adopt-project` | implemented, read-only report |
| resume-project | `./tools/workflow resume-project` | implemented, read-only report |
| project-reconcile | `./tools/workflow project-reconcile` | implemented, read-only report |
| session-audit | `./tools/workflow session-audit` | guidance-only, provider session inventory unavailable |
| branch-audit | `./tools/workflow branch-audit` | implemented |
| worktree-audit | `./tools/workflow worktree-audit` | implemented |
| disk-audit | `./tools/workflow disk-audit` | implemented |
| doctor | `./tools/doctor` | implemented |
| discover | `./tools/workflow discover` | implemented |
| skill-audit | `./tools/workflow skill-audit` | implemented, manifest validation |
| research | `./tools/workflow research` | guidance-only, use primary-source research docs |
| benchmark | `./tools/workflow benchmark` | guidance-only until a measured workload exists |
| polish-audit | `./tools/workflow polish-audit` | implemented, formatting and diff checks |
| security-audit | `./tools/workflow security-audit` | implemented, staged, unstaged, and untracked secret and diff checks |
| agent-retrospective | `./tools/workflow agent-retrospective` | guidance-only |
| close-milestone | `./tools/workflow close-milestone` | guidance-only, maintainer decision required |
| learn / teach | `./tools/workflow learn` / `teach` | guidance-only, opt-in |
| upgrade | `./tools/workflow upgrade` | guidance-only, no automatic host mutation |

Read-only workflows do not delete branches, worktrees, artifacts, or user data. Physical
hardware, firmware, USB, raw block-device, and host package operations remain out of scope.
Read-only agents should use `./tools/check-adoption --manifest-only` because the full
adoption gate writes a disposable claim probe.
