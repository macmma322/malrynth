#!/usr/bin/env bash
# Regression tests for repository-local coordination and security-audit coverage.
set -Eeuo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
TEMP="$(mktemp -d)"
ONE="${TEMP}/worktree-one"
TWO="${TEMP}/worktree-two"
cleanup() {
    git -C "$ROOT" worktree remove --force "$ONE" >/dev/null 2>&1 || true
    git -C "$ROOT" worktree remove --force "$TWO" >/dev/null 2>&1 || true
    rm -rf "$TEMP"
}
trap cleanup EXIT

git -C "$ROOT" worktree add --detach "$ONE" HEAD >/dev/null
git -C "$ROOT" worktree add --detach "$TWO" HEAD >/dev/null

owner_one="linked-one-${BASHPID}-${RANDOM}"
owner_two="linked-two-${BASHPID}-${RANDOM}"
claim_in() { local worktree="$1"; shift; (cd "$worktree" && "$ROOT/tools/claim-task" "$@"); }
claim_in "$ONE" linked-task "$owner_one" >/dev/null
if claim_in "$TWO" linked-task "$owner_two" >/dev/null 2>&1; then
    echo 'linked worktrees accepted a duplicate claim' >&2
    exit 1
fi
if claim_in "$TWO" --release linked-task "$owner_two" >/dev/null 2>&1; then
    echo 'wrong linked-worktree owner released a claim' >&2
    exit 1
fi
claim_in "$ONE" --release linked-task "$owner_one" >/dev/null

claim_root="$(git -C "$ONE" rev-parse --path-format=absolute --git-common-dir)/malrynth-task-claims"
mkdir -p "$claim_root"
printf 'partial=true\n' > "$claim_root/.interrupted.recover-owner.tmp.test"
claim_in "$ONE" --recover interrupted recover-owner >/dev/null
[[ ! -e "$claim_root/.interrupted.recover-owner.tmp.test" ]]

SECURITY_REPO="${TEMP}/security-repo"
git init -q "$SECURITY_REPO"
git -C "$SECURITY_REPO" config user.email test@example.invalid
git -C "$SECURITY_REPO" config user.name 'Malrynth test'
printf 'clean\n' > "$SECURITY_REPO/README"
git -C "$SECURITY_REPO" add README
git -C "$SECURITY_REPO" commit -q -m baseline

credential="ghp_$(printf '123456789012345678901234567890123456')"
printf '%s\n' "$credential" > "$SECURITY_REPO/untracked.txt"
if MALRYNTH_SCAN_ROOT="$SECURITY_REPO" "$ROOT/tools/scan-secrets" --worktree >/dev/null 2>&1; then
    echo 'worktree security audit missed an untracked credential-shaped value' >&2
    exit 1
fi
rm -f "$SECURITY_REPO/untracked.txt"

printf '%s\n' "$credential" > "$SECURITY_REPO/staged.txt"
git -C "$SECURITY_REPO" add staged.txt
if MALRYNTH_SCAN_ROOT="$SECURITY_REPO" "$ROOT/tools/scan-secrets" --staged >/dev/null 2>&1; then
    echo 'staged security audit missed a credential-shaped value' >&2
    exit 1
fi

printf 'trailing-space \n' > "$SECURITY_REPO/whitespace.txt"
git -C "$SECURITY_REPO" add whitespace.txt
if git -C "$SECURITY_REPO" diff --cached --check >/dev/null 2>&1; then
    echo 'staged polish audit missed a whitespace error' >&2
    exit 1
fi

echo 'engineering tool regressions passed'
