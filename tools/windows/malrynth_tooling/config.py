"""Configuration and path management for Malrynth Windows tooling.

THIS MODULE IS NOT THE SINGLE SOURCE OF TRUTH for the shared M0 compiler/linker
contract. The same contract is defined a second time, for POSIX/Linux development, as
``KERNEL_RUSTFLAGS`` / ``LOADER_RUSTFLAGS`` in ``tools/lib.sh``. Neither definition is
authoritative over the other.

Any change to :attr:`MalrynthConfig.kernel_flags_list` or
:attr:`MalrynthConfig.loader_flags_list` MUST be mirrored in ``tools/lib.sh`` AND
validated on both Linux and Windows before it lands. The non-remap switches must stay
byte-identical across the two definitions; ``tests/windows-tooling/test_flag_contract.py``
fails if they drift apart. The ``--remap-path-prefix`` flags are host-derived and are
deliberately NOT identical: this module additionally emits forward-slash variants
because rustc observes a mixture of separator styles on Windows.

See ``.cargo/config.toml`` for the full rationale.
"""

from __future__ import annotations

import os
import subprocess
from pathlib import Path

TARGET_LOADER = "x86_64-unknown-uefi"
TARGET_KERNEL = "x86_64-unknown-none"

EXPECTED_BOOT_STAGE = "M1D_LOCAL"
BOOT_OK_MARKER = "MALRYNTH_M0_BOOT_OK"
M1A_OK_MARKER = "MALRYNTH_M1A_MEMORY_OK"
M1B_OK_MARKER = "MALRYNTH_M1B_VMEM_OK"
M1C_OK_MARKER = "MALRYNTH_M1C_EXCEPTIONS_OK"
M1D_LOCAL_OK_MARKER = "MALRYNTH_M1D_LOCAL_TIMER_OK"
M1D_IOAPIC_OK_MARKER = "MALRYNTH_M1D_IOAPIC_OK"
M1E_MADT_OK_MARKER = "MALRYNTH_M1E_MADT_OK"
BOOT_FAIL_MARKER = "MALRYNTH_M0_BOOT_FAIL"

KNOWN_SUCCESS_MARKERS = (
    BOOT_OK_MARKER,
    M1A_OK_MARKER,
    M1B_OK_MARKER,
    M1C_OK_MARKER,
    M1D_LOCAL_OK_MARKER,
    M1D_IOAPIC_OK_MARKER,
    M1E_MADT_OK_MARKER,
)

STAGE_REQUIRED_MARKERS: dict[str, tuple[str, ...]] = {
    "M0": (BOOT_OK_MARKER,),
    "M1A": (M1A_OK_MARKER, BOOT_OK_MARKER),
    "M1B": (M1A_OK_MARKER, M1B_OK_MARKER, BOOT_OK_MARKER),
    "M1C": (M1A_OK_MARKER, M1B_OK_MARKER, M1C_OK_MARKER, BOOT_OK_MARKER),
    "M1D_LOCAL": (
        M1A_OK_MARKER,
        M1B_OK_MARKER,
        M1C_OK_MARKER,
        M1D_LOCAL_OK_MARKER,
        M1D_IOAPIC_OK_MARKER,
        M1E_MADT_OK_MARKER,
        BOOT_OK_MARKER,
    ),
}


def stage_required_markers(stage: str) -> tuple[str, ...]:
    """Return the exact ordered markers required for a normal boot of ``stage``."""
    try:
        return STAGE_REQUIRED_MARKERS[stage]
    except KeyError as exc:
        raise ValueError(
            f"unsupported boot stage {stage!r}; expected one of {tuple(STAGE_REQUIRED_MARKERS)}"
        ) from exc


def stage_panic_prerequisite_markers(stage: str) -> tuple[str, ...]:
    """Return prerequisite stage markers expected before deliberate ``panic-test`` triggers."""
    required = stage_required_markers(stage)
    return tuple(m for m in required if m != BOOT_OK_MARKER)


