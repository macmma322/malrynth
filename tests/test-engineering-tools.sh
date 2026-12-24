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
        "${claim_root}/.${interrupted_id}.lock" \
        "${claim_root}/.${interrupted_id}.recover-owner.tmp.test" \
        "${claim_root}/.${live_id}.lock" \
        "${claim_root}/.${live_id}.live-owner.tmp.test" \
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

mkdir -p "$claim_root"
printf 'partial=true\n' > "$claim_root/.${interrupted_id}.recover-owner.tmp.test"
claim_in "$ONE" --recover "$interrupted_id" recover-owner >/dev/null
[[ ! -e "$claim_root/.${interrupted_id}.recover-owner.tmp.test" ]]

# Recovery must not delete a temporary record while a live claim operation holds the lock.
if command -v flock >/dev/null 2>&1; then
    (
        exec 8>"$claim_root/.${live_id}.lock"
        flock -x 8
        printf 'live=true\n' > "$claim_root/.${live_id}.live-owner.tmp.test"
        if claim_in "$ONE" --recover "$live_id" live-owner >/dev/null 2>&1; then
            echo 'recovery removed a live claim temporary record' >&2
            exit 1
        fi
        [[ -e "$claim_root/.${live_id}.live-owner.tmp.test" ]]
    )
    rm -f "$claim_root/.${live_id}.live-owner.tmp.test"
fi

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

# Ignore only the generated roots, not same-named directories inside the source tree.
mkdir -p "$SECURITY_REPO/build" "$SECURITY_REPO/project/build"
printf 'preview placeholder\n' > "$SECURITY_REPO/build/.env"
if ! MALRYNTH_SCAN_ROOT="$SECURITY_REPO" "$ROOT/tools/scan-secrets" --worktree >/dev/null 2>&1; then
    echo 'worktree security audit reported a checkout-root generated file' >&2
    exit 1
fi
printf 'preview placeholder\n' > "$SECURITY_REPO/project/build/.env"
if nested_scan=$(MALRYNTH_SCAN_ROOT="$SECURITY_REPO" "$ROOT/tools/scan-secrets" --worktree 2>&1); then
    echo 'worktree security audit missed an ignored credential-sensitive filename in the source tree' >&2
    exit 1
fi
if ! grep -Fq 'project/build/.env (filename indicates credential material)' <<< "$nested_scan"; then
    printf '%s\n' "$nested_scan" >&2
    echo 'worktree security audit failed for an unexpected reason' >&2
    exit 1
fi
rm -f "$SECURITY_REPO/build/.env" "$SECURITY_REPO/project/build/.env"

printf '%s\n' "$credential" > "$SECURITY_REPO/staged.txt"
git -C "$SECURITY_REPO" add staged.txt
if MALRYNTH_SCAN_ROOT="$SECURITY_REPO" "$ROOT/tools/scan-secrets" --staged >/dev/null 2>&1; then
    echo 'staged security audit missed a credential-shaped value' >&2
    exit 1
fi
git -C "$SECURITY_REPO" reset -q -- staged.txt
rm -f "$SECURITY_REPO/staged.txt"

# Staged rename whose working-tree file has been sanitized must still be caught in the index.
printf 'clean\n' > "$SECURITY_REPO/old-name.txt"
git -C "$SECURITY_REPO" add old-name.txt
git -C "$SECURITY_REPO" commit -q -m 'add rename source'
git -C "$SECURITY_REPO" mv old-name.txt renamed.txt
printf '%s\n' "$credential" > "$SECURITY_REPO/renamed.txt"
git -C "$SECURITY_REPO" add renamed.txt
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

# Scanner distinguishes an incomplete scan from a match and never reports clean
# when its inventory or object reader fails. Use a disposable repository and
# inject command failures, not real credentials or unreadable user files.
scanner="$ROOT/tools/scan-secrets"
real_git=$(command -v git)
mock_bin="$TEMP/mock-scanner-bin"
mkdir -p "$mock_bin"
cat >"$mock_bin/git" <<'GIT'
#!/usr/bin/env bash
if [[ "$1" == "$MOCK_SCAN_GIT_FAIL" ]]; then exit 67; fi
if [[ "$1" == cat-file && "${2:-}" == blob && "$MOCK_SCAN_GIT_FAIL" == blob ]]; then
    exit 68
