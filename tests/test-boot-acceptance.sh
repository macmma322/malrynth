#!/usr/bin/env bash
# Stage-aware boot acceptance regression suite (POSIX).
#
# Exercises `classify_boot_serial` and `tools/run-qemu` against:
#   - complete M1B and M1C marker sequences
#   - missing M1B marker
#   - missing earlier M1A or M0 milestone marker
#   - failure marker after success markers
#   - invalid marker substrings / unknown MALRYNTH_ markers
#   - duplicate / out-of-order contradictory markers
#   - unexpected kernel panic during normal boot
#   - premature process termination
#   - boot timeout
#   - explicit earlier-stage (`--stage M0`, `--stage M1A`) compatibility
set -Eeuo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
source "${ROOT}/tools/lib.sh"

TEMP="$(mktemp -d)"
cleanup() { rm -rf "${TEMP}"; }
trap cleanup EXIT

assert_eq() {
    local actual="$1" expected="$2" label="$3"
    if [[ "${actual}" != "${expected}" ]]; then
        echo "FAIL: ${label}: expected '${expected}', got '${actual}'" >&2
        exit 1
    fi
}

# 1. Complete M1B marker sequence succeeds.
assert_eq \
    "$(classify_boot_serial M1B $'MALRYNTH_M1A_MEMORY_OK\nMALRYNTH_M1B_VMEM_OK\nMALRYNTH_M0_BOOT_OK\n')" \
    "ok" \
    "complete M1B sequence"

# 1b. Complete M1C marker sequence succeeds.
assert_eq \
    "$(classify_boot_serial M1C $'MALRYNTH_M1A_MEMORY_OK\nMALRYNTH_M1B_VMEM_OK\nMALRYNTH_M1C_EXCEPTIONS_OK\nMALRYNTH_M0_BOOT_OK\n')" \
    "ok" \
    "complete M1C sequence"

# 1c. A final M0 marker without M1C is rejected at the M1C stage.
assert_eq \
    "$(classify_boot_serial M1C $'MALRYNTH_M1A_MEMORY_OK\nMALRYNTH_M1B_VMEM_OK\nMALRYNTH_M0_BOOT_OK\n')" \
    "missing-stage-marker" \
    "missing M1C marker"

# 2. Missing M1B marker is rejected immediately once M0 completion marker arrives.
assert_eq \
    "$(classify_boot_serial M1B $'MALRYNTH_M1A_MEMORY_OK\nMALRYNTH_M0_BOOT_OK\n')" \
    "missing-stage-marker" \
    "missing M1B marker"

# 3. Missing earlier M1A marker is rejected even when M1B and M0 markers appear.
assert_eq \
    "$(classify_boot_serial M1B $'MALRYNTH_M1B_VMEM_OK\nMALRYNTH_M0_BOOT_OK\n')" \
    "missing-stage-marker" \
    "missing earlier M1A marker"

# 4. Missing M0 final marker stays pending until process exit or timeout.
assert_eq \
    "$(classify_boot_serial M1B $'MALRYNTH_M1A_MEMORY_OK\nMALRYNTH_M1B_VMEM_OK\n')" \
    "pending" \
    "missing final M0 marker"

# 5. Failure marker after all success markers overrides success!
assert_eq \
    "$(classify_boot_serial M1B $'MALRYNTH_M1A_MEMORY_OK\nMALRYNTH_M1B_VMEM_OK\nMALRYNTH_M0_BOOT_OK\nMALRYNTH_M0_BOOT_FAIL\n')" \
    "fail-marker" \
    "failure marker after success"

# 6. Invalid marker substrings and unknown MALRYNTH_ tokens are rejected.
assert_eq \
    "$(classify_boot_serial M1B $'MALRYNTH_M1A_MEMORY_OK\nPREFIX_MALRYNTH_M1B_VMEM_OK\nMALRYNTH_M0_BOOT_OK\n')" \
    "malformed-marker" \
    "invalid prefix marker substring"
assert_eq \
    "$(classify_boot_serial M1B $'MALRYNTH_M1A_MEMORY_OK\nMALRYNTH_M1B_VMEM_OK\nMALRYNTH_M0_BOOT_OK extra\n')" \
    "malformed-marker" \
    "invalid suffix marker substring"

