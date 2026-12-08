#!/usr/bin/env bash
# Regression tests for repository-local coordination and security-audit coverage.
set -Eeuo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
TEMP="$(mktemp -d)"
ONE="${TEMP}/worktree-one"
TWO="${TEMP}/worktree-two"
task_id="linked-task-${BASHPID}-${RANDOM}"
interrupted_id="interrupted-${BASHPID}-${RANDOM}"
live_id="live-claim-${BASHPID}-${RANDOM}"
owner_one="linked-one-${BASHPID}-${RANDOM}"
owner_two="linked-two-${BASHPID}-${RANDOM}"
claim_root="$(git -C "$ROOT" rev-parse --path-format=absolute --git-common-dir)/malrynth-task-claims"
claim_in() { local worktree="$1"; shift; (cd "$worktree" && "$ROOT/tools/claim-task" "$@"); }
cleanup() {
    if [[ -d "$ONE" && -f "${claim_root}/${task_id}" ]]; then
        claim_in "$ONE" --release "$task_id" "$owner_one" >/dev/null 2>&1 || true
        claim_in "$TWO" --release "$task_id" "$owner_two" >/dev/null 2>&1 || true
    fi
    rm -f \
        "${claim_root}/.${task_id}.lock" \
        2>/dev/null || true
    git -C "$ROOT" worktree remove --force "$ONE" >/dev/null 2>&1 || true
    git -C "$ROOT" worktree remove --force "$TWO" >/dev/null 2>&1 || true
    rm -rf "$TEMP"
}
trap cleanup EXIT

# Entry points must remain executable in the committed tree even on file systems that ignore mode bits.
for entrypoint in tools/check-fault-path tools/check-m1d-timer tools/fuzz-elf tools/usb-creator-gui; do
    if git -C "$ROOT" ls-files --error-unmatch -- "$entrypoint" >/dev/null 2>&1; then
        mode="$(git -C "$ROOT" ls-files -s -- "$entrypoint" | awk '{print $1}')"
        [[ "$mode" == 100755 ]] || {
            echo "committed entrypoint is not executable: $entrypoint ($mode)" >&2
            exit 1
        }
    fi
done

git -C "$ROOT" worktree add --detach "$ONE" HEAD >/dev/null
git -C "$ROOT" worktree add --detach "$TWO" HEAD >/dev/null

claim_in "$ONE" "$task_id" "$owner_one" >/dev/null
if claim_in "$TWO" "$task_id" "$owner_two" >/dev/null 2>&1; then
    echo 'linked worktrees accepted a duplicate claim' >&2
    exit 1
fi
if claim_in "$TWO" --release "$task_id" "$owner_two" >/dev/null 2>&1; then
    echo 'wrong linked-worktree owner released a claim' >&2
    exit 1
fi
claim_in "$ONE" --release "$task_id" "$owner_one" >/dev/null

# A subsequent owner's claim must not be removable by a delayed release from the prior owner.
claim_in "$TWO" "$task_id" "$owner_two" >/dev/null
if claim_in "$ONE" --release "$task_id" "$owner_one" >/dev/null 2>&1; then
    echo 'prior owner released a subsequent owner claim' >&2
    exit 1
fi
claim_in "$TWO" --release "$task_id" "$owner_two" >/dev/null

# Two cooperating worktrees can race for a disposable task; exactly one owns it.
claim_in "$ONE" "$task_id" "$owner_one" >"$TEMP/claim-one.log" 2>&1 &
first=$!
claim_in "$TWO" "$task_id" "$owner_two" >"$TEMP/claim-two.log" 2>&1 &
second=$!
won_one=0
won_two=0
if wait "$first"; then won_one=1; fi
if wait "$second"; then won_two=1; fi
[[ $((won_one + won_two)) == 1 ]]
if (( won_one )); then
    claim_in "$ONE" --release "$task_id" "$owner_one" >/dev/null
else
    claim_in "$TWO" --release "$task_id" "$owner_two" >/dev/null
fi
[[ ! -e "$claim_root/$task_id" ]]

