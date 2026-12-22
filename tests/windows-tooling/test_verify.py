"""Unit tests for binary artifact verification (ELF and PE/COFF)."""

from __future__ import annotations

import struct
import sys
import tempfile
import unittest
from pathlib import Path

# Add tools/windows to sys.path
_tools_dir = Path(__file__).resolve().parent.parent.parent / "tools" / "windows"
if str(_tools_dir) not in sys.path:
    sys.path.insert(0, str(_tools_dir))

from malrynth_tooling.config import MalrynthConfig
from malrynth_tooling.verify import (
    BinaryValidationError,
    validate_kernel_elf,
    validate_loader_pe,
)


class TestVerify(unittest.TestCase):
    def test_actual_build_artifacts(self) -> None:
        cfg = MalrynthConfig()
        loader_path = cfg.esp_dir / "EFI" / "BOOT" / "BOOTX64.EFI"
        kernel_path = cfg.esp_dir / "malrynth" / "kernel.elf"

        if loader_path.is_file():
            loader_info = validate_loader_pe(loader_path)
            self.assertEqual(loader_info["format"], "PE32+")
            self.assertEqual(loader_info["subsystem"], "IMAGE_SUBSYSTEM_EFI_APPLICATION")

        if kernel_path.is_file():
            kernel_info = validate_kernel_elf(kernel_path)
            self.assertEqual(kernel_info["format"], "ELF64")
            self.assertEqual(kernel_info["type"], "ET_EXEC")

    def test_reject_corrupt_elf_magic(self) -> None:
        with tempfile.NamedTemporaryFile(delete=False) as f:
            f.write(b"NOT_AN_ELF_HEADER" + b"\x00" * 64)
            p = Path(f.name)
        try:
            with self.assertRaises(BinaryValidationError) as ctx:
                validate_kernel_elf(p)
            self.assertIn("Invalid ELF magic", str(ctx.exception))
        finally:
            p.unlink(missing_ok=True)

    def test_reject_pie_elf(self) -> None:
        """Kernel must not be ET_DYN / PIE; loader expects fixed-address ET_EXEC."""
        # Construct synthetic ELF64 header with e_type = 3 (ET_DYN)
        data = bytearray(64)
        data[:4] = b"\x7fELF"
        data[4] = 2  # 64-bit
        data[5] = 1  # little-endian
        data[6] = 1  # ELF version
        struct.pack_into("<HH", data, 0x10, 3, 0x3E)  # e_type=3 (ET_DYN), e_machine=0x3E
        struct.pack_into("<Q", data, 0x18, 0x1000000)  # e_entry

        with tempfile.NamedTemporaryFile(delete=False) as f:
            f.write(data)
            p = Path(f.name)
        try:
            with self.assertRaises(BinaryValidationError) as ctx:
                validate_kernel_elf(p)
            self.assertIn("Kernel ELF must be ET_EXEC", str(ctx.exception))
        finally:
            p.unlink(missing_ok=True)

    def test_reject_invalid_pe_magic(self) -> None:
        with tempfile.NamedTemporaryFile(delete=False) as f:
            f.write(b"INVALID_DOS_HEADER" + b"\x00" * 128)
            p = Path(f.name)
        try:
            with self.assertRaises(BinaryValidationError) as ctx:
                validate_loader_pe(p)
            self.assertIn("Invalid DOS magic", str(ctx.exception))
        finally:
            p.unlink(missing_ok=True)


def _elf(flags: int) -> bytes:
    """Minimal ET_EXEC x86-64 ELF with one PT_LOAD segment."""
    data = bytearray(64 + 56)
    data[:6] = b"\x7fELF\x02\x01"
    struct.pack_into("<HH", data, 0x10, 2, 0x3E)
    struct.pack_into("<Q", data, 0x18, 0x1000000)
    struct.pack_into("<Q", data, 0x20, 64)
    struct.pack_into("<HH", data, 0x36, 56, 1)
    struct.pack_into("<II", data, 64, 1, flags)
    return bytes(data)


def _pe(opt_size: int, length: int = 512, directories: int = 16) -> bytes:
    data = bytearray(length)
    data[:2] = b"MZ"
    struct.pack_into("<I", data, 0x3C, 128)
    data[128:132] = b"PE\x00\x00"
    struct.pack_into("<HH", data, 132, 0x8664, 1)
    struct.pack_into("<H", data, 148, opt_size)
    if length >= 264:
        struct.pack_into("<H", data, 152, 0x20B)
        struct.pack_into("<H", data, 220, 10)
        struct.pack_into("<I", data, 260, directories)
    return bytes(data)


class TestVerifyStructure(unittest.TestCase):
    def _check(self, validator, data: bytes):
        with tempfile.TemporaryDirectory() as temp_dir:
            path = Path(temp_dir) / "image"
            path.write_bytes(data)
            return validator(path)

    def test_accept_complete_fixtures(self) -> None:
        self._check(validate_loader_pe, _pe(240))
        self._check(validate_kernel_elf, _elf(0x5))  # R-X
        self._check(validate_kernel_elf, _elf(0x6))  # RW-

    def test_reject_truncated_pe_optional_header(self) -> None:
        for label, data in (
            ("size 0", _pe(0)),
            ("too small for PE32+", _pe(70)),
            ("runs past the file", _pe(240, length=300)),
            ("directories do not fit", _pe(112)),
        ):
            with self.subTest(label), self.assertRaises(BinaryValidationError):
                self._check(validate_loader_pe, data)

    def test_reject_writable_and_executable_segment(self) -> None:
        with self.assertRaises(BinaryValidationError) as ctx:
            self._check(validate_kernel_elf, _elf(0x7))
        self.assertIn("writable and executable", str(ctx.exception))

    def test_reject_program_headers_past_end_of_file(self) -> None:
        with self.assertRaises(BinaryValidationError):
            self._check(validate_kernel_elf, _elf(0x5)[:100])


if __name__ == "__main__":
    unittest.main()