# 7. Duplicate or out-of-order markers are rejected.
assert_eq \
    "$(classify_boot_serial M1B $'MALRYNTH_M1A_MEMORY_OK\nMALRYNTH_M1A_MEMORY_OK\nMALRYNTH_M1B_VMEM_OK\nMALRYNTH_M0_BOOT_OK\n')" \
    "contradictory-marker" \
    "duplicate stage marker"
assert_eq \
    "$(classify_boot_serial M1B $'MALRYNTH_M1B_VMEM_OK\nMALRYNTH_M1A_MEMORY_OK\nMALRYNTH_M0_BOOT_OK\n')" \
    "missing-stage-marker" \
    "out-of-order M1B before M1A"

# 8. Unexpected kernel panic or exception fault is rejected even if success markers exist.
assert_eq \
    "$(classify_boot_serial M1B $'MALRYNTH_M1A_MEMORY_OK\nMALRYNTH_M1B_VMEM_OK\nKERNEL PANIC\nMALRYNTH_M0_BOOT_OK\n')" \
    "unexpected-panic" \
    "unexpected kernel panic"

# 9. Earlier-stage compatibility (`M0` and `M1A`) works when explicitly requested.
assert_eq \
    "$(classify_boot_serial M0 $'MALRYNTH_M0_BOOT_OK\n')" \
    "ok" \
    "explicit M0 compatibility"
assert_eq \
    "$(classify_boot_serial M1A $'MALRYNTH_M1A_MEMORY_OK\nMALRYNTH_M0_BOOT_OK\n')" \
    "ok" \
    "explicit M1A compatibility"

# 10. End-to-end `tools/run-qemu` supervisor tests:
# 10a. Premature process termination (exit 0 with partial output) MUST fail.
LOG_EXIT="${TEMP}/premature.log"
if "${ROOT}/tools/run-qemu" --stage M1B --timeout 3 --quiet --serial-log "${LOG_EXIT}" -- \
    python3 -c "from pathlib import Path; Path('${LOG_EXIT}').write_text('MALRYNTH_M1A_MEMORY_OK\n')" >/dev/null 2>&1
then
    echo "FAIL: premature process exit unexpectedly passed" >&2
    exit 1
fi

# 10b. Missing M1B marker in supervised process MUST fail fast without waiting for timeout.
LOG_NOM1B="${TEMP}/nom1b.log"
if "${ROOT}/tools/run-qemu" --stage M1B --timeout 5 --quiet --serial-log "${LOG_NOM1B}" -- \
    python3 -c "import time; from pathlib import Path; Path('${LOG_NOM1B}').write_text('MALRYNTH_M1A_MEMORY_OK\nMALRYNTH_M0_BOOT_OK\n'); time.sleep(10)" >/dev/null 2>&1
then
    echo "FAIL: missing M1B marker unexpectedly passed" >&2
    exit 1
fi

# 10c. Boot timeout (process hangs with incomplete markers) MUST fail and terminate child.
LOG_TIMEOUT="${TEMP}/timeout.log"
if "${ROOT}/tools/run-qemu" --stage M1B --timeout 1 --quiet --serial-log "${LOG_TIMEOUT}" -- \
    python3 -c "import time; time.sleep(30)" >/dev/null 2>&1
then
    echo "FAIL: hanging process unexpectedly passed timeout gate" >&2
    exit 1
fi

# 10d. Complete M1B supervised output succeeds, and explicit `--stage M1A` compatibility succeeds.
LOG_OK="${TEMP}/ok.log"
"${ROOT}/tools/run-qemu" --stage M1B --timeout 5 --quiet --serial-log "${LOG_OK}" -- \
    python3 -c "import time; from pathlib import Path; Path('${LOG_OK}').write_text('MALRYNTH_M1A_MEMORY_OK\nMALRYNTH_M1B_VMEM_OK\nMALRYNTH_M0_BOOT_OK\n'); time.sleep(2)" >/dev/null

LOG_M1A="${TEMP}/m1a.log"
"${ROOT}/tools/run-qemu" --stage M1A --timeout 5 --quiet --serial-log "${LOG_M1A}" -- \
    python3 -c "import time; from pathlib import Path; Path('${LOG_M1A}').write_text('MALRYNTH_M1A_MEMORY_OK\nMALRYNTH_M0_BOOT_OK\n'); time.sleep(2)" >/dev/null

echo "stage-aware boot acceptance regressions passed"