# Use a hermetic executable search path, not a workstation-wide PATH change.
mkdir "$TEMP/no-lock-bin"
ln -s "$(command -v git)" "$TEMP/no-lock-bin/git"
missing_lock_root="$TEMP/no-lock-claims"
without_lock() {
    (
        cd "$ONE"
        PATH="$TEMP/no-lock-bin" MALRYNTH_CLAIM_DIR="$missing_lock_root" \
            "$BASH" "$ROOT/tools/claim-task" "$@"
    )
}
if without_lock no-lock owner-no-lock >"$TEMP/no-lock.log" 2>&1; then
    echo 'claim succeeded without flock' >&2
    exit 1
fi
grep -Fq 'claim operations require flock' "$TEMP/no-lock.log"
[[ ! -e "$missing_lock_root" ]]
mkdir "$missing_lock_root"
printf 'owner=owner-no-lock\n' >"$missing_lock_root/no-lock"
mkdir -p "$missing_lock_root/.pending/other/owner-no-lock"
printf 'partial=true\n' >"$missing_lock_root/.pending/other/owner-no-lock/tmp.sample"
for pair in '--release no-lock' '--recover other'; do
    read -r op task <<<"$pair"
    if without_lock "$op" "$task" owner-no-lock >"$TEMP/no-lock.log" 2>&1; then
        echo "claim mutation succeeded without flock: $op" >&2
        exit 1
    fi
    grep -Fq 'claim operations require flock' "$TEMP/no-lock.log"
done
grep -qxF 'owner=owner-no-lock' "$missing_lock_root/no-lock"
grep -qxF 'partial=true' "$missing_lock_root/.pending/other/owner-no-lock/tmp.sample"
[[ ! -e "$missing_lock_root/.no-lock.lock" && ! -e "$missing_lock_root/.other.lock" ]]

# Exercise the real capability validator with missing and blank active permissions.
manifest="$ONE/manifests/capabilities.toml"
cp "$manifest" "$TEMP/capabilities.toml"
for permission_case in missing blank; do
    python3 - "$TEMP/capabilities.toml" "$manifest" "$permission_case" <<'PYTEST'
import pathlib
import sys

source, dest, case = sys.argv[1:]
lines = pathlib.Path(source).read_text().splitlines(keepends=True)
i = next(i for i, line in enumerate(lines) if line.startswith("permissions ="))
lines[i] = "" if case == "missing" else 'permissions = "  "\n'
pathlib.Path(dest).write_text("".join(lines))
PYTEST
    if "$ONE/tools/check-adoption" --manifest-only >"$TEMP/permissions.log" 2>&1; then
        echo "adoption accepted active capability with $permission_case permissions" >&2
        exit 1
    fi
    grep -Fq 'active capability malrynth-local-tools requires permissions scope' "$TEMP/permissions.log"
done
cp "$TEMP/capabilities.toml" "$manifest"

# Use only the scoped format for recovery. A neighbouring owner and the stable
# per-task lock must remain untouched. Unrecognized metadata is not ours to clean.
recovery_root="$TEMP/recovery-claims"
claim_recover_in() { MALRYNTH_CLAIM_DIR="$recovery_root" claim_in "$ONE" "$@"; }
pending="$recovery_root/.pending/$interrupted_id"
lock="$recovery_root/.$interrupted_id.lock"
mkdir -p "$pending/recover.owner" "$pending/other.owner"
printf 'partial=true\n' > "$pending/recover.owner/tmp.sample"
printf 'partial=true\n' > "$pending/other.owner/tmp.sample"
printf 'unrecognized=true\n' > "$pending/recover.owner/notes"
: > "$lock"
ln "$lock" "$TEMP/known-lock-inode"
claim_recover_in --recover "$interrupted_id" recover.owner >/dev/null
[[ ! -e "$pending/recover.owner/tmp.sample" ]]
[[ -f "$pending/other.owner/tmp.sample" && -f "$pending/recover.owner/notes" ]]
[[ "$lock" -ef "$TEMP/known-lock-inode" ]]

# Flat legacy data is never automatically assigned to any task/owner.
legacy="$recovery_root/.$interrupted_id.recover-owner.tmp.sample"
printf 'legacy=true\n' > "$legacy"
if claim_recover_in --recover "$interrupted_id" recover-owner >/dev/null 2>&1; then
    echo 'recovery accepted legacy flat metadata' >&2
    exit 1
fi
grep -qxF 'legacy=true' "$legacy"
mkdir "$recovery_root/legacy-directory"
printf 'recover-owner\n' > "$recovery_root/legacy-directory/owner"
if claim_recover_in --recover legacy-directory recover-owner >/dev/null 2>&1; then
    echo 'recovery accepted a legacy claim directory' >&2
    exit 1
