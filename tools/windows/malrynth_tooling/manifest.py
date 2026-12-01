"""Versioned build and bootable-media artifact manifest (schema v1.0.0).

Staged into `/MALRYNTH/MANIFEST.JSN` inside FAT32 ESP disk images and emitted alongside
host `.img` files (`<image>.manifest.json`).

IMPORTANT HONESTY BOUNDARY (`docs/security/THREAT-MODEL.md` T12):
SHA-256 digests in this manifest detect accidental corruption and loader/kernel ABI drift only.
No Malrynth release-signing key exists prior to M5, so manifests are unsigned and provide zero
cryptographic publisher authentication against a deliberate attacker.
"""

from __future__ import annotations

import hashlib
import json
import re
import struct
import subprocess
import tomllib
from pathlib import Path

from .config import EXPECTED_BOOT_STAGE, MalrynthConfig, stage_required_markers

MANIFEST_SCHEMA_VERSION = "1.0.0"
MANIFEST_ESP_PATH = "/MALRYNTH/MANIFEST.JSN"
MANIFEST_FAT_NAME83 = b"MANIFESTJSN"

INTEGRITY_NOTICE = (
    "SHA-256 digests verify accidental storage corruption and loader/kernel build-pair "
    "matching only. They do NOT provide cryptographic publisher authentication or tamper "
    "resistance; Malrynth signing keys do not exist prior to M5 (docs/security/THREAT-MODEL.md T12)."
)

_BOOT_ABI_RE = re.compile(r"pub\s+const\s+BOOT_ABI_VERSION\s*:\s*u32\s*=\s*(\d+)\s*;")
_KERNEL_ABI_MARKER_RE = re.compile(rb"ABI-V(\d+)(?:\s+(DEBUG|RELEASE))?")


def _sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def read_boot_abi_version(repo_root: Path | None = None) -> int:
    """Parse ``BOOT_ABI_VERSION`` directly from ``core/abi/src/lib.rs``."""
    cfg = MalrynthConfig(repo_root)
    abi_src = cfg.root / "core" / "abi" / "src" / "lib.rs"
    if not abi_src.is_file():
        raise FileNotFoundError(f"missing ABI source file: {abi_src}")
    content = abi_src.read_text(encoding="utf-8")
    match = _BOOT_ABI_RE.search(content)
    if match is None:
        raise ValueError(f"failed to parse BOOT_ABI_VERSION from {abi_src}")
    return int(match.group(1))


def read_kernel_version(repo_root: Path | None = None) -> str:
    """Read the workspace version from ``Cargo.toml`` matching ``core/kernel/src/main.rs``."""
    cfg = MalrynthConfig(repo_root)
    cargo_toml = cfg.root / "Cargo.toml"
    if not cargo_toml.is_file():
        return "0.0.1-dev"
    parsed = tomllib.loads(cargo_toml.read_text(encoding="utf-8"))
    base_version = (
        parsed.get("workspace", {}).get("package", {}).get("version", "0.0.1")
    )
    kernel_main = cfg.root / "core" / "kernel" / "src" / "main.rs"
    if kernel_main.is_file():
        src = kernel_main.read_text(encoding="utf-8")
        if 'concat!(env!("CARGO_PKG_VERSION"), "-dev")' in src:
            return f"{base_version}-dev"
    return str(base_version)


def read_git_head_commit(repo_root: Path | None = None) -> str:
    """Return the 40-hex ``HEAD`` commit SHA, or ``'unknown'`` outside a Git checkout."""
    cfg = MalrynthConfig(repo_root)
    try:
        res = subprocess.run(
            ["git", "-C", str(cfg.root), "rev-parse", "HEAD"],
            capture_output=True,
            text=True,
            timeout=5.0,
            check=False,
        )
        candidate = res.stdout.strip()
        if res.returncode == 0 and re.fullmatch(r"[0-9a-f]{40}", candidate):
            return candidate
    except (OSError, subprocess.SubprocessError):
        pass
    return "unknown"