def find_repo_root(start_path: Path | None = None) -> Path:
    """Find the root directory of the Malrynth repository."""
    if start_path is None:
        start_path = Path.cwd()
    curr = start_path.resolve()
    for parent in [curr, *curr.parents]:
        if (parent / "Cargo.toml").is_file() and (parent / "core").is_dir() and (parent / "tools").is_dir():
            return parent
    # Fallback to current directory if not found
    return curr


class MalrynthConfig:
    """Holds derived paths and compiler flags for a build session."""

    def __init__(self, root: Path | None = None) -> None:
        self.root = find_repo_root(root)

        # Cargo target directory honoring CARGO_TARGET_DIR env var
        env_target = os.environ.get("CARGO_TARGET_DIR")
        if env_target:
            self.cargo_target_dir = Path(env_target).resolve()
        else:
            self.cargo_target_dir = self.root / "target"

        self.esp_dir = self.root / "esp"
        self.build_dir = self.root / "build"

    @property
    def cargo_home(self) -> Path:
        env_cargo_home = os.environ.get("CARGO_HOME")
        if env_cargo_home:
            return Path(env_cargo_home).resolve()
        return Path.home() / ".cargo"

    @property
    def rust_sysroot(self) -> Path:
        try:
            res = subprocess.run(
                ["rustc", "--print", "sysroot"],
                capture_output=True,
                text=True,
                check=True,
            )
            return Path(res.stdout.strip()).resolve()
        except Exception:
            return Path("/nonexistent")

    def get_remap_flags(self) -> list[str]:
        """Return rustc path remapping flags for reproducibility."""
        remaps = [
            f"--remap-path-prefix={self.root}=/malrynth",
            f"--remap-path-prefix={self.cargo_home}=/cargo",
            f"--remap-path-prefix={self.rust_sysroot}=/rust",
        ]
        # Also include forward-slash variant if backslashes are present
        root_fwd = str(self.root).replace("\\", "/")
        if root_fwd != str(self.root):
            remaps.append(f"--remap-path-prefix={root_fwd}=/malrynth")
        cargo_fwd = str(self.cargo_home).replace("\\", "/")
        if cargo_fwd != str(self.cargo_home):
            remaps.append(f"--remap-path-prefix={cargo_fwd}=/cargo")
        rust_fwd = str(self.rust_sysroot).replace("\\", "/")
        if rust_fwd != str(self.rust_sysroot):
            remaps.append(f"--remap-path-prefix={rust_fwd}=/rust")
        return remaps

    @property
    def kernel_flags_list(self) -> list[str]:
        return [
            "-C", "relocation-model=static",
            "-C", "code-model=kernel",
            "-C", "force-frame-pointers=yes",
            *self.get_remap_flags(),
        ]

    @property
    def loader_flags_list(self) -> list[str]:
        return ["-C", "link-arg=/Brepro", "-C", "link-arg=/DEBUG:NONE", *self.get_remap_flags()]

    @property
    def kernel_rustflags(self) -> str:
        """Space-separated compiler flags (or for CARGO_ENCODED_RUSTFLAGS fallback)."""
        return " ".join(self.kernel_flags_list)

    @property
    def loader_rustflags(self) -> str:
        """Space-separated compiler flags (or for CARGO_ENCODED_RUSTFLAGS fallback)."""
        return " ".join(self.loader_flags_list)

    @property
    def kernel_encoded_rustflags(self) -> str:
        """Unit-separator encoded flags (CARGO_ENCODED_RUSTFLAGS), safe for paths with spaces."""
        return "\x1f".join(self.kernel_flags_list)

    @property
    def loader_encoded_rustflags(self) -> str:
        """Unit-separator encoded flags (CARGO_ENCODED_RUSTFLAGS), safe for paths with spaces."""
        return "\x1f".join(self.loader_flags_list)
