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

from malrynth_tooling import build, repro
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

    def test_overridden_target_dir_takes_the_build_dir_with_it(self) -> None:
        envs: list[dict[str, str]] = []

        def fake_run(_cmd: list[str], cwd: str, env: dict[str, str]) -> mock.Mock:
            envs.append(env)
            return mock.Mock(returncode=1 if len(envs) == 2 else 0)

        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir).resolve() / "repo"
            (root / "core").mkdir(parents=True)
            (root / "tools").mkdir()
            (root / "Cargo.toml").write_text("[workspace]\n")
            own = root / "target"
            with mock.patch.dict(os.environ, {"CARGO_BUILD_BUILD_DIR": str(root / "shared")}), \
                    mock.patch.object(build.subprocess, "run", fake_run):
                build.build_image(root, cargo_target_dir=own)
        self.assertEqual(len(envs), 2)
        for env in envs:
            self.assertEqual(env["CARGO_BUILD_BUILD_DIR"], str(own))
            self.assertEqual(env["CARGO_TARGET_DIR"], str(own))


if __name__ == "__main__":
    unittest.main()