def _infer_profile_from_size_report(repo_root: Path | None = None) -> str | None:
    cfg = MalrynthConfig(repo_root)
    size_report = cfg.build_dir / "size-report.txt"
    if not size_report.is_file():
        return None
    try:
        for line in size_report.read_text(encoding="utf-8").splitlines():
            key, sep, val = line.partition("=")
            if sep and key.strip() == "profile" and val.strip() in {"release", "debug"}:
                return val.strip()
    except OSError:
        return None
    return None


def inspect_loader_pe_bytes(loader_bytes: bytes) -> dict[str, object]:
    """Validate an in-memory 64-bit UEFI PE32+ loader image."""
    if len(loader_bytes) < 128:
        raise ValueError(f"loader PE binary too small ({len(loader_bytes)} bytes)")
    if loader_bytes[:2] != b"MZ":
        raise ValueError("loader missing MZ DOS signature")
    (e_lfanew,) = struct.unpack_from("<I", loader_bytes, 0x3C)
    if e_lfanew + 24 > len(loader_bytes):
        raise ValueError(f"loader invalid e_lfanew offset {e_lfanew}")
    if loader_bytes[e_lfanew : e_lfanew + 4] != b"PE\x00\x00":
        raise ValueError("loader missing PE\\0\\0 signature")
    coff = e_lfanew + 4
    machine, sections = struct.unpack_from("<HH", loader_bytes, coff)
    (opt_size,) = struct.unpack_from("<H", loader_bytes, coff + 16)
    if machine != 0x8664:
        raise ValueError(f"loader PE machine must be 0x8664 (AMD64), got {hex(machine)}")
    opt = coff + 20
    if opt_size < 70 or opt + 70 > len(loader_bytes):
        raise ValueError("loader PE optional header truncated")
    (magic,) = struct.unpack_from("<H", loader_bytes, opt)
    (subsystem,) = struct.unpack_from("<H", loader_bytes, opt + 68)
    if magic != 0x20B:
        raise ValueError(f"loader must be PE32+ (0x20B), got {hex(magic)}")
    if subsystem != 10:
        raise ValueError(f"loader PE subsystem must be EFI_APPLICATION (10), got {subsystem}")
    return {
        "pe_machine": "AMD64",
        "pe_subsystem": "IMAGE_SUBSYSTEM_EFI_APPLICATION",
        "sections": sections,
        "size_bytes": len(loader_bytes),
        "sha256": _sha256_bytes(loader_bytes),
    }


def inspect_kernel_elf_bytes(
    kernel_bytes: bytes,
    *,
    expected_boot_abi: int,
) -> dict[str, object]:
    """Validate an in-memory ELF64 ``ET_EXEC`` kernel and cross-check its ``ABI-V<N>`` identity."""
    if len(kernel_bytes) < 64:
        raise ValueError(f"kernel ELF binary too small ({len(kernel_bytes)} bytes)")
    if kernel_bytes[:4] != b"\x7fELF":
        raise ValueError("kernel missing \\x7fELF magic")
    if kernel_bytes[4] != 2 or kernel_bytes[5] != 1:
        raise ValueError("kernel must be 64-bit little-endian ELF")
    e_type, e_machine = struct.unpack_from("<HH", kernel_bytes, 0x10)
    (e_entry,) = struct.unpack_from("<Q", kernel_bytes, 0x18)
    (e_phoff,) = struct.unpack_from("<Q", kernel_bytes, 0x20)
    e_phentsize, e_phnum = struct.unpack_from("<HH", kernel_bytes, 0x36)
    if e_type != 2:
        raise ValueError(f"kernel ELF must be ET_EXEC (2), got {e_type}")
    if e_machine != 0x3E:
        raise ValueError(f"kernel ELF must be EM_X86_64 (0x3E), got {hex(e_machine)}")
    if e_entry == 0:
        raise ValueError("kernel ELF entry point is 0x0")

    pt_load_count = 0
    if e_phnum > 0:
        if e_phentsize != 56:
            raise ValueError(f"kernel ELF unexpected e_phentsize={e_phentsize}")
        ph_end = e_phoff + e_phnum * e_phentsize
        if ph_end > len(kernel_bytes):
            raise ValueError("kernel ELF program header table truncated")
        for idx in range(e_phnum):
            ph_base = e_phoff + idx * e_phentsize
            (p_type,) = struct.unpack_from("<I", kernel_bytes, ph_base)
            if p_type == 1:
                pt_load_count += 1

    matches = list(_KERNEL_ABI_MARKER_RE.finditer(kernel_bytes))
    detected_profile: str | None = None
    abi_identity = "synthetic-header-only"
    if matches:
        versions = {int(m.group(1)) for m in matches}
        if versions != {expected_boot_abi}:
            found_desc = ", ".join(f"ABI-V{v}" for v in sorted(versions))
            raise ValueError(
                f"kernel binary ABI mismatch: binary embeds {found_desc}, "
                f"expected BOOT_ABI_VERSION={expected_boot_abi}"
            )
        first = matches[0]
        abi_identity = first.group(0).decode("ascii")
        if first.group(2) == b"DEBUG":
            detected_profile = "debug"
        elif first.group(2) == b"RELEASE":
            detected_profile = "release"
    elif pt_load_count > 0:
        raise ValueError(
            f"kernel binary has {pt_load_count} PT_LOAD segment(s) but is missing "
            f"required ABI-V{expected_boot_abi} identity string"
        )

    return {
        "elf_entry": hex(e_entry),
        "pt_load_count": pt_load_count,
        "abi_identity": abi_identity,
        "detected_profile": detected_profile,
        "size_bytes": len(kernel_bytes),
        "sha256": _sha256_bytes(kernel_bytes),
    }


