"""Unit tests for the native Windows M1C controlled-fault evaluator."""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

_tools_dir = Path(__file__).resolve().parents[2] / "tools" / "windows"
if str(_tools_dir) not in sys.path:
    sys.path.insert(0, str(_tools_dir))

from malrynth_tooling.faults import FAULT_CASES, evaluate_fault_case_output


BASE_PREREQS = """MALRYNTH_M1A_MEMORY_OK
MALRYNTH_M1B_VMEM_OK
MALRYNTH_M1C_EXCEPTIONS_OK
MALRYNTH_M1D_LOCAL_TIMER_OK
MALRYNTH_M1D_IOAPIC_OK
MALRYNTH_M1E_MADT_OK
"""


class TestFaultEvaluator(unittest.TestCase):
    def test_accepts_valid_page_fault_and_double_fault_transcripts(self) -> None:
        unmapped = FAULT_CASES[0]
        ok_pf, errs_pf = evaluate_fault_case_output(
            unmapped,
            BASE_PREREQS
            + "fault-test: injecting case 'unmapped'\n"
            + "EXCEPTION FAULT\n"
            + "  vector: 14 (#PF - Page Fault)\n"
            + "  cr2: 0xfffff40000001000\n"
            + "  page_fault: cause=NON_PRESENT_PAGE access=READ mode=SUPERVISOR rsvd=false\n"
            + "MALRYNTH_M0_BOOT_FAIL\n",
        )
        self.assertTrue(ok_pf, errs_pf)

        df = next(spec for spec in FAULT_CASES if spec.name == "double-fault")
        ok_df, errs_df = evaluate_fault_case_output(
            df,
            BASE_PREREQS
            + "fault-test: injecting case 'double-fault'\n"
            + "EXCEPTION FAULT\n"
            + "  vector: 8 (#DF - Double Fault)\n"
            + "  error_code: 0x0000000000000000\n"
            + "  rsp: 0xffffe00000003ff8  ss: 0x0010  handler_rsp: 0xffffe0000001bf00\n"
            + "MALRYNTH_M0_BOOT_FAIL\n",
        )
        self.assertTrue(ok_df, errs_df)

    def test_rejects_handler_stack_pointer_at_the_ist1_top(self) -> None:
        df = next(spec for spec in FAULT_CASES if spec.name == "double-fault")
        ok_top, errs_top = evaluate_fault_case_output(
            df,
            BASE_PREREQS
            + "fault-test: injecting case 'double-fault'\n"
            + "EXCEPTION FAULT\n"
            + "  vector: 8 (#DF - Double Fault)\n"
            + "  error_code: 0x0000000000000000\n"
            + "  rsp: 0xffffe00000003ff8  ss: 0x0010  handler_rsp: 0xffffe0000001c000\n"
            + "MALRYNTH_M0_BOOT_FAIL\n",
        )
        self.assertFalse(ok_top)
        self.assertTrue(any("IST1" in e for e in errs_top))

    def test_rejects_nested_fault_wrong_ist_or_missing_m1e_marker(self) -> None:
        df = next(spec for spec in FAULT_CASES if spec.name == "double-fault")
        ok_bad, errs_bad = evaluate_fault_case_output(
            df,
            BASE_PREREQS.replace("MALRYNTH_M1E_MADT_OK\n", "")
            + "fault-test: injecting case 'double-fault'\n"
            + "EXCEPTION FAULT\n"
            + "EXCEPTION FAULT (NESTED)\n"
            + "  vector: 8 (#DF - Double Fault)\n"
            + "  error_code: 0x0000000000000000\n"
            + "  rsp: 0xffffe00000003ff8  ss: 0x0010  handler_rsp: 0xffffe00000013f00\n"
            + "MALRYNTH_M0_BOOT_FAIL\n",
        )
        self.assertFalse(ok_bad)
        self.assertIn("missing MALRYNTH_M1E_MADT_OK", errs_bad)
        self.assertIn("nested exception occurred inside fault handler", errs_bad)
        self.assertTrue(any("IST1" in e for e in errs_bad))


if __name__ == "__main__":
    unittest.main()
