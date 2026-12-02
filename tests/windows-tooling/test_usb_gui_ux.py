"""Regression tests for the Malrynth USB Creator v2 presentation contract."""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

_tools_dir = Path(__file__).resolve().parent.parent.parent / "tools" / "windows"
if str(_tools_dir) not in sys.path:
    sys.path.insert(0, str(_tools_dir))

from malrynth_tooling.usb_gui import format_capacity, get_theme_tokens


class TestUsbGuiUx(unittest.TestCase):
    def test_capacity_is_human_readable_and_unknown_is_explicit(self) -> None:
        self.assertEqual(format_capacity(0), "Unknown")
        self.assertEqual(format_capacity(-1), "Unknown")
        self.assertEqual(format_capacity(1024 * 1024), "1 MiB")
        self.assertEqual(format_capacity(4 * 1024**3), "4.0 GiB")

    def test_theme_tokens_keep_dark_and_light_surfaces_distinct(self) -> None:
        dark = get_theme_tokens("Dark")
        light = get_theme_tokens("Light")
        for key in ("background", "surface", "text", "muted", "accent", "focus"):
            self.assertIn(key, dark)
            self.assertIn(key, light)
        self.assertNotEqual(dark["background"], light["background"])
        self.assertNotEqual(dark["text"], light["text"])


if __name__ == "__main__":
    unittest.main()
