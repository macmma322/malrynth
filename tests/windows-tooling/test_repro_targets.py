"""The alternate reproducibility build must compile into its own target directory."""

from __future__ import annotations

import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

_tools_dir = Path(__file__).resolve().parent.parent.parent / "tools" / "windows"
if str(_tools_dir) not in sys.path:
    sys.path.insert(0, str(_tools_dir))

from malrynth_tooling import repro
from malrynth_tooling.config import MalrynthConfig


class TestReproducibilityTargets(unittest.TestCase):
    def test_inherited_target_dir_is_not_shared(self) -> None:
        targets: list[Path] = []

        def fake_build(root: Path, cargo_target_dir: Path | None = None) -> int:
            cfg = MalrynthConfig(root)
            targets.append(cargo_target_dir or cfg.cargo_target_dir)
            for rel in ("malrynth/kernel.elf", "EFI/BOOT/BOOTX64.EFI"):
                out = cfg.esp_dir / rel
                out.parent.mkdir(parents=True, exist_ok=True)
                out.write_bytes(b"same")
            return 0

        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir).resolve() / "repo"
            (root / "core").mkdir(parents=True)
            (root / "tools").mkdir()
            (root / "Cargo.toml").write_text("[workspace]\n")
            shared = str(Path(temp_dir).resolve() / "shared-target")
            with mock.patch.dict(os.environ, {"CARGO_TARGET_DIR": shared}), \
                    mock.patch.object(repro, "build_image", fake_build):
                self.assertEqual(repro.check_reproducible(root), 0)
        self.assertEqual(len(targets), 2)
        self.assertNotEqual(targets[0], targets[1])


if __name__ == "__main__":
    unittest.main()
