"""Tests for safe hardware inspection and mock-only USB image creation."""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

_tools_dir = Path(__file__).resolve().parent.parent.parent / "tools" / "windows"
if str(_tools_dir) not in sys.path:
    sys.path.insert(0, str(_tools_dir))

from malrynth_tooling.hardware import compatibility_profile, inspect_hardware
from malrynth_tooling.usb import create_mock_image, plan_usb_image


class TestUsbHardware(unittest.TestCase):
    def test_hardware_inventory_has_conservative_profile(self) -> None:
        inventory = inspect_hardware()
        profile = compatibility_profile(inventory)
        self.assertIn("devices", inventory)
        self.assertEqual(profile["status"], "reference-only")
        self.assertEqual(profile["physical_driver_certification"], "not evaluated")

    def test_usb_plan_rejects_physical_target(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(ValueError, "mock://"):
                plan_usb_image(Path(directory) / "image.bin", "/dev/sdb", 1)

    def test_mock_image_is_disposable_and_recorded(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            image = Path(directory) / "image.bin"
            sidecar = create_mock_image(plan_usb_image(image, "mock://test-target", 1))
            self.assertEqual(image.stat().st_size, 1024 * 1024)
            self.assertIn("target=mock://test-target", sidecar.read_text(encoding="utf-8"))

    def test_cli_hardware_json(self) -> None:
        root = Path(__file__).resolve().parents[2]
        result = subprocess.run(
            [sys.executable, str(root / "tools/windows/malrynth.py"), "hardware-inspect", "--json"],
            check=True,
            capture_output=True,
            text=True,
        )
        payload = json.loads(result.stdout)
        self.assertEqual(payload["compatibility"]["status"], "reference-only")


if __name__ == "__main__":
    unittest.main()