fi
exec "$MOCK_REAL_GIT" "$@"
GIT
chmod +x "$mock_bin/git"

assert_scan_incomplete() {
    local expected="$1" rc=0 output
    shift
    output=$("$@" 2>&1) || rc=$?
    if [[ "$rc" != 2 || "$output" != *"$expected"* || "$output" == *'no secrets detected'* ]]; then
        printf 'expected incomplete scan, got exit %s: %s\n' "$rc" "$output" >&2
        exit 1
    fi
}

assert_scan_incomplete 'cannot enumerate worktree paths' \
    env PATH="$mock_bin:$PATH" MOCK_REAL_GIT="$real_git" MOCK_SCAN_GIT_FAIL=ls-files \
    MALRYNTH_SCAN_ROOT="$SECURITY_REPO" "$scanner" --worktree
assert_scan_incomplete 'could not read or scan whitespace.txt' \
    env PATH="$mock_bin:$PATH" MOCK_REAL_GIT="$real_git" MOCK_SCAN_GIT_FAIL=blob \
    MALRYNTH_SCAN_ROOT="$SECURITY_REPO" "$scanner" --staged
assert_scan_incomplete 'cannot enumerate history objects' \
    env PATH="$mock_bin:$PATH" MOCK_REAL_GIT="$real_git" MOCK_SCAN_GIT_FAIL=rev-list \
    MALRYNTH_SCAN_ROOT="$SECURITY_REPO" "$scanner" --history

# Git emits literal NUL-delimited paths regardless of core.quotePath.
# A legal spaced filename must be scanned from index bytes.
quoted_path='spaced filename.txt'
printf '%s\n' "$credential" >"$SECURITY_REPO/$quoted_path"
git -C "$SECURITY_REPO" add -- "$quoted_path"
rc=0
output=$(MALRYNTH_SCAN_ROOT="$SECURITY_REPO" "$scanner" --staged 2>&1) || rc=$?
[[ "$rc" == 1 && "$output" == *'matches /'* && "$output" != *"$credential"* ]]

# A history scan requires a complete reachable history and reports only paths,
# object IDs and pattern classes, never matching bytes.
git -C "$SECURITY_REPO" commit -q -m 'inert scanner fixture'
rc=0
output=$(MALRYNTH_SCAN_ROOT="$SECURITY_REPO" "$scanner" --history 2>&1) || rc=$?
[[ "$rc" == 1 && "$output" == *'potential secret: blob '* && "$output" != *"$credential"* ]]
git clone -q --depth=1 "file://$SECURITY_REPO" "$TEMP/shallow-scanner"
assert_scan_incomplete 'history checkout is shallow' \
    env MALRYNTH_SCAN_ROOT="$TEMP/shallow-scanner" "$scanner" --history

# Credential shapes and encodings. Every token is assembled here so none appears literally.
body='123456789012345678901234567890123456'
assert_detects() {
    local label="$1" repo="$TEMP/shape" rc=0
    rm -rf "$repo"; git init -q "$repo"
    cat >"$repo/${2:-fixture}"
    MALRYNTH_SCAN_ROOT="$repo" "$scanner" --worktree >/dev/null 2>&1 || rc=$?
    [[ "$rc" == 1 ]] || { echo "scanner missed: $label (exit $rc)" >&2; exit 1; }
}
printf '%s\n' "$credential" | iconv -f ascii -t utf-16le | assert_detects 'UTF-16 file'
printf '\0%s\n' "$credential" | assert_detects 'file containing a NUL byte'
printf 'sk-%s-%s\n' ant "api03-$body" | assert_detects 'sk-ant key'
printf 'sk-%s-%s\n' proj "$body" | assert_detects 'sk-proj key'
printf 'AWS_SECRET_%s=x\n' ACCESS_KEY | assert_detects 'upper-case AWS secret variable'
printf 'gh%s_%s\n' u "$body" | assert_detects 'ghu token'
printf 'gh%s_%s\n' r "$body" | assert_detects 'ghr token'
printf 'AS%s%s\n' IA ABCDEFGHIJKLMNOP | assert_detects 'ASIA temporary key id'
printf 'placeholder\n' | assert_detects '*.key file name' signing.key

