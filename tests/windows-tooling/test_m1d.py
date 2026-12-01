"""Pure contract tests for the native M1D matrix gate."""

from __future__ import annotations

import sys
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

_tools_dir = Path(__file__).resolve().parents[2] / "tools" / "windows"
if str(_tools_dir) not in sys.path:
    sys.path.insert(0, str(_tools_dir))

from malrynth_tooling.config import MalrynthConfig
from malrynth_tooling.m1d import _check_no_apic_case, evaluate_m1d_output


GOOD_OUTPUT = """
MALRYNTH_M1D_LOCAL_TIMER_OK
  clock: source=pit-ch2-1193182hz tsc_hz=Some(2400000000) lapic_timer_hz=Some(1000000) invariant_tsc=false spread_ppm=4320
  timer validation: delivered_irqs=8 gpr15_irq_preserved=true eoi_isr_clear=true measured_ns=Some(100000000) nominal_ns=100000000
M1E ACPI MADT topology (validated, read-only firmware mapping):
  rsdp=0x000000003f77e014 lapic=0x00000000fee00000 legacy_pic=true local_apics=1 io_apics=1 source_overrides=5 local_nmis=1 skipped_unknown=0
MALRYNTH_M1D_IOAPIC_OK
MALRYNTH_M1E_MADT_OK
MALRYNTH_M0_BOOT_OK
"""


class TestM1D(unittest.TestCase):
    def test_accepts_complete_m1d_transcript(self) -> None:
        result = evaluate_m1d_output(GOOD_OUTPUT)
        self.assertTrue(result.passed)
        self.assertEqual(result.failures, ())

    def test_rejects_missing_madt_and_weak_timer_evidence(self) -> None:
        result = evaluate_m1d_output(
            GOOD_OUTPUT.replace("MALRYNTH_M1E_MADT_OK\n", "").replace("delivered_irqs=8", "delivered_irqs=2")
        )
        self.assertFalse(result.passed)
        self.assertIn("missing or duplicate MADT marker", result.failures)
        self.assertIn("timer delivered only 2 IRQs", result.failures)

    def test_rejects_out_of_order_madt_marker(self) -> None:
        output = GOOD_OUTPUT.replace(
            "MALRYNTH_M1D_LOCAL_TIMER_OK\n", "MALRYNTH_M1E_MADT_OK\nMALRYNTH_M1D_LOCAL_TIMER_OK\n", 1
        )
        result = evaluate_m1d_output(output)
        self.assertFalse(result.passed)
        self.assertIn("MADT marker is out of order", result.failures)

    def test_rejects_non_invariant_clock_without_pit_fallback(self) -> None:
        output = GOOD_OUTPUT.replace("source=pit-ch2-1193182hz", "source=tsc")
        result = evaluate_m1d_output(output)
        self.assertFalse(result.passed)
        self.assertIn("non-invariant TSC lacks the bounded PIT calibration contract", result.failures)

    def test_rejects_missing_madt_summary(self) -> None:
        output = GOOD_OUTPUT.replace(
            "M1E ACPI MADT topology (validated, read-only firmware mapping):\n", ""
        )
        result = evaluate_m1d_output(output)
        self.assertFalse(result.passed)
        self.assertIn("MADT marker lacks validated topology summary", result.failures)

    @patch("malrynth_tooling.m1d.run_qemu_boot")
    def test_pre_serial_apic_timeout_is_inconclusive(self, run_boot) -> None:
        run_boot.return_value = SimpleNamespace(status="timeout", cleaned_output="", stderr_output="")
        passed, detail = _check_no_apic_case(MalrynthConfig(Path.cwd()), timeout=1.0)
        self.assertFalse(passed)
        self.assertIn("inconclusive", detail)

    def test_rejects_premature_final_m1_marker(self) -> None:
        result = evaluate_m1d_output(GOOD_OUTPUT.replace("MALRYNTH_M0_BOOT_OK", "MALRYNTH_M1_BOOT_OK"))
        self.assertFalse(result.passed)
        self.assertIn("missing or duplicate boot marker", result.failures)
        self.assertIn("premature final M1 marker", result.failures)


if __name__ == "__main__":
    unittest.main()
