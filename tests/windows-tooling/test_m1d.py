"""Pure contract tests for the native M1D matrix gate."""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

_tools_dir = Path(__file__).resolve().parents[2] / "tools" / "windows"
if str(_tools_dir) not in sys.path:
    sys.path.insert(0, str(_tools_dir))

from malrynth_tooling.m1d import evaluate_m1d_output


GOOD_OUTPUT = """
MALRYNTH_M1D_LOCAL_TIMER_OK
MALRYNTH_M1E_MADT_OK
  clock: source=tsc tsc_hz=Some(2400000000) lapic_timer_hz=Some(1000000) invariant_tsc=true spread_ppm=0
  timer validation: delivered_irqs=8 gpr15_irq_preserved=true eoi_isr_clear=true measured_ns=Some(100000000) nominal_ns=100000000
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
        self.assertIn("missing MADT marker", result.failures)
        self.assertIn("timer delivered only 2 IRQs", result.failures)

    def test_rejects_premature_final_m1_marker(self) -> None:
        result = evaluate_m1d_output(GOOD_OUTPUT.replace("MALRYNTH_M0_BOOT_OK", "MALRYNTH_M1_BOOT_OK"))
        self.assertFalse(result.passed)
        self.assertIn("missing boot marker", result.failures)
        self.assertIn("premature final M1 marker", result.failures)


if __name__ == "__main__":
    unittest.main()
