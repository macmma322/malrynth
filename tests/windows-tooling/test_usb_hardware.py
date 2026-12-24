"""Tests for safe hardware inspection, mock-only USB image creation, and GPT/FAT32 ESP staging."""

from __future__ import annotations

import json
import struct
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

_tools_dir = Path(__file__).resolve().parent.parent.parent / "tools" / "windows"
if str(_tools_dir) not in sys.path:
    sys.path.insert(0, str(_tools_dir))

from malrynth_tooling.hardware import compatibility_profile, inspect_hardware
import malrynth_tooling.usb as usb
from malrynth_tooling.usb import create_mock_image, plan_usb_image, verify_mock_image


def _make_minimal_pe_loader() -> bytes:
    buf = bytearray(512)
    buf[0:2] = b"MZ"
    struct.pack_into("<I", buf, 0x3C, 0x80)
    buf[0x80:0x84] = b"PE\x00\x00"
    coff = 0x84
    struct.pack_into("<HH", buf, coff, 0x8664, 1)
    struct.pack_into("<H", buf, coff + 16, 112)  # complete PE32+ header, no directories
    opt = coff + 20
    struct.pack_into("<H", buf, opt, 0x20B)
    struct.pack_into("<H", buf, opt + 68, 10)
    return bytes(buf)


def _make_minimal_elf_kernel() -> bytes:
    buf = bytearray(64)
    buf[0:4] = b"\x7fELF"
    buf[4] = 2  # ELF64
    buf[5] = 1  # little-endian
    struct.pack_into("<HH", buf, 0x10, 2, 0x3E)  # ET_EXEC, EM_X86_64
    struct.pack_into("<Q", buf, 0x18, 0x10000000)
    return bytes(buf)


