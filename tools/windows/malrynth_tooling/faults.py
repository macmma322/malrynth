"""Native Windows validation for the 10-case M1C controlled-fault regression suite."""

from __future__ import annotations

import os
import re
import shutil
import subprocess
import sys
import tempfile
from dataclasses import dataclass
from pathlib import Path

from .build import build_image
from .config import (
    BOOT_FAIL_MARKER,
    BOOT_OK_MARKER,
    M1A_OK_MARKER,
    M1B_OK_MARKER,
    M1C_OK_MARKER,
    M1D_IOAPIC_OK_MARKER,
    M1D_LOCAL_OK_MARKER,
    M1E_MADT_OK_MARKER,
    MalrynthConfig,
    TARGET_KERNEL,
)
from .runner import run_qemu_boot
from .util import format_fail, format_info, format_ok, strip_ansi
from .verify import validate_kernel_elf


@dataclass(frozen=True)
class FaultCaseSpec:
    name: str
    expected_vector: int
    expected_pf_line: str = ""
    expected_cr2_prefix: str = ""


FAULT_CASES: tuple[FaultCaseSpec, ...] = (
    FaultCaseSpec(
        "unmapped",
        14,
        "page_fault: cause=NON_PRESENT_PAGE access=READ mode=SUPERVISOR rsvd=false",
        "cr2: 0xfffff40000001000",
    ),
    FaultCaseSpec(
        "guard-page",
        14,
        "page_fault: cause=NON_PRESENT_PAGE access=WRITE mode=SUPERVISOR rsvd=false",
        "cr2: 0xffffe00000003ff8",
    ),
    FaultCaseSpec(
        "ro-write",
        14,
        "page_fault: cause=PROTECTION_VIOLATION access=WRITE mode=SUPERVISOR rsvd=false",
        "cr2: 0xffffffff80",
    ),
    FaultCaseSpec(
        "text-write",
        14,
        "page_fault: cause=PROTECTION_VIOLATION access=WRITE mode=SUPERVISOR rsvd=false",
        "cr2: 0xffffffff80",
    ),
    FaultCaseSpec(
        "exec-alias",
        14,
        "page_fault: cause=NON_PRESENT_PAGE access=WRITE mode=SUPERVISOR rsvd=false",
        "cr2: 0xffff800010",
    ),
    FaultCaseSpec(
        "nx-exec",
        14,
        "page_fault: cause=PROTECTION_VIOLATION access=INSTRUCTION_FETCH mode=SUPERVISOR rsvd=false",
        "cr2: 0xffffe000000",
    ),
    FaultCaseSpec("invalid-opcode", 6),
    FaultCaseSpec("divide-error", 0),
    FaultCaseSpec("general-protection", 13),
    FaultCaseSpec("double-fault", 8),
)

PREREQ_MARKERS: tuple[str, ...] = (
    M1A_OK_MARKER,
    M1B_OK_MARKER,
    M1C_OK_MARKER,
    M1D_LOCAL_OK_MARKER,
    M1D_IOAPIC_OK_MARKER,
    M1E_MADT_OK_MARKER,
    BOOT_FAIL_MARKER,
)


def evaluate_fault_case_output(spec: FaultCaseSpec, raw_output: str) -> tuple[bool, list[str]]:
    """Validate serial diagnostics for one controlled M1C fault case."""
    clean = strip_ansi(raw_output).replace("\r", "")
    lines = [line.strip() for line in clean.splitlines() if line.strip()]
    failures: list[str] = []

    for marker in PREREQ_MARKERS:
        if marker not in lines:
            failures.append(f"missing {marker}")

    if f"fault-test: injecting case '{spec.name}'" not in lines:
        failures.append(f"fault occurred before reaching target injection '{spec.name}'")

    if any(line.startswith("EXCEPTION FAULT (NESTED)") for line in lines):
        failures.append("nested exception occurred inside fault handler")

    exc_count = sum(1 for line in lines if line == "EXCEPTION FAULT")
    has_vec = any(line.startswith(f"vector: {spec.expected_vector} ") for line in lines)
    if exc_count != 1 or not has_vec:
        failures.append(
            f"expected single EXCEPTION FAULT with vector {spec.expected_vector} (saw count={exc_count})"
        )

    if spec.expected_pf_line and spec.expected_pf_line not in lines:
        failures.append(f"missing '{spec.expected_pf_line}'")

    if spec.expected_cr2_prefix and not any(
        line.startswith(spec.expected_cr2_prefix) for line in lines
    ):
        failures.append(f"missing CR2 prefix '{spec.expected_cr2_prefix}'")

    if spec.name == "double-fault":
        m_rsp = re.search(r"handler_rsp:\s+(0x[0-9a-fA-F]+)", clean)
        m_err = re.search(r"error_code:\s+(0x[0-9a-fA-F]+)", clean)
        if not m_rsp or not m_err:
            failures.append("missing handler_rsp or error_code on double-fault")
        else:
            rsp = int(m_rsp.group(1), 16)
            err = int(m_err.group(1), 16)
            if not (0xFFFF_E000_0001_8000 <= rsp <= 0xFFFF_E000_0001_C000 and err == 0):
                failures.append(
                    f"double-fault did not execute on IST1 with error_code=0 (rsp={rsp:#x}, err={err:#x})"
                )

    if BOOT_OK_MARKER in lines:
        failures.append("unexpected BOOT_OK_MARKER emitted")

    return (len(failures) == 0, failures)