def build_media_manifest(
    loader_bytes: bytes,
    kernel_bytes: bytes,
    *,
    repo_root: Path | None = None,
    build_profile: str | None = None,
) -> dict[str, object]:
    """Construct a schema v1.0.0 manifest dictionary from validated loader and kernel bytes."""
    boot_abi = read_boot_abi_version(repo_root)
    loader_info = inspect_loader_pe_bytes(loader_bytes)
    kernel_info = inspect_kernel_elf_bytes(kernel_bytes, expected_boot_abi=boot_abi)

    resolved_profile = (
        build_profile
        or (str(kernel_info["detected_profile"]) if kernel_info["detected_profile"] else None)
        or _infer_profile_from_size_report(repo_root)
        or "release"
    )
    if resolved_profile not in {"release", "debug"}:
        raise ValueError(f"unsupported build_profile {resolved_profile!r}")

    expected_stage = EXPECTED_BOOT_STAGE
    markers = list(stage_required_markers(expected_stage))

    return {
        "schema_version": MANIFEST_SCHEMA_VERSION,
        "kernel_version": read_kernel_version(repo_root),
        "build_commit": read_git_head_commit(repo_root),
        "architecture": "x86_64",
        "boot_abi_version": boot_abi,
        "expected_milestone": expected_stage,
        "stage_required_markers": markers,
        "build_profile": resolved_profile,
        "media_layout": "gpt-fat32-esp",
        "artifacts": {
            "loader": {
                "path": "/EFI/BOOT/BOOTX64.EFI",
                "size_bytes": loader_info["size_bytes"],
                "sha256": loader_info["sha256"],
                "pe_machine": loader_info["pe_machine"],
                "pe_subsystem": loader_info["pe_subsystem"],
            },
            "kernel": {
                "path": "/MALRYNTH/KERNEL.ELF",
                "size_bytes": kernel_info["size_bytes"],
                "sha256": kernel_info["sha256"],
                "elf_entry": kernel_info["elf_entry"],
                "pt_load_count": kernel_info["pt_load_count"],
                "abi_identity": kernel_info["abi_identity"],
            },
        },
        "integrity_notice": INTEGRITY_NOTICE,
        "compatibility_restrictions": {
            "firmware": "UEFI 64-bit (x86_64) required; Legacy BIOS / CSM unsupported",
            "paging": "CR4.LA57 == 0 (4-level paging required; 5-level paging unsupported)",
            "cpu_features": [
                "x86_64 long mode (lm)",
                "CPUID.80000001H:EDX.NX (Execute Disable) required",
            ],
            "secure_boot": "Must be disabled (unsigned pre-M5 binaries)",
        },
    }