class TestUsbHardware(unittest.TestCase):
    def test_hardware_inventory_has_conservative_profile(self) -> None:
        inventory = inspect_hardware()
        profile = compatibility_profile(inventory)
        self.assertIn("devices", inventory)
        self.assertIn("firmware", inventory)
        self.assertIn("virtualization", inventory)
        self.assertEqual(profile["status"], "reference-only")
        self.assertEqual(profile["physical_driver_certification"], "not evaluated")

    def test_compatibility_profile_flags_insufficient_m1a_memory(self) -> None:
        profile = compatibility_profile(
            {
                "machine": "AMD64",
                "memory_bytes": 256 * 1024 * 1024,
                "firmware": "uefi",
            }
        )
        self.assertTrue(profile["architecture_supported"])
        self.assertFalse(profile["memory_sufficient_m1a"])
        self.assertEqual(profile["host_firmware"], "uefi")
        self.assertTrue(any("512 MiB" in note for note in profile["notes"]))

    def test_windows_hardware_inspection_uses_read_only_win32_apis(self) -> None:
        with patch("malrynth_tooling.hardware.sys.platform", "win32"), \
             patch("malrynth_tooling.hardware.platform.system", return_value="Windows"), \
             patch("malrynth_tooling.hardware.platform.machine", return_value="AMD64"), \
             patch("malrynth_tooling.hardware._windows_memory_bytes", return_value=8 * 1024**3), \
             patch("malrynth_tooling.hardware._firmware_mode", return_value="uefi"), \
             patch(
                 "malrynth_tooling.hardware._windows_block_inventory",
                 return_value=(["C:\\", "E:\\"], [{"name": "C:\\", "drive_type": "fixed"}, {"name": "E:\\", "drive_type": "removable"}]),
             ):
            inventory = inspect_hardware()
            profile = compatibility_profile(inventory)
        self.assertEqual(inventory["memory_bytes"], 8 * 1024**3)
        self.assertEqual(inventory["devices"]["block"], ["C:\\", "E:\\"])
        self.assertTrue(profile["memory_sufficient_m1a"])

    def test_usb_plan_rejects_physical_targets_and_device_paths(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            safe_img = Path(directory) / "image.bin"
            for target in ("/dev/sdb", r"\\.\PhysicalDrive0", "mock://", "mock://../escape"):
                with self.assertRaises(ValueError):
                    plan_usb_image(safe_img, target, 1)
            for dev_path in ("/dev/sdb", r"\\.\PhysicalDrive0", r"\\?\Volume{1234}"):
                with self.assertRaises(ValueError):
                    plan_usb_image(Path(dev_path), "mock://test", 1)
            with self.assertRaises(ValueError):
                plan_usb_image(safe_img, "mock://test", 0)

    def test_mock_image_is_disposable_and_refuses_overwrite(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            image = Path(directory) / "image.bin"
            plan = plan_usb_image(image, "mock://test-target", 1)
            sidecar = create_mock_image(plan)
            self.assertEqual(image.stat().st_size, 1024 * 1024)
            self.assertIn("target=mock://test-target", sidecar.read_text(encoding="utf-8"))
            verified = verify_mock_image(image)
            self.assertEqual(verified["layout"], "raw-mock")
            with self.assertRaises(FileExistsError):
                create_mock_image(plan)

    def test_mock_image_cleans_up_after_hash_failure_and_preserves_existing_sidecar(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            image = Path(directory) / "image.bin"
            plan = plan_usb_image(image, "mock://cleanup", 1)
            with patch.object(usb, "_sha256_file", side_effect=OSError("hash failed")):
                with self.assertRaises(OSError):
                    create_mock_image(plan)
            self.assertFalse(image.exists())

            sidecar = image.with_suffix(image.suffix + ".mock-target")
            sidecar.write_text("keep\n", encoding="utf-8")
            with self.assertRaises(FileExistsError):
                create_mock_image(plan)
            self.assertEqual(sidecar.read_text(encoding="utf-8"), "keep\n")

    def test_gpt_fat32_esp_mock_image_creation_and_verification(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            esp = root / "esp"
            (esp / "EFI" / "BOOT").mkdir(parents=True)
            (esp / "malrynth").mkdir(parents=True)
            (esp / "EFI" / "BOOT" / "BOOTX64.EFI").write_bytes(_make_minimal_pe_loader())
            (esp / "malrynth" / "kernel.elf").write_bytes(_make_minimal_elf_kernel())

            image = root / "malrynth-esp.img"
            plan = plan_usb_image(image, "mock://esp-test", 36, esp_dir=esp)
            sidecar = create_mock_image(plan)
            sidecar_text = sidecar.read_text(encoding="utf-8")
            self.assertIn("layout=gpt-fat32-esp", sidecar_text)

            report = verify_mock_image(image)
            self.assertEqual(report["layout"], "gpt-fat32-esp")
            self.assertIn("loader_sha256", report)
            self.assertIn("kernel_sha256", report)

            # Tampering with the image must be detected by verify_mock_image.
            with image.open("r+b") as fh:
                fh.seek(0)
                fh.write(b"\xFF\xFF")
            with self.assertRaises(ValueError):
                verify_mock_image(image)

    def test_cli_hardware_and_usb_subcommands(self) -> None:
        root = Path(__file__).resolve().parents[2]
        cli = str(root / "tools/windows/malrynth.py")

        hw_json = subprocess.run(
            [sys.executable, cli, "hardware-inspect", "--json"],
            check=True,
            capture_output=True,
            text=True,
        )
        payload = json.loads(hw_json.stdout)
        self.assertEqual(payload["compatibility"]["status"], "reference-only")

        hw_text = subprocess.run(
            [sys.executable, cli, "hardware-inspect"],
            check=True,
            capture_output=True,
            text=True,
        )
        self.assertIn("compatibility: reference-only", hw_text.stdout)

        with tempfile.TemporaryDirectory() as directory:
            esp = Path(directory) / "esp"
            (esp / "EFI" / "BOOT").mkdir(parents=True)
            (esp / "malrynth").mkdir(parents=True)
            (esp / "EFI" / "BOOT" / "BOOTX64.EFI").write_bytes(_make_minimal_pe_loader())
            (esp / "malrynth" / "kernel.elf").write_bytes(_make_minimal_elf_kernel())

            img = Path(directory) / "cli-esp.img"
            dry = subprocess.run(
                [
                    sys.executable, cli, "usb-create",
                    "--image", str(img),
                    "--size-mib", "36",
                    "--mock-target", "mock://cli-dry",
                    "--esp-dir", str(esp),
                    "--dry-run",
                ],
                check=True,
                capture_output=True,
                text=True,
            )
            self.assertIn("mode: dry-run", dry.stdout)
            self.assertFalse(img.exists())

            subprocess.run(
                [
                    sys.executable, cli, "usb-create",
                    "--image", str(img),
                    "--size-mib", "36",
                    "--mock-target", "mock://cli-real",
                    "--esp-dir", str(esp),
                ],
                check=True,
                capture_output=True,
                text=True,
            )
            verify = subprocess.run(
                [sys.executable, cli, "usb-verify", "--image", str(img)],
                check=True,
                capture_output=True,
                text=True,
            )
            self.assertIn("layout: gpt-fat32-esp", verify.stdout)


if __name__ == "__main__":
    unittest.main()