fi
grep -qxF 'recover-owner' "$recovery_root/legacy-directory/owner"

# Recovery must not delete a temporary record while a live claim operation holds the lock.
(
    exec 8>"$recovery_root/.${live_id}.lock"
    flock -x 8
    mkdir -p "$recovery_root/.pending/$live_id/live-owner"
    printf 'live=true\n' > "$recovery_root/.pending/$live_id/live-owner/tmp.sample"
    if claim_recover_in --recover "$live_id" live-owner >/dev/null 2>&1; then
        echo 'recovery removed a live claim temporary record' >&2
        exit 1
    fi
    [[ -e "$recovery_root/.pending/$live_id/live-owner/tmp.sample" ]]
)
claim_recover_in --recover "$live_id" live-owner >/dev/null
[[ ! -e "$recovery_root/.pending/$live_id/live-owner/tmp.sample" ]]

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

printf '.env\n' > "$SECURITY_REPO/.gitignore"
git -C "$SECURITY_REPO" add .gitignore
git -C "$SECURITY_REPO" commit -q -m 'ignore dotenv'
printf '%s\n' "$credential" > "$SECURITY_REPO/.env"
if MALRYNTH_SCAN_ROOT="$SECURITY_REPO" "$ROOT/tools/scan-secrets" --worktree >/dev/null 2>&1; then
    echo 'worktree security audit missed an ignored .env credential file' >&2
    exit 1
fi
rm -f "$SECURITY_REPO/.env"

printf '%s\n' "$credential" > "$SECURITY_REPO/staged.txt"
git -C "$SECURITY_REPO" add staged.txt
if MALRYNTH_SCAN_ROOT="$SECURITY_REPO" "$ROOT/tools/scan-secrets" --staged >/dev/null 2>&1; then
    echo 'staged security audit missed a credential-shaped value' >&2
    exit 1
fi
git -C "$SECURITY_REPO" reset -q -- staged.txt
rm -f "$SECURITY_REPO/staged.txt"

# Staged rename whose working-tree file has been sanitized must still be caught in the index.
printf '%s\n' "$credential" > "$SECURITY_REPO/old-name.txt"
git -C "$SECURITY_REPO" add old-name.txt
git -C "$SECURITY_REPO" commit -q -m 'add rename source'
git -C "$SECURITY_REPO" mv old-name.txt renamed.txt
if ! git -C "$SECURITY_REPO" -c diff.renames=true diff --cached --name-status | grep -q $'^R100\told-name.txt\trenamed.txt$'; then
    echo 'staged rename fixture did not produce the expected Git rename' >&2
    exit 1
fi
printf 'sanitized\n' > "$SECURITY_REPO/renamed.txt"
if MALRYNTH_SCAN_ROOT="$SECURITY_REPO" "$ROOT/tools/scan-secrets" --staged >/dev/null 2>&1; then
    echo 'staged security audit missed a credential-shaped value in a staged rename' >&2
    exit 1
fi
git -C "$SECURITY_REPO" reset -q --hard HEAD

# Staged secret deleted from the working tree must still be caught in the index.
printf '%s\n' "$credential" > "$SECURITY_REPO/staged-deleted.txt"
git -C "$SECURITY_REPO" add staged-deleted.txt
rm -f "$SECURITY_REPO/staged-deleted.txt"
if MALRYNTH_SCAN_ROOT="$SECURITY_REPO" "$ROOT/tools/scan-secrets" --staged >/dev/null 2>&1; then
    echo 'staged security audit missed a staged file deleted from the worktree' >&2
    exit 1
fi
git -C "$SECURITY_REPO" reset -q -- staged-deleted.txt

printf 'trailing-space \n' > "$SECURITY_REPO/whitespace.txt"
if MALRYNTH_WORKFLOW_ROOT="$SECURITY_REPO" "$ROOT/tools/workflow" security-audit >/dev/null 2>&1; then
    echo 'security audit missed an untracked whitespace error' >&2
    exit 1
fi
git -C "$SECURITY_REPO" add whitespace.txt
if git -C "$SECURITY_REPO" diff --cached --check >/dev/null 2>&1; then
    echo 'staged polish audit missed a whitespace error' >&2
    exit 1
fi

echo 'engineering tool regressions passed'