# Hooks: pushed history is scanned, and the scanner test seam cannot redirect them.
HOOK_REPO="$TEMP/hook-repo"
git init -q --bare "$TEMP/hook-remote"
git init -q -b main "$HOOK_REPO"
mkdir -p "$TEMP/empty-scan-root"; git init -q "$TEMP/empty-scan-root"
mkdir -p "$HOOK_REPO/tools/hooks"
cp "$ROOT/tools/lib.sh" "$ROOT/tools/scan-secrets" "$HOOK_REPO/tools/"
cp "$ROOT/tools/hooks/pre-commit" "$ROOT/tools/hooks/pre-push" "$HOOK_REPO/tools/hooks/"
chmod +x "$HOOK_REPO"/tools/scan-secrets "$HOOK_REPO"/tools/hooks/*
hook_git() { git -C "$HOOK_REPO" -c user.email=test@example.invalid -c user.name='Malrynth test' "$@"; }
hook_git add tools
hook_git commit -q -m baseline
hook_git remote add origin "$TEMP/hook-remote"
hook_git config core.hooksPath tools/hooks
hook_git push -q origin main >/dev/null 2>&1 || { echo 'pre-push refused a clean new main' >&2; exit 1; }

assert_push_refused() {
    local label="$1" output remote=origin
    shift
    if (( $# == 2 )); then remote="$1"; shift; fi
    if output=$(hook_git push "$remote" "$@" 2>&1); then
        echo "pre-push accepted $label" >&2; exit 1
    fi
    if [[ "$output" != *'potential secret'* || "$output" == *"$credential"* ]]; then
        printf '%s\n' "$output" >&2
        echo "pre-push refused $label for an unexpected reason" >&2; exit 1
    fi
}
# Commits below bypass pre-commit on purpose: that is the case pre-push has to catch.
commit_then_remove() {
    hook_git checkout -q -b "$1" main
    printf '%s\n' "$2" >"$HOOK_REPO/$3"
    hook_git add -f "$3"; hook_git commit -q --no-verify -m add
    hook_git rm -q "$3"; hook_git commit -q --no-verify -m remove
}
commit_then_remove new-branch "$credential" leaked.txt
assert_push_refused 'a removed secret on a new branch' new-branch
hook_git checkout -q main
assert_push_refused 'a removed secret on a branch that is not checked out' new-branch
MALRYNTH_SCAN_ROOT="$TEMP/empty-scan-root" assert_push_refused 'with MALRYNTH_SCAN_ROOT set' new-branch
commit_then_remove key-name placeholder signing.key
if hook_git push -q origin key-name >/dev/null 2>&1; then
    echo 'pre-push accepted a removed credential file name' >&2; exit 1
fi

# A remote given as a path with a space is one argument, not extra revisions.
git init -q --bare "$TEMP/spaced remote"
assert_push_refused 'a removed secret pushed to a path with a space' "$TEMP/spaced remote" new-branch
hook_git push -q "$TEMP/spaced remote" main >/dev/null 2>&1 \
    || { echo 'pre-push refused a clean push to a path with a space' >&2; exit 1; }

hook_git checkout -q -b clean main
printf 'clean\n' >"$HOOK_REPO/clean.txt"; hook_git add clean.txt; hook_git commit -q -m clean
hook_git push -q origin clean >/dev/null 2>&1 || { echo 'pre-push refused a clean new branch' >&2; exit 1; }
# Existing remote ref: only the commits above the remote tip are new.
printf '%s\n' "$credential" >"$HOOK_REPO/later.txt"; hook_git add later.txt; hook_git commit -q --no-verify -m add
hook_git rm -q later.txt; hook_git commit -q --no-verify -m remove
assert_push_refused 'a removed secret on an existing branch' clean

printf '%s\n' "$credential" >"$HOOK_REPO/staged.txt"; hook_git add staged.txt
if (cd "$HOOK_REPO" && MALRYNTH_SCAN_ROOT="$TEMP/empty-scan-root" tools/hooks/pre-commit >/dev/null 2>&1); then
    echo 'pre-commit followed MALRYNTH_SCAN_ROOT away from its repository' >&2; exit 1
fi

# Boot gates must fail when the runner never wrote a log, whatever an earlier run left behind.
GATE="$TEMP/gate"
mkdir -p "$GATE/tools" "$GATE/build" "$GATE/bin" "$GATE/esp/malrynth" "$GATE/esp/EFI/BOOT" \
    "$GATE/target/x86_64-unknown-none/release"
cp "$ROOT/tools/lib.sh" "$ROOT/tools/check-panic-path" "$ROOT/tools/check-fault-path" "$GATE/tools/"
stub() { printf '#!/usr/bin/env bash\n%s\n' "$2" >"$GATE/$1"; chmod +x "$GATE/$1"; }
stub bin/cargo 'exit 0'
stub bin/python3 'exit 0'
stub tools/build 'exit 0'
stub tools/symbolize 'echo frame+0x1'
stub tools/run-qemu 'exit 1'
: >"$GATE/target/x86_64-unknown-none/release/malrynth-kernel"
: >"$GATE/esp/EFI/BOOT/BOOTX64.EFI"
stale_log() {
    printf '%s\n' 'KERNEL PANIC' '  at a.rs:1:1' 'panic-test: this panic is intentional' \
        'backtrace:' '  #0 0x0000000000000001' '  #1 0x0000000000000002' \
        MALRYNTH_M1A_MEMORY_OK MALRYNTH_M1B_VMEM_OK MALRYNTH_M1C_EXCEPTIONS_OK \
        MALRYNTH_M1D_LOCAL_TIMER_OK MALRYNTH_M1D_IOAPIC_OK MALRYNTH_M1E_MADT_OK \
        MALRYNTH_M0_BOOT_FAIL >"$GATE/build/serial.log"
}
for gate in check-panic-path check-fault-path; do
    stale_log
    if output=$(CARGO_TARGET_DIR="$GATE/target" PATH="$GATE/bin:$PATH" "$GATE/tools/$gate" 2>&1); then
        echo "$gate passed although the runner wrote no log" >&2; exit 1
    fi
    if [[ "$output" != *'did not produce a serial log'* ]]; then
        printf '%s\n' "$output" >&2
        echo "$gate failed for an unexpected reason" >&2; exit 1
    fi
done

# A double-fault handler runs strictly below the IST1 stack top.
if python3 -c 'import re' >/dev/null 2>&1; then
    stub tools/run-qemu 'while (( $# )); do [[ "$1" == --serial-log ]] && log="$2"; shift; done
printf "handler_rsp: %s\nerror_code: 0x0\n" "$STUB_RSP" >"$log"; exit 1'
    ist_output() {
        CARGO_TARGET_DIR="$GATE/target" STUB_RSP="$1" "$GATE/tools/check-fault-path" 2>&1 || true
    }
    # cargo stays stubbed; python3 must be the real one here.
    rm "$GATE/bin/python3"
    [[ "$(PATH="$GATE/bin:$PATH" ist_output 0xffffe0000001c000)" == *'did not execute on IST1'* ]] \
        || { echo 'check-fault-path accepted handler_rsp at the stack top' >&2; exit 1; }
    [[ "$(PATH="$GATE/bin:$PATH" ist_output 0xffffe0000001bff8)" == *'IST1 handler_rsp and error_code=0 verified'* ]] \
        || { echo 'check-fault-path rejected handler_rsp below the stack top' >&2; exit 1; }
fi

echo 'engineering tool regressions passed'
