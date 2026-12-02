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

# 1b. Complete M1C and M1D_LOCAL marker sequences succeed.
assert_eq \
    "$(classify_boot_serial M1C $'MALRYNTH_M1A_MEMORY_OK\nMALRYNTH_M1B_VMEM_OK\nMALRYNTH_M1C_EXCEPTIONS_OK\nMALRYNTH_M0_BOOT_OK\n')" \
    "ok" \
    "complete M1C sequence"
assert_eq \
    "$(classify_boot_serial M1D_LOCAL $'MALRYNTH_M1A_MEMORY_OK\nMALRYNTH_M1B_VMEM_OK\nMALRYNTH_M1C_EXCEPTIONS_OK\nMALRYNTH_M1D_LOCAL_TIMER_OK\nMALRYNTH_M1D_IOAPIC_OK\nMALRYNTH_M1E_MADT_OK\nMALRYNTH_M0_BOOT_OK\n')" \
    "ok" \
    "complete M1D_LOCAL sequence"
assert_eq \
    "$(classify_boot_serial M1D_LOCAL $'MALRYNTH_M1A_MEMORY_OK\nMALRYNTH_M1B_VMEM_OK\nMALRYNTH_M1C_EXCEPTIONS_OK\nMALRYNTH_M1D_LOCAL_TIMER_OK\nMALRYNTH_M1D_IOAPIC_OK\nMALRYNTH_M0_BOOT_OK\n')" \
    "missing-stage-marker" \
    "missing M1E_MADT_OK marker in M1D_LOCAL"
assert_eq \
    "$(classify_boot_serial M1D_LOCAL $'MALRYNTH_M1A_MEMORY_OK\nMALRYNTH_M1B_VMEM_OK\nMALRYNTH_M1C_EXCEPTIONS_OK\nMALRYNTH_M0_BOOT_OK\n')" \
    "missing-stage-marker" \
    "missing M1D_LOCAL marker"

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

# 11. Interactive QEMU argument construction & exec regression coverage:
#     Must construct all three `-drive` pairs directly (readonly CODE pflash, writable VARS pflash
#     in `${BUILD_DIR}/OVMF_VARS.fd`, and ESP/image drive) without fragile positional mutation,
#     adapt `-display` to graphical vs headless environments, and copy a writable VARS store.
STUB_BIN_DIR="${TEMP}/stub-bin"
STUB_ESP="${TEMP}/stub-esp"
STUB_BUILD="${TEMP}/stub-build"
mkdir -p "${STUB_BIN_DIR}" "${STUB_ESP}/EFI/BOOT" "${STUB_ESP}/malrynth"
printf 'MZstub' > "${STUB_ESP}/EFI/BOOT/BOOTX64.EFI"
printf '\x7fELFstub' > "${STUB_ESP}/malrynth/kernel.elf"

cat > "${STUB_BIN_DIR}/qemu-system-x86_64" <<'STUBEOF'
#!/usr/bin/env bash
set -euo pipefail
out="${MALRYNTH_STUB_QEMU_OUT:?}"
: > "${out}"
for arg in "$@"; do
    printf '%s\n' "${arg}" >> "${out}"
done
STUBEOF
chmod +x "${STUB_BIN_DIR}/qemu-system-x86_64"

if find_ovmf >/dev/null 2>&1; then
    read -r EXPECTED_CODE EXPECTED_VARS < <(find_ovmf)
    FAKE_IMG="${TEMP}/fake-esp.img"
    printf 'raw-img' > "${FAKE_IMG}"

    # 11a. `--print-args --interactive` in graphical environment (`DISPLAY=:0`)
    mapfile -t GUI_ARGS < <(
        DISPLAY=":0" WAYLAND_DISPLAY="" PATH="${STUB_BIN_DIR}:${PATH}" \
            "${ROOT}/tools/run-qemu" --interactive --print-args --drive-image "${FAKE_IMG}" --memory-mib 2048 --cpu Haswell --smp 2
    )
    python3 - "${EXPECTED_CODE}" "${BUILD_DIR}/OVMF_VARS.fd" "${FAKE_IMG}" "${GUI_ARGS[@]}" <<'PY'
import sys
code_path, vars_path, img_path = sys.argv[1], sys.argv[2], sys.argv[3]
args = sys.argv[4:]
assert args[0] == "qemu-system-x86_64", args
drives = [args[i + 1] for i, tok in enumerate(args[:-1]) if tok == "-drive"]
assert drives == [
    f"if=pflash,format=raw,readonly=on,file={code_path}",
    f"if=pflash,format=raw,file={vars_path}",
    f"format=raw,file={img_path}",
], f"unexpected -drive list: {drives}"
disp_idx = args.index("-display")
assert args[disp_idx + 1] == "default", f"expected default display when DISPLAY is set: {args}"
ser_idx = args.index("-serial")
assert args[ser_idx + 1] == "mon:stdio", f"expected mon:stdio in interactive mode: {args}"
assert args[args.index("-m") + 1] == "2048", args
assert args[args.index("-cpu") + 1] == "Haswell", args
assert args[args.index("-smp") + 1] == "2", args
PY

    # 11b. `--print-args --interactive` in headless environment (`DISPLAY="" WAYLAND_DISPLAY=""`)
    mapfile -t HEADLESS_INT_ARGS < <(
        DISPLAY="" WAYLAND_DISPLAY="" PATH="${STUB_BIN_DIR}:${PATH}" \
            "${ROOT}/tools/run-qemu" --interactive --print-args --drive-image "${FAKE_IMG}"
    )
    python3 - "${HEADLESS_INT_ARGS[@]}" <<'PY'
import sys
args = sys.argv[1:]
disp_idx = args.index("-display")
assert args[disp_idx + 1] == "none", f"expected -display none when no GUI display env is set: {args}"
PY

    # 11c. Full `exec` path (`--interactive` without `--print-args`) copies writable VARS and
    #      leaves zero leaked `qemu-run.*` directories.
    EXEC_OUT="${TEMP}/exec-args.txt"
    BEFORE_RUN_DIRS="$(find "${BUILD_DIR}" -maxdepth 1 -name 'qemu-run.*' 2>/dev/null | wc -l)"
    DISPLAY="" WAYLAND_DISPLAY="" MALRYNTH_STUB_QEMU_OUT="${EXEC_OUT}" PATH="${STUB_BIN_DIR}:${PATH}" \
        "${ROOT}/tools/run-qemu" --interactive --drive-image "${FAKE_IMG}" >/dev/null
    AFTER_RUN_DIRS="$(find "${BUILD_DIR}" -maxdepth 1 -name 'qemu-run.*' 2>/dev/null | wc -l)"
    assert_eq "${AFTER_RUN_DIRS}" "${BEFORE_RUN_DIRS}" "no leaked qemu-run temp dirs on interactive exec"
    [[ -f "${BUILD_DIR}/OVMF_VARS.fd" ]] || { echo "FAIL: interactive OVMF_VARS.fd was not created" >&2; exit 1; }
    grep -qxF "if=pflash,format=raw,readonly=on,file=${EXPECTED_CODE}" "${EXEC_OUT}"
    grep -qxF "if=pflash,format=raw,file=${BUILD_DIR}/OVMF_VARS.fd" "${EXEC_OUT}"
    grep -qxF "format=raw,file=${FAKE_IMG}" "${EXEC_OUT}"
    grep -qxF "mon:stdio" "${EXEC_OUT}"
fi

echo "stage-aware boot acceptance regressions passed"
