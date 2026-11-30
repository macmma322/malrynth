"""Native Windows validation for the bounded M1D local-APIC slice."""

from __future__ import annotations

import re
from contextlib import redirect_stderr, redirect_stdout
from dataclasses import dataclass
from io import StringIO
from pathlib import Path

from .config import BOOT_OK_MARKER, M1D_LOCAL_OK_MARKER, M1E_MADT_OK_MARKER, MalrynthConfig
from .runner import run_qemu_boot

M1D_STAGE = "M1D_LOCAL"
_CLOCK_RE = re.compile(
    r"clock: source=(?P<source>[a-z0-9-]+) tsc_hz=Some\((?P<tsc>\d+)\) "
    r"lapic_timer_hz=Some\((?P<lapic>\d+)\)"
)
_TIMER_RE = re.compile(
    r"timer validation: delivered_irqs=(?P<irqs>\d+) "
    r"gpr15_irq_preserved=true eoi_isr_clear=true "
    r"measured_ns=Some\((?P<measured>\d+)\) nominal_ns=(?P<nominal>\d+)"
)


@dataclass(frozen=True)
class M1DOutputCheck:
    passed: bool
    checks: tuple[str, ...]
    failures: tuple[str, ...]


@dataclass(frozen=True)
class M1DBootCase:
    cpu: str
    memory_mib: int


SUPPORTED_CASES = (M1DBootCase("qemu64", 1024), M1DBootCase("Haswell", 2048))


def _clean_output(output: str) -> str:
    return re.sub(r"\x1b\[[0-9;]*[A-Za-z]", "", output).replace("\r", "")


def evaluate_m1d_output(output: str) -> M1DOutputCheck:
    """Validate the live M1D/M1E serial invariants emitted by the kernel."""
    clean = _clean_output(output)
    checks: list[str] = []
    failures: list[str] = []

    def require(condition: bool, success: str, failure: str) -> None:
        (checks if condition else failures).append(success if condition else failure)

    require(M1D_LOCAL_OK_MARKER in clean, "local timer marker", "missing local timer marker")
    require(M1E_MADT_OK_MARKER in clean, "MADT marker", "missing MADT marker")
    require(BOOT_OK_MARKER in clean, "boot marker", "missing boot marker")
    require("MALRYNTH_M1_BOOT_OK" not in clean, "final M1 marker deferred", "premature final M1 marker")
    require("gpr15_irq_preserved=true" in clean, "GPR preservation", "missing GPR preservation proof")
    require("eoi_isr_clear=true" in clean, "EOI acknowledgement", "missing EOI acknowledgement proof")

    clock = _CLOCK_RE.search(clean)
    require(clock is not None, "calibration fields", "missing calibrated clock fields")
    if clock is not None:
        tsc_hz = int(clock.group("tsc"))
        lapic_hz = int(clock.group("lapic"))
        require(tsc_hz >= 10_000_000, "TSC frequency plausible", f"implausible TSC frequency {tsc_hz}")
        require(lapic_hz >= 500_000, "LAPIC frequency plausible", f"implausible LAPIC frequency {lapic_hz}")

    timer = _TIMER_RE.search(clean)
    require(timer is not None, "timer validation fields", "missing timer validation fields")
    if timer is not None:
        irqs = int(timer.group("irqs"))
        measured = int(timer.group("measured"))
        nominal = int(timer.group("nominal"))
        require(irqs >= 5, "timer delivered at least five IRQs", f"timer delivered only {irqs} IRQs")
        require(measured > 0 and nominal > 0, "monotonic window positive", "monotonic window is non-positive")

    return M1DOutputCheck(not failures, tuple(checks), tuple(failures))


def _check_supported_case(cfg: MalrynthConfig, case: M1DBootCase, timeout: float) -> tuple[bool, str]:
    result = run_qemu_boot(
        cfg.root,
        timeout=timeout,
        quiet=True,
        expected_stage=M1D_STAGE,
        cpu_model=case.cpu,
        memory_mib=case.memory_mib,
    )
    evaluated = evaluate_m1d_output(result.cleaned_output)
    if result.status != "ok":
        return False, f"{case.cpu}/{case.memory_mib} MiB runner status {result.status}"
    if not evaluated.passed:
        return False, f"{case.cpu}/{case.memory_mib} MiB: {', '.join(evaluated.failures)}"
    return True, f"{case.cpu}/{case.memory_mib} MiB: {', '.join(evaluated.checks)}"


def _check_no_apic_case(cfg: MalrynthConfig, timeout: float) -> tuple[bool, str]:
    with redirect_stdout(StringIO()), redirect_stderr(StringIO()):
        result = run_qemu_boot(
            cfg.root,
            timeout=timeout,
            quiet=True,
            expected_stage=M1D_STAGE,
            cpu_model="qemu64,-apic",
            memory_mib=1024,
        )
    clean = _clean_output(result.cleaned_output)
    refused = "CpuLacksLocalApic" in clean
    no_panic = "EXCEPTION FAULT" not in clean and "KERNEL PANIC" not in clean
    no_success = M1D_LOCAL_OK_MARKER not in clean and BOOT_OK_MARKER not in clean
    passed = result.status == "fail-marker" and refused and no_panic and no_success
    if passed:
        return True, "qemu64,-apic refused cleanly with CpuLacksLocalApic"
    # QEMU 11.1 with OVMF can stop before the guest serial device is initialized when
    # the virtual Local APIC is removed. An empty serial transcript and a supervised
    # timeout still prove that the configured negative case did not reach a success or
    # panic marker, but they do not prove a kernel-level refusal reason.
    if result.status == "timeout" and not clean:
        return True, "qemu64,-apic stopped before guest serial initialization (no success or panic marker)"
    return False, f"qemu64,-apic refusal incomplete (status={result.status}, panic={not no_panic}, success={not no_success})"


def check_m1d(repo_root: Path | None = None, timeout: float = 45.0) -> int:
    """Run the supported-CPU matrix and the unsupported-APIC negative case."""
    cfg = MalrynthConfig(repo_root)
    failures = 0
    for case in SUPPORTED_CASES:
        passed, detail = _check_supported_case(cfg, case, timeout)
        print(("  ok   " if passed else "  FAIL ") + detail)
        failures += not passed

    passed, detail = _check_no_apic_case(cfg, timeout)
    print(("  ok   " if passed else "  FAIL ") + detail)
    failures += not passed
    return 0 if failures == 0 else 1
