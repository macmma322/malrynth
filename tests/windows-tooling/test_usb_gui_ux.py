"""Regression tests for the Malrynth USB Creator v2 presentation contract."""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

_tools_dir = Path(__file__).resolve().parent.parent.parent / "tools" / "windows"
if str(_tools_dir) not in sys.path:
    sys.path.insert(0, str(_tools_dir))

from malrynth_tooling.usb_gui import (
    OPERATION_STATES,
    format_capacity,
    format_log_entry,
    format_mount_state,
    get_theme_tokens,
)


class TestUsbGuiUx(unittest.TestCase):
    def test_capacity_is_human_readable_and_unknown_is_explicit(self) -> None:
        self.assertEqual(format_capacity(0), "Unknown")
        self.assertEqual(format_capacity(-1), "Unknown")
        self.assertEqual(format_capacity(1024 * 1024), "1 MiB")
        self.assertEqual(format_capacity(4 * 1024**3), "4.0 GiB")

    def test_theme_tokens_keep_dark_and_light_surfaces_distinct(self) -> None:
        dark = get_theme_tokens("Dark")
        light = get_theme_tokens("Light")
        for key in (
            "background",
            "surface",
            "text",
            "muted",
            "accent",
            "focus",
            "button",
            "button_hover",
            "button_disabled",
            "scroll_thumb",
        ):
            self.assertIn(key, dark)
            self.assertIn(key, light)
        self.assertNotEqual(dark["background"], light["background"])
        self.assertNotEqual(dark["text"], light["text"])

    def test_mount_state_distinguishes_unknown_from_confirmed_unmounted(self) -> None:
        self.assertEqual(format_mount_state(None), "Unknown")
        self.assertEqual(format_mount_state(()), "Unmounted")
        self.assertEqual(format_mount_state(("E:\\",)), "Mounted: E:\\")

    def test_operation_states_and_log_format_are_stable(self) -> None:
        self.assertEqual(
            OPERATION_STATES,
            ("idle", "validating", "creating", "verifying", "completed", "failed"),
        )
        entry = format_log_entry("READY: image can be created", timestamp="12:34:56", severity="info")
        self.assertEqual(entry, "12:34:56  •  INFO  READY: image can be created")


if __name__ == "__main__":
    unittest.main()
