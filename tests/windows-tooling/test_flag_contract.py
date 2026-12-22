"""The shared M0 compiler/linker contract has two platform definitions; they must agree.

`tools/lib.sh` (POSIX) and `tools/windows/malrynth_tooling/config.py` (native Windows)
each define the same shared contract. Neither is authoritative over the other, so nothing
structural stops one from being changed alone -- which would produce two silently
divergent toolchains that both still build. This test is what stops that.

Only the NON-REMAP switches are compared. The `--remap-path-prefix` flags are host-derived
and deliberately differ between the two definitions (see `.cargo/config.toml`).
"""

from __future__ import annotations

import ast
import re
import shutil
import subprocess
import sys
import unittest
from pathlib import Path

_repo_root = Path(__file__).resolve().parent.parent.parent
_tools_dir = _repo_root / "tools" / "windows"
if str(_tools_dir) not in sys.path:
    sys.path.insert(0, str(_tools_dir))

from malrynth_tooling.config import (
    EXPECTED_BOOT_STAGE,
    STAGE_REQUIRED_MARKERS,
    MalrynthConfig,
    stage_required_markers,
)

REMAP_PREFIX = "--remap-path-prefix="


def find_contract_bash() -> str | None:
    """Find a Bash that can source this Windows checkout.

    On Windows, ``bash.exe`` earlier on PATH may be the WSL launcher. It cannot use the
    native process working directory passed by ``subprocess`` and exits before running the
    command. Prefer the Git-for-Windows Bash paired with the active ``git`` executable.
    """
    if sys.platform == "win32":
        try:
            git_exec_path = subprocess.run(
                ["git", "--exec-path"], capture_output=True, text=True, check=True
            ).stdout.strip()
            candidate = Path(git_exec_path).parents[2] / "bin" / "bash.exe"
            if candidate.is_file():
                return str(candidate)
        except (FileNotFoundError, subprocess.CalledProcessError, IndexError):
            pass
    return shutil.which("bash")


def contract_switches(tokens: list[str]) -> list[str]:
    """Return the leading non-remap switches.

    Both definitions append their remap flags last, so truncating at the first remap
    token is exact -- and, unlike filtering, stays correct when a host path contains a
    space and the shell definition has already joined the remaps into one string.
    """
    contract: list[str] = []
    for token in tokens:
        if token.startswith(REMAP_PREFIX):
            break
        contract.append(token)
    return contract