def _rebuild_fault_kernel_only(
    cfg: MalrynthConfig, target_dir: Path, esp_dir: Path, case_name: str
) -> bool:
    kernel_env = os.environ.copy()
    kernel_env["CARGO_ENCODED_RUSTFLAGS"] = cfg.kernel_encoded_rustflags
    kernel_env.pop("RUSTFLAGS", None)
    kernel_env["CARGO_TARGET_DIR"] = str(target_dir)
    kernel_env["MALRYNTH_FAULT_CASE"] = case_name
    res = subprocess.run(
        [
            "cargo",
            "build", "--locked",
            "-p",
            "malrynth-kernel",
            "--target",
            TARGET_KERNEL,
            "--release",
            "--features",
            "fault-test",
        ],
        cwd=str(cfg.root),
        env=kernel_env,
        capture_output=True,
        text=True,
    )
    if res.returncode != 0:
        print(format_fail(f"{case_name}: kernel build failed:\n{res.stderr}"), file=sys.stderr)
        return False
    kernel_bin = target_dir / TARGET_KERNEL / "release" / "malrynth-kernel"
    if not kernel_bin.is_file():
        print(format_fail(f"{case_name}: missing compiled kernel {kernel_bin}"), file=sys.stderr)
        return False
    validate_kernel_elf(kernel_bin)
    shutil.copy2(kernel_bin, esp_dir / "malrynth" / "kernel.elf")
    return True


def check_fault_path(repo_root: Path | None = None, timeout: float = 45.0) -> int:
    """Build and boot all 10 M1C controlled-fault cases in an isolated run-scoped directory."""
    cfg = MalrynthConfig(repo_root)
    failures = 0
    with tempfile.TemporaryDirectory(prefix="malrynth-fault-suite-") as temp_dir:
        root = Path(temp_dir)
        fault_esp = root / "esp"
        fault_target = root / "target"
        first = FAULT_CASES[0]
        print(format_info(f"staging isolated fault-test ESP (initial case: {first.name})"))
        if (
            build_image(
                cfg.root,
                esp_dir=fault_esp,
                cargo_target_dir=fault_target,
                fault_test_case=first.name,
            )
            != 0
        ):
            print(format_fail("initial fault-test build failed"), file=sys.stderr)
            return 1

        for idx, spec in enumerate(FAULT_CASES):
            if idx > 0 and not _rebuild_fault_kernel_only(
                cfg, fault_target, fault_esp, spec.name
            ):
                failures += 1
                continue
            boot = run_qemu_boot(
                cfg.root,
                timeout=timeout,
                quiet=True,
                esp_dir_override=fault_esp,
                expected_stage="M1D_LOCAL",
            )
            ok_case, errs = evaluate_fault_case_output(spec, boot.cleaned_output)
            if boot.status != "fail-marker":
                ok_case = False
                errs.append(f"runner status={boot.status} (expected fail-marker)")
            if ok_case:
                print(
                    format_ok(
                        f"{spec.name}: vector {spec.expected_vector} handled cleanly after M1A..M1E"
                    )
                )
            else:
                print(format_fail(f"{spec.name}: {'; '.join(errs)}"), file=sys.stderr)
                failures += 1

    if failures == 0:
        print(format_ok(f"all {len(FAULT_CASES)} M1C controlled-fault cases verified"))
        return 0
    print(format_fail(f"{failures} M1C fault case(s) failed"), file=sys.stderr)
    return 1
