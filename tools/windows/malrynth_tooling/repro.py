"""Native Windows build-reproducibility gate across differing directory path lengths."""

from __future__ import annotations

import shutil
import sys
import tempfile
from pathlib import Path

from .build import build_image
from .config import MalrynthConfig
from .util import compute_sha256, format_fail, format_info, format_ok


def check_reproducible(repo_root: Path | None = None) -> int:
    """Build at primary and alternate longer path, verifying identical PE/ELF SHA-256 digests."""
    primary_cfg = MalrynthConfig(repo_root)
    print(format_info("building at primary path"))
    if build_image(primary_cfg.root) != 0:
        print(format_fail("primary build failed"), file=sys.stderr)
        return 1

    with tempfile.TemporaryDirectory(
        prefix="malrynth-alternate-build-path-for-reproducibility-check-"
    ) as temp_dir:
        alt_root = Path(temp_dir) / "nested-alternate-src-dir"
        alt_root.mkdir(parents=True, exist_ok=True)
        print(format_info(f"copying sources to {alt_root}"))
        for item in (
            "core",
            "tools",
            ".cargo",
            "Cargo.toml",
            "Cargo.lock",
            "rust-toolchain.toml",
            "rustfmt.toml",
        ):
            src = primary_cfg.root / item
            dst = alt_root / item
            if src.is_dir():
                shutil.copytree(
                    src,
                    dst,
                    ignore=shutil.ignore_patterns("target", "esp", "build", ".git", "__pycache__"),
                )
            elif src.is_file():
                shutil.copy2(src, dst)

        print(format_info("building at alternate path"))
        alt_cfg = MalrynthConfig(alt_root)
        # MalrynthConfig honours CARGO_TARGET_DIR; inherited, both builds would share artifacts.
        alt_target = alt_cfg.root / "target"
        if alt_target == primary_cfg.cargo_target_dir:
            print(format_fail("alternate and primary builds share a target directory"), file=sys.stderr)
            return 1
        if build_image(alt_cfg.root, cargo_target_dir=alt_target) != 0:
            print(format_fail("alternate build failed"), file=sys.stderr)
            return 1

        failures = 0
        for rel in ("malrynth/kernel.elf", "EFI/BOOT/BOOTX64.EFI"):
            p_file = primary_cfg.esp_dir / rel
            a_file = alt_cfg.esp_dir / rel
            ha = compute_sha256(p_file)
            hb = compute_sha256(a_file)
            if ha == hb:
                print(format_ok(f"{rel:<24} {ha}"))
            else:
                print(format_fail(f"{rel:<24} DIFFERS"), file=sys.stderr)
                print(format_fail(f"  primary   {ha}"), file=sys.stderr)
                print(format_fail(f"  alternate {hb}"), file=sys.stderr)
                failures += 1

    if failures == 0:
        print(format_ok("builds are byte-reproducible across build directories"))
        return 0
    print(format_fail("builds are NOT reproducible across build directories"), file=sys.stderr)
    return 1