class TestFlagContract(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.bash = find_contract_bash()

    def _shell_flags(self, name: str) -> list[str]:
        if not self.bash:
            self.skipTest("bash is unavailable; cannot read the POSIX contract definition")
        res = subprocess.run(
            [self.bash, "-c", f'source tools/lib.sh; printf "%s" "${name}"'],
            cwd=_repo_root,
            capture_output=True,
            text=True,
        )
        self.assertEqual(
            res.returncode, 0, f"sourcing tools/lib.sh failed: {res.stderr.strip()}"
        )
        return contract_switches(res.stdout.split())

    def _python_flags(self, attribute: str) -> list[str]:
        cfg = MalrynthConfig(_repo_root)
        return contract_switches(list(getattr(cfg, attribute)))

    def test_kernel_contract_matches_across_platform_definitions(self) -> None:
        shell = self._shell_flags("KERNEL_RUSTFLAGS")
        python = self._python_flags("kernel_flags_list")
        self.assertTrue(shell, "tools/lib.sh defined no kernel contract switches")
        self.assertEqual(
            shell,
            python,
            "KERNEL contract drifted: tools/lib.sh and "
            "tools/windows/malrynth_tooling/config.py must be updated together",
        )

    def test_loader_contract_matches_across_platform_definitions(self) -> None:
        shell = self._shell_flags("LOADER_RUSTFLAGS")
        python = self._python_flags("loader_flags_list")
        self.assertTrue(shell, "tools/lib.sh defined no loader contract switches")
        self.assertEqual(
            shell,
            python,
            "LOADER contract drifted: tools/lib.sh and "
            "tools/windows/malrynth_tooling/config.py must be updated together",
        )

    def test_contract_is_actually_parsed_and_not_silently_empty(self) -> None:
        """Two empty lists compare equal; prove the parse found real switches."""
        for attribute in ("kernel_flags_list", "loader_flags_list"):
            with self.subTest(attribute=attribute):
                contract = self._python_flags(attribute)
                self.assertGreaterEqual(len(contract), 2)
                self.assertEqual(contract[0], "-C")

    def test_remap_flags_are_excluded_from_the_compared_contract(self) -> None:
        cfg = MalrynthConfig(_repo_root)
        full = list(cfg.kernel_flags_list)
        self.assertTrue(
            any(token.startswith(REMAP_PREFIX) for token in full),
            "expected remap flags to be present in the full flag list",
        )
        self.assertFalse(
            any(token.startswith(REMAP_PREFIX) for token in contract_switches(full))
        )

    def test_expected_boot_stage_matches_across_platform_definitions(self) -> None:
        if not self.bash:
            self.skipTest("bash is unavailable; cannot read the POSIX stage definition")
        res = subprocess.run(
            [self.bash, "-c", 'source tools/lib.sh; printf "%s" "${EXPECTED_BOOT_STAGE}"'],
            cwd=_repo_root,
            capture_output=True,
            text=True,
        )
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(res.stdout.strip(), EXPECTED_BOOT_STAGE)

    def test_stage_required_markers_match_across_platform_definitions(self) -> None:
        if not self.bash:
            self.skipTest("bash is unavailable; cannot read the POSIX stage markers")
        for stage in STAGE_REQUIRED_MARKERS:
            with self.subTest(stage=stage):
                res = subprocess.run(
                    [self.bash, "-c", f'source tools/lib.sh; stage_required_markers "{stage}"'],
                    cwd=_repo_root,
                    capture_output=True,
                    text=True,
                )
                self.assertEqual(res.returncode, 0, res.stderr)
                shell_markers = tuple(line.strip() for line in res.stdout.splitlines() if line.strip())
                self.assertEqual(shell_markers, stage_required_markers(stage))


class TestCargoIsLocked(unittest.TestCase):
    """Every cargo call that resolves dependencies must honour the committed lock file."""

    SUBCOMMANDS = ("build", "clippy", "test", "run", "check")

    def test_shell_tools_and_workflows_pass_locked(self) -> None:
        call = re.compile(r"\bcargo (?:%s)\b" % "|".join(self.SUBCOMMANDS))
        files = [p for p in (_repo_root / "tools").iterdir() if p.is_file()]
        files += sorted((_repo_root / "tools" / "hooks").iterdir())
        files += sorted((_repo_root / ".github" / "workflows").glob("*.yml"))
        found = 0
        for path in files:
            text = path.read_text(encoding="utf-8").replace("\\\n", " ")
            for line in text.splitlines():
                if line.lstrip().startswith("#") or not call.search(line):
                    continue
                found += 1
                with self.subTest(file=path.name, line=line.strip()):
                    self.assertIn("--locked", line.split(" -- ")[0])
        self.assertGreaterEqual(found, 12, "the scan no longer finds the cargo calls")

    def test_python_tooling_passes_locked(self) -> None:
        found = 0
        for path in sorted((_tools_dir / "malrynth_tooling").glob("*.py")):
            for node in ast.walk(ast.parse(path.read_text(encoding="utf-8"))):
                if not isinstance(node, ast.List):
                    continue
                words = [e.value if isinstance(e, ast.Constant) else None for e in node.elts]
                if words[:1] != ["cargo"] or len(words) < 2 or words[1] not in self.SUBCOMMANDS:
                    continue
                found += 1
                with self.subTest(file=path.name, line=node.lineno):
                    self.assertIn("--locked", words)
        self.assertGreaterEqual(found, 11, "the scan no longer finds the cargo calls")


if __name__ == "__main__":
    unittest.main()