def serialize_manifest(manifest: dict[str, object]) -> bytes:
    """Serialize ``manifest`` deterministically to UTF-8 JSON bytes."""
    return (json.dumps(manifest, indent=2, sort_keys=True) + "\n").encode("utf-8")


def validate_manifest_against_payloads(
    manifest_bytes: bytes,
    loader_bytes: bytes,
    kernel_bytes: bytes,
    *,
    repo_root: Path | None = None,
    expected_boot_abi: int | None = None,
) -> dict[str, object]:
    """Verify embedded `/MALRYNTH/MANIFEST.JSN` against staged loader, kernel, and Boot ABI v3."""
    try:
        manifest = json.loads(manifest_bytes.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise ValueError(f"corrupt MANIFEST.JSN JSON: {exc}") from exc

    if not isinstance(manifest, dict):
        raise ValueError("MANIFEST.JSN root must be a JSON object")
    if manifest.get("schema_version") != MANIFEST_SCHEMA_VERSION:
        raise ValueError(
            f"unsupported manifest schema_version {manifest.get('schema_version')!r}; "
            f"expected {MANIFEST_SCHEMA_VERSION!r}"
        )
    if manifest.get("architecture") != "x86_64":
        raise ValueError(f"unexpected manifest architecture: {manifest.get('architecture')!r}")
    if manifest.get("media_layout") != "gpt-fat32-esp":
        raise ValueError(f"unexpected manifest media_layout: {manifest.get('media_layout')!r}")

    required_abi = (
        expected_boot_abi if expected_boot_abi is not None else read_boot_abi_version(repo_root)
    )
    manifest_abi = manifest.get("boot_abi_version")
    if manifest_abi != required_abi:
        raise ValueError(
            f"manifest boot_abi_version mismatch: manifest has {manifest_abi!r}, "
            f"expected {required_abi}"
        )

    loader_info = inspect_loader_pe_bytes(loader_bytes)
    kernel_info = inspect_kernel_elf_bytes(kernel_bytes, expected_boot_abi=required_abi)

    artifacts = manifest.get("artifacts")
    if not isinstance(artifacts, dict):
        raise ValueError("manifest missing artifacts object")
    loader_art = artifacts.get("loader")
    kernel_art = artifacts.get("kernel")
    if not isinstance(loader_art, dict) or not isinstance(kernel_art, dict):
        raise ValueError("manifest missing loader or kernel artifact metadata")

    if loader_art.get("sha256") != loader_info["sha256"]:
        raise ValueError("staged BOOTX64.EFI sha256 does not match MANIFEST.JSN")
    if loader_art.get("size_bytes") != loader_info["size_bytes"]:
        raise ValueError("staged BOOTX64.EFI size_bytes does not match MANIFEST.JSN")
    if loader_art.get("pe_machine") != "AMD64":
        raise ValueError("manifest loader pe_machine must be AMD64")

    if kernel_art.get("sha256") != kernel_info["sha256"]:
        raise ValueError("staged KERNEL.ELF sha256 does not match MANIFEST.JSN")
    if kernel_art.get("size_bytes") != kernel_info["size_bytes"]:
        raise ValueError("staged KERNEL.ELF size_bytes does not match MANIFEST.JSN")
    if kernel_art.get("elf_entry") != kernel_info["elf_entry"]:
        raise ValueError("staged KERNEL.ELF elf_entry does not match MANIFEST.JSN")
    if kernel_art.get("pt_load_count") != kernel_info["pt_load_count"]:
        raise ValueError("staged KERNEL.ELF pt_load_count does not match MANIFEST.JSN")

    if not isinstance(manifest.get("integrity_notice"), str) or "SHA-256" not in str(
        manifest.get("integrity_notice")
    ):
        raise ValueError("manifest missing required unsigned-integrity notice")
    if not isinstance(manifest.get("compatibility_restrictions"), dict):
        raise ValueError("manifest missing compatibility_restrictions")

    return manifest
