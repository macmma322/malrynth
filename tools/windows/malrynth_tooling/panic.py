"""Windows-native end-to-end validation for the deliberate stage-aware panic path."""

from __future__ import annotations

import hashlib
import re
import subprocess
import sys
import tempfile
from dataclasses import dataclass
from pathlib import Path

from .build import build_image
from .config import (
    BOOT_FAIL_MARKER,
    BOOT_OK_MARKER,
    EXPECTED_BOOT_STAGE,
    MalrynthConfig,
    stage_panic_prerequisite_markers,
)
from .runner import run_qemu_boot
from .util import format_fail, format_info, format_ok

FRAME_PATTERN = re.compile(r"^\s*#\d+\s+0x[0-9a-f]{16}\s*$", re.MULTILINE)


@dataclass(frozen=True)
class PanicOutputResult:
    is_valid: bool
    frame_count: int
    checks: dict[str, bool]


def evaluate_panic_output(
    output: str, expected_stage: str = EXPECTED_BOOT_STAGE
) -> PanicOutputResult:
    """Evaluate the same stage-aware serial-output contract as Linux ``tools/check-panic-path``."""
    prereqs = stage_panic_prerequisite_markers(expected_stage)
    output = output.replace("\r\n", "\n").replace("\r", "")
    frames = len(FRAME_PATTERN.findall(output))
    checks: dict[str, bool] = {
        "panic reached": re.search(r"^KERNEL PANIC", output, re.MULTILINE) is not None,
    }
    for marker in prereqs:
        checks[f"{marker} emitted"] = (
            re.search(rf"^{re.escape(marker)}$", output, re.MULTILINE) is not None
        )
    checks.update(
        {
            "source location": re.search(r"^  at .*\.rs:\d+:\d+", output, re.MULTILINE)
            is not None,
            "panic message": re.search(
                r"^\s*panic-test: this panic is intentional\s*$", output, re.MULTILINE
            )
            is not None,
            "backtrace header": re.search(r"^backtrace:", output, re.MULTILINE) is not None,
            "failure marker": re.search(
                rf"^{re.escape(BOOT_FAIL_MARKER)}$", output, re.MULTILINE
            )
            is not None,
            "success marker absent": re.search(
                rf"^{re.escape(BOOT_OK_MARKER)}$", output, re.MULTILINE
            )
            is None,
            "multiple frames": frames >= 2,
            "plausible frame chain": "no plausible frame chain" not in output,
        }
    )
    return PanicOutputResult(all(checks.values()), frames, checks)


def check_panic_path(
    repo_root: Path | None = None,
    timeout: float = 60.0,
    expected_stage: str = EXPECTED_BOOT_STAGE,
) -> int:
    """Build, boot, validate, and symbolize one immutable run-scoped panic image."""
    cfg = MalrynthConfig(repo_root)
    stage_panic_prerequisite_markers(expected_stage)
    result = 1
    with tempfile.TemporaryDirectory(prefix="malrynth-panic-") as temp_dir:
        run_root = Path(temp_dir)
        panic_esp = run_root / "esp"
        panic_target = run_root / "target"
        print(format_info(f"building deliberate panic-test image ({expected_stage})"))
        if (
            build_image(
                cfg.root, panic_test=True, esp_dir=panic_esp, cargo_target_dir=panic_target
            )
            != 0
        ):
            print(format_fail("panic-test build failed"), file=sys.stderr)
        else:
            kernel = panic_esp / "malrynth" / "kernel.elf"
            expected_hash = hashlib.sha256(kernel.read_bytes()).hexdigest()
            print(format_info(f"boot-bound panic kernel SHA-256 {expected_hash}"))
            print(format_info("booting panic-test image (failure marker expected)"))
            boot = run_qemu_boot(
                cfg.root,
                timeout=timeout,
                quiet=True,
                esp_dir_override=panic_esp,
                expected_stage=expected_stage,
            )
            evaluated = evaluate_panic_output(boot.cleaned_output, expected_stage=expected_stage)
            failures = 0
            if boot.status != "fail-marker":
                print(
                    format_fail(
                        f"panic runner status was {boot.status}; expected fail-marker"
                    ),
                    file=sys.stderr,
                )
                failures += 1
            for label, passed in evaluated.checks.items():
                if passed:
                    print(format_ok(label))
                else:
                    print(format_fail(label), file=sys.stderr)
                    failures += 1

            actual_hash = (
                hashlib.sha256(kernel.read_bytes()).hexdigest()
                if kernel.is_file()
                else "missing"
            )
            if actual_hash != expected_hash:
                print(format_fail("panic kernel changed after identity binding"), file=sys.stderr)
                failures += 1
            else:
                print(format_ok(f"symbolizer-bound kernel SHA-256 {actual_hash}"))
            symbolizer = cfg.root / "tools" / "symbolize"
            symbolized = subprocess.run(
                [sys.executable, str(symbolizer), "--kernel", str(kernel)],
                input=boot.cleaned_output,
                capture_output=True,
                text=True,
                cwd=str(cfg.root),
                shell=False,
                check=False,
            )
            symbols_ok = (
                symbolized.returncode == 0
                and re.search(r"\+0x[0-9a-f]+$", symbolized.stdout, re.MULTILINE) is not None
            )
            if symbols_ok:
                print(format_ok("symbolization resolved at least one frame"))
            else:
                print(format_fail("symbolization resolved no frames"), file=sys.stderr)
                if symbolized.stderr:
                    print(symbolized.stderr.rstrip(), file=sys.stderr)
                failures += 1
            result = 0 if failures == 0 else 1
    return result
