"""Native Windows validation for the bounded M1D local- and I/O-APIC slice."""

from __future__ import annotations

import re
import tempfile
from contextlib import redirect_stderr, redirect_stdout
from dataclasses import dataclass
from io import StringIO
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
)
from .runner import run_qemu_boot

M1D_STAGE = "M1D_LOCAL"

OUTCOME_PASS = "PASS"
OUTCOME_FAIL = "FAIL"
OUTCOME_INCONCLUSIVE = "INCONCLUSIVE"
OUTCOME_UNSUPPORTED_ENVIRONMENT = "UNSUPPORTED ENVIRONMENT"
OUTCOME_HARNESS_ERROR = "HARNESS ERROR"

SYNTHETIC_INJECTION_BANNER = "SYNTHETIC QUALIFICATION INJECTION:"
WINDOWS_STATUS_ACCESS_VIOLATION = 3221225477  # 0xC0000005

_CLOCK_RE = re.compile(
    r"clock: source=(?P<source>[a-z0-9-]+) tsc_hz=Some\((?P<tsc>\d+)\) "
    r"lapic_timer_hz=Some\((?P<lapic>\d+)\) invariant_tsc=(?P<invariant>true|false) "
    r"spread_ppm=(?P<spread>\d+)"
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


@dataclass(frozen=True)
class NegativeQualificationResult:
    classification: str
    detail: str
    synthetic: bool = False

    @property
    def passed(self) -> bool:
        return self.classification == OUTCOME_PASS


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

    lines = [line.strip() for line in clean.splitlines() if line.strip()]

    def exact_marker(marker: str, label: str) -> int | None:
        indices = [index for index, line in enumerate(lines) if line == marker]
        malformed = any(marker in line and line != marker for line in lines)
        require(not malformed, f"{label} marker syntax", f"malformed {label} marker")
        require(len(indices) == 1, f"single {label} marker", f"missing or duplicate {label} marker")
        return indices[0] if len(indices) == 1 else None

    local_index = exact_marker(M1D_LOCAL_OK_MARKER, "local timer")
    ioapic_index = exact_marker(M1D_IOAPIC_OK_MARKER, "I/O APIC")
    madt_index = exact_marker(M1E_MADT_OK_MARKER, "MADT")
    boot_index = exact_marker(BOOT_OK_MARKER, "boot")
    require(
        local_index is not None and madt_index is not None and local_index < madt_index,
        "MADT follows local timer",
        "MADT marker is out of order",
    )
    require(
        local_index is not None and ioapic_index is not None and local_index < ioapic_index,
        "I/O APIC follows local timer",
        "I/O APIC marker is out of order",
    )
    summary_index = next(
        (
            index
            for index, line in enumerate(lines)
            if line.startswith("rsdp=") and (madt_index is None or index < madt_index)
        ),
        None,
    )
    require(
        summary_index is not None
        and ioapic_index is not None
        and ioapic_index < (madt_index if madt_index is not None else len(lines))
        and any(
            line == "M1E ACPI MADT topology (validated, read-only firmware mapping):"
            for line in lines[:madt_index]
            if madt_index is not None
        ),
        "validated MADT summary precedes marker",
        "MADT marker lacks validated topology summary",
    )
    require(
        boot_index is not None and (madt_index is None or madt_index < boot_index),
        "boot follows MADT",
        "boot marker is out of order",
    )
    require(
        "MALRYNTH_M1_BOOT_OK" not in lines,
        "final M1 marker deferred",
        "premature final M1 marker",
    )
    require(
        "gpr15_irq_preserved=true" in clean,
        "GPR preservation",
        "missing GPR preservation proof",
    )
    require(
        "eoi_isr_clear=true" in clean,
        "EOI acknowledgement",
        "missing EOI acknowledgement proof",
    )

    clock = _CLOCK_RE.search(clean)
    require(clock is not None, "calibration fields", "missing calibrated clock fields")
    if clock is not None:
        tsc_hz = int(clock.group("tsc"))
        lapic_hz = int(clock.group("lapic"))
        invariant_tsc = clock.group("invariant") == "true"
        spread_ppm = int(clock.group("spread"))
        require(
            tsc_hz >= 10_000_000,
            "TSC frequency plausible",
            f"implausible TSC frequency {tsc_hz}",
        )
        require(
            lapic_hz >= 500_000,
            "LAPIC frequency plausible",
            f"implausible LAPIC frequency {lapic_hz}",
        )
        if invariant_tsc:
            checks.append("invariant TSC reported")
        else:
            require(
                clock.group("source") == "pit-ch2-1193182hz" and spread_ppm >= 0,
                "bounded PIT calibration fallback",
                "non-invariant TSC lacks the bounded PIT calibration contract",
            )

    timer = _TIMER_RE.search(clean)
    require(timer is not None, "timer validation fields", "missing timer validation fields")
    if timer is not None:
        irqs = int(timer.group("irqs"))
        measured = int(timer.group("measured"))
        nominal = int(timer.group("nominal"))
        require(
            irqs >= 5,
            "timer delivered at least five IRQs",
            f"timer delivered only {irqs} IRQs",
        )
        require(
            measured > 0 and nominal > 0,
            "monotonic window positive",
            "monotonic window is non-positive",
        )

    return M1DOutputCheck(not failures, tuple(checks), tuple(failures))


def classify_negative_apic_result(
    result: object,
    *,
    expect_synthetic: bool = False,
) -> NegativeQualificationResult:
    """Classify an APIC-negative boot result strictly without promoting hangs or crashes to PASS."""
    status = getattr(result, "status", "")
    clean = _clean_output(getattr(result, "cleaned_output", ""))
    debugcon = _clean_output(getattr(result, "debugcon_output", ""))
    exit_code = getattr(result, "process_exit_code", None)
    lines = [line.strip() for line in clean.splitlines() if line.strip()]

    if status in {"missing-dependency", "cancelled"}:
        return NegativeQualificationResult(
            OUTCOME_HARNESS_ERROR,
            f"infrastructure runner status={status}",
            synthetic=expect_synthetic,
        )
    if exit_code in {WINDOWS_STATUS_ACCESS_VIOLATION, -11}:
        return NegativeQualificationResult(
            OUTCOME_HARNESS_ERROR,
            f"QEMU terminated abnormally before guest refusal (exit_code={exit_code})",
            synthetic=expect_synthetic,
        )

    saw_panic = "EXCEPTION FAULT" in clean or "KERNEL PANIC" in clean
    saw_success = M1D_LOCAL_OK_MARKER in lines or BOOT_OK_MARKER in lines
    saw_synthetic = SYNTHETIC_INJECTION_BANNER in clean
    saw_refusal = "Validation(CpuLacksLocalApic)" in clean and BOOT_FAIL_MARKER in lines
    saw_prereqs = all(m in lines for m in (M1A_OK_MARKER, M1B_OK_MARKER, M1C_OK_MARKER))

    if saw_panic or saw_success:
        return NegativeQualificationResult(
            OUTCOME_FAIL,
            f"prohibited guest behavior (status={status}, panic={saw_panic}, success={saw_success})",
            synthetic=expect_synthetic,
        )

    if expect_synthetic and saw_refusal and not saw_synthetic:
        return NegativeQualificationResult(
            OUTCOME_FAIL,
            "expected explicit SYNTHETIC QUALIFICATION INJECTION banner on synthetic run",
            synthetic=True,
        )
    if not expect_synthetic and saw_synthetic:
        return NegativeQualificationResult(
            OUTCOME_FAIL,
            "synthetic injection marker appeared during non-synthetic hardware/VM check",
            synthetic=False,
        )

    if status == "fail-marker" and saw_refusal and saw_prereqs:
        label = (
            "[SYNTHETIC] kernel refused synthetic CpuLacksLocalApic cleanly after M1A..M1C"
            if expect_synthetic
            else "qemu64,-apic reached kernel and refused cleanly with Validation(CpuLacksLocalApic)"
        )
        return NegativeQualificationResult(OUTCOME_PASS, label, synthetic=expect_synthetic)

    if status == "fail-marker":
        return NegativeQualificationResult(
            OUTCOME_FAIL,
            "guest emitted BOOT_FAIL_MARKER without complete Validation(CpuLacksLocalApic) evidence",
            synthetic=expect_synthetic,
        )

    if not clean and "BaseXApicX2ApicLib" in debugcon and "ApicBaseMsr.Bits.EN" in debugcon:
        return NegativeQualificationResult(
            OUTCOME_UNSUPPORTED_ENVIRONMENT,
            "firmware halted at Stage 4 (OVMF SEC BaseXApicX2ApicLib ASSERT ApicBaseMsr.Bits.EN != 0) "
            "before PEI/DXE/UEFI boot manager, malboot, or kernel entry",
            synthetic=expect_synthetic,
        )

    if not clean:
        return NegativeQualificationResult(
            OUTCOME_INCONCLUSIVE,
            f"guest produced zero serial output (runner status={status}); kernel refusal unproven",
            synthetic=expect_synthetic,
        )

    return NegativeQualificationResult(
        OUTCOME_INCONCLUSIVE,
        f"partial serial output without expected refusal (status={status})",
        synthetic=expect_synthetic,
    )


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


def _classify_no_apic_case(cfg: MalrynthConfig, timeout: float) -> NegativeQualificationResult:
    with redirect_stdout(StringIO()), redirect_stderr(StringIO()):
        result = run_qemu_boot(
            cfg.root,
            timeout=timeout,
            quiet=True,
            expected_stage=M1D_STAGE,
            cpu_model="qemu64,-apic",
            memory_mib=1024,
            capture_debugcon=True,
        )
    return classify_negative_apic_result(result, expect_synthetic=False)


def _check_no_apic_case(cfg: MalrynthConfig, timeout: float) -> tuple[bool, str]:
    classified = _classify_no_apic_case(cfg, timeout)
    return classified.passed, f"[{classified.classification}] qemu64,-apic: {classified.detail}"


def check_synthetic_no_apic_case(
    cfg: MalrynthConfig, timeout: float = 30.0
) -> NegativeQualificationResult:
    """Verify kernel-side `CpuLacksLocalApic` refusal via an isolated synthetic fault-test build.

    Explicitly marked synthetic: proves kernel fail-closed logic after M1A..M1C, NOT that an
    actual APIC-disabled x86-64 firmware/VM booted into the kernel.
    """
    with tempfile.TemporaryDirectory(prefix="malrynth-synth-noapic-") as temp_dir:
        root = Path(temp_dir)
        synth_esp = root / "esp"
        synth_target = root / "target"
        with redirect_stdout(StringIO()), redirect_stderr(StringIO()):
            rc = build_image(
                cfg.root,
                esp_dir=synth_esp,
                cargo_target_dir=synth_target,
                fault_test_case="synthetic-no-apic",
            )
        if rc != 0:
            return NegativeQualificationResult(
                OUTCOME_HARNESS_ERROR,
                f"[SYNTHETIC] isolated synthetic-no-apic build failed (rc={rc})",
                synthetic=True,
            )
        with redirect_stdout(StringIO()), redirect_stderr(StringIO()):
            boot = run_qemu_boot(
                cfg.root,
                timeout=timeout,
                quiet=True,
                esp_dir_override=synth_esp,
                expected_stage=M1D_STAGE,
                cpu_model="qemu64",
                memory_mib=1024,
            )
        return classify_negative_apic_result(boot, expect_synthetic=True)


def check_m1d(repo_root: Path | None = None, timeout: float = 45.0) -> int:
    """Run the supported-CPU matrix, synthetic kernel-refusal check, and real `qemu64,-apic` gate."""
    cfg = MalrynthConfig(repo_root)
    failures = 0
    for case in SUPPORTED_CASES:
        passed, detail = _check_supported_case(cfg, case, timeout)
        print(("  ok   " if passed else "  FAIL ") + detail)
        failures += not passed

    synth = check_synthetic_no_apic_case(cfg, timeout=min(timeout, 45.0))
    print(
        ("  ok   " if synth.passed else "  FAIL ")
        + f"[{synth.classification}] {synth.detail}"
    )
    failures += not synth.passed

    real_neg = _classify_no_apic_case(cfg, timeout)
    prefix = "  ok   " if real_neg.passed else "  FAIL "
    print(f"{prefix}[{real_neg.classification}] qemu64,-apic: {real_neg.detail}")
    if not real_neg.passed:
        failures += 1
    return 0 if failures == 0 else 1
