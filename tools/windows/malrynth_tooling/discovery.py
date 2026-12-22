"""Discovery functions for Windows host, Git, Rust toolchain, QEMU, and OVMF firmware."""

from __future__ import annotations

import ctypes
import os
import platform
import shutil
import subprocess
import sys
from pathlib import Path

from .config import TARGET_KERNEL, TARGET_LOADER


def _firmware_architecture(path: Path, *, is_code: bool) -> str | None:
    """Classify known firmware filenames without guessing from binary contents."""
    name = path.name.lower()
    if "secure" in name and is_code:
        return "secure-x86"
    if "aarch64" in name or "arm" in name:
        return "arm"
    if "x86_64" in name or "i386" in name or name.startswith("ovmf_") or "ovmf-x86_64" in name:
        return "x86"
    return None


def validate_firmware_pair(code_path: Path, vars_path: Path) -> tuple[bool, str]:
    """Validate a known-compatible, non-Secure-Boot CODE/VARS pair.

    QEMU deliberately ships one x86 variable-store template as
    ``edk2-i386-vars.fd`` for both i386 and x86_64 CODE images. Architecture
    compatibility therefore cannot be inferred by requiring identical filename labels.
    """
    code = code_path.resolve()
    vars_file = vars_path.resolve()
    if not code.is_file():
        return False, f"CODE not found: {code}"
    if not vars_file.is_file():
        return False, f"VARS not found: {vars_file}"

    code_arch = _firmware_architecture(code, is_code=True)
    vars_arch = _firmware_architecture(vars_file, is_code=False)
    if code_arch == "secure-x86":
        return False, "Secure Boot CODE is not supported by the current M0 contract"
    if code_arch is None or vars_arch is None:
        return False, "unrecognized firmware filename family"
    if code_arch != vars_arch:
        return False, f"architecture mismatch: CODE={code_arch}, VARS={vars_arch}"
    return True, f"compatible {code_arch} firmware pair"


def get_host_info() -> dict[str, str]:
    """Retrieve host OS, version, architecture, and CPU count."""
    os_name = platform.system()
    os_release = platform.release()
    os_version = platform.version()
    arch = platform.machine()
    cpus = str(os.cpu_count() or "?")

    pretty_os = f"{os_name} {os_release} (Build {os_version})"
    kernel_str = f"{os_name} {os_version}"

    if sys.platform == "win32":
        try:
            win_ver = sys.getwindowsversion()
            major = win_ver.major
            minor = win_ver.minor
            build = win_ver.build
            kernel_str = f"NT {major}.{minor}.{build}"

            edition = ""
            display_ver = ""
            try:
                import winreg
                key = winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
                try:
                    display_ver, _ = winreg.QueryValueEx(key, "DisplayVersion")
                except Exception:
                    pass
                try:
                    edition, _ = winreg.QueryValueEx(key, "EditionID")
                except Exception:
                    pass
                finally:
                    key.Close()
            except Exception:
                pass

            edition_str = f" {edition}" if edition else ""
            ver_str = f" {display_ver}" if display_ver else ""

            if major == 10 and build >= 22000:
                pretty_os = f"Windows 11{edition_str}{ver_str} (Build {build}, NT {major}.{minor})"
            elif major == 10:
                pretty_os = f"Windows 10{edition_str}{ver_str} (Build {build}, NT {major}.{minor})"
            else:
                pretty_os = f"Windows {major}.{minor}{edition_str} (Build {build})"
        except Exception:
            pass

    return {
        "os": pretty_os,
        "kernel": kernel_str,
        "architecture": arch,
        "cpus": cpus,
    }


def get_filesystem_info(path: Path) -> dict[str, str | int]:
    """Retrieve filesystem type and free space for the drive hosting path."""
    abs_path = path.resolve()
    fs_type = "unknown"
    free_bytes = 0
    total_bytes = 0

    if sys.platform == "win32":
        try:
            drive = abs_path.drive
            if not drive and str(abs_path).startswith("\\\\"):
                # UNC path root
                root_path = str(abs_path).split("\\")[0:4]
                root_str = "\\".join(root_path) + "\\"
            else:
                root_str = f"{drive}\\" if drive else str(abs_path)

            volume_name_buf = ctypes.create_unicode_buffer(261)
            fs_name_buf = ctypes.create_unicode_buffer(261)
            serial_number = ctypes.c_ulong()
            max_component_length = ctypes.c_ulong()
            file_system_flags = ctypes.c_ulong()

            res = ctypes.windll.kernel32.GetVolumeInformationW(
                root_str,
                volume_name_buf,
                ctypes.sizeof(volume_name_buf) // 2,
                ctypes.byref(serial_number),
                ctypes.byref(max_component_length),
                ctypes.byref(file_system_flags),
                fs_name_buf,
                ctypes.sizeof(fs_name_buf) // 2,
            )
            if res != 0:
                fs_type = fs_name_buf.value
        except Exception:
            pass

    try:
        usage = shutil.disk_usage(abs_path)
        free_bytes = usage.free
        total_bytes = usage.total
    except Exception:
        pass

    return {
        "filesystem": fs_type,
        "free_bytes": free_bytes,
        "total_bytes": total_bytes,
        "free_gb": f"{free_bytes / (1024**3):.1f} GB",
    }


def get_git_info(repo_root: Path) -> dict[str, str | None]:
    """Retrieve Git version and relevant repository configuration."""
    git_version: str | None = None
    file_mode: str | None = None
    autocrlf: str | None = None
    eol: str | None = None

    try:
        res = subprocess.run(
            ["git", "--version"],
            capture_output=True,
            text=True,
            check=True,
        )
        git_version = res.stdout.strip()
    except Exception:
        pass

    if git_version is not None:
        def query_config(key: str) -> str | None:
            try:
                res = subprocess.run(
                    ["git", "-C", str(repo_root), "config", "--get", key],
                    capture_output=True,
                    text=True,
                )
                if res.returncode == 0:
                    return res.stdout.strip()
            except Exception:
                pass
            return None

        file_mode = query_config("core.fileMode")
        autocrlf = query_config("core.autocrlf")
        eol = query_config("core.eol")

    return {
        "git_version": git_version,
        "core_filemode": file_mode,
        "core_autocrlf": autocrlf,
        "core_eol": eol,
    }


def get_rust_toolchain_info() -> dict[str, object]:
    """Inspect rustup, rustc, cargo, and installed compilation targets."""
    info: dict[str, object] = {
        "rustup_version": None,
        "rustc_version": None,
        "cargo_version": None,
        "active_toolchain": None,
        "installed_targets": [],
        "loader_target_installed": False,
        "kernel_target_installed": False,
        "error": None,
    }

    try:
        res = subprocess.run(["rustup", "--version"], capture_output=True, text=True)
        if res.returncode == 0:
            info["rustup_version"] = res.stdout.splitlines()[0]
    except Exception:
        pass

    try:
        res = subprocess.run(["rustc", "--version"], capture_output=True, text=True)
        if res.returncode == 0:
            info["rustc_version"] = res.stdout.strip()
    except Exception:
        pass

    try:
        res = subprocess.run(["cargo", "--version"], capture_output=True, text=True)
        if res.returncode == 0:
            info["cargo_version"] = res.stdout.strip()
    except Exception:
        pass

    try:
        res = subprocess.run(["rustup", "show", "active-toolchain"], capture_output=True, text=True)
        if res.returncode == 0:
            info["active_toolchain"] = res.stdout.strip().splitlines()[0]
    except Exception:
        pass

    try:
        res = subprocess.run(["rustup", "target", "list", "--installed"], capture_output=True, text=True)
        if res.returncode == 0:
            targets = [line.strip() for line in res.stdout.splitlines() if line.strip()]
            info["installed_targets"] = targets
            info["loader_target_installed"] = TARGET_LOADER in targets
            info["kernel_target_installed"] = TARGET_KERNEL in targets
    except Exception:
        pass

    return info


def _which_outside_cwd(name: str) -> str | None:
    """``shutil.which`` over PATH, never returning a candidate from the current directory.

    Python below 3.12 always searches the current directory first on Windows, so each PATH
    entry is probed explicitly. It also adds no ``PATHEXT`` to a name that has a directory
    part, so the ``.exe`` suffix is spelled out.
    """
    cwd = Path.cwd().resolve()
    file_name = name + ".exe" if sys.platform == "win32" else name
    for entry in os.environ.get("PATH", "").split(os.pathsep):
        if not entry or Path(entry).resolve() == cwd:
            continue
        found = shutil.which(os.path.join(entry, file_name))
        if found:
            return found
    return None


def find_qemu(override_path: str | None = None) -> tuple[Path | None, str]:
    """Find qemu-system-x86_64 binary.

    Precedence:
    1. Explicit parameter or MALRYNTH_QEMU environment variable
    2. PATH discovery
    3. Standard Windows installation directories
    """
    env_override = override_path or os.environ.get("MALRYNTH_QEMU")
    if env_override:
        p = Path(env_override).resolve()
        if p.is_file():
            return p, f"environment override ({p})"
        return None, f"environment override path does not exist: {env_override}"

    # Search PATH
    which_qemu = _which_outside_cwd("qemu-system-x86_64")
    if which_qemu:
        return Path(which_qemu).resolve(), f"PATH ({which_qemu})"

    # Standard Windows install locations. No drive-root directory: any local account can
    # create files there. An unset base variable is skipped, not turned into a relative path.
    bases = [
        (os.environ.get("ProgramFiles", r"C:\Program Files"), ("qemu",)),
        (os.environ.get("ProgramFiles(x86)", r"C:\Program Files (x86)"), ("qemu",)),
        (os.environ.get("LOCALAPPDATA", ""), ("Programs", "qemu")),
        (os.environ.get("USERPROFILE", ""), ("scoop", "apps", "qemu", "current")),
    ]
    candidates = [Path(base, *parts, "qemu-system-x86_64.exe") for base, parts in bases if base]

    for cand in candidates:
        if cand.is_file():
            return cand.resolve(), f"standard location ({cand})"

    return None, "qemu-system-x86_64 not found on PATH or standard locations"


def get_qemu_version(qemu_path: Path) -> tuple[str | None, str]:
    """Probe a discovered QEMU executable using argv-only subprocess construction."""
    try:
        result = subprocess.run(
            [str(qemu_path), "--version"],
            capture_output=True,
            text=True,
            shell=False,
            check=False,
            timeout=10.0,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        return None, str(exc)
    first_line = result.stdout.splitlines()[0].strip() if result.stdout.splitlines() else ""
    if result.returncode != 0 or not first_line.startswith("QEMU emulator version "):
        return None, first_line or result.stderr.strip() or f"exit code {result.returncode}"
    return first_line.removeprefix("QEMU emulator version ").split()[0], first_line


def find_ovmf(
    code_override: str | None = None,
    vars_override: str | None = None,
    dir_override: str | None = None,
) -> tuple[Path | None, Path | None, str]:
    """Find OVMF firmware split CODE and VARS files.

    Precedence:
    1. MALRYNTH_OVMF_CODE and MALRYNTH_OVMF_VARS environment variables
    2. MALRYNTH_OVMF environment variable (directory or file prefix)
    3. Developer cache in %LOCALAPPDATA%\\Malrynth\\firmware or %USERPROFILE%\\.malrynth\\firmware
    4. QEMU share/ directory if QEMU is installed
    5. Standard Chocolatey/Scoop edk2 locations
    """
    code_env = code_override or os.environ.get("MALRYNTH_OVMF_CODE")
    vars_env = vars_override or os.environ.get("MALRYNTH_OVMF_VARS")

    if code_env and vars_env:
        c_path = Path(code_env).resolve()
        v_path = Path(vars_env).resolve()
        valid, reason = validate_firmware_pair(c_path, v_path)
        if valid:
            return c_path, v_path, f"explicit environment override (CODE + VARS; {reason})"
        missing = []
        if not c_path.is_file():
            missing.append(f"CODE not found: {c_path}")
        if not v_path.is_file():
            missing.append(f"VARS not found: {v_path}")
        if missing:
            return None, None, f"invalid environment override: {'; '.join(missing)}"
        return None, None, f"INVALID FIRMWARE PAIR -- {reason}"

    if code_env or vars_env:
        return None, None, "invalid environment override: both MALRYNTH_OVMF_CODE and MALRYNTH_OVMF_VARS are required"

    # Directory override
    dir_env = dir_override or os.environ.get("MALRYNTH_OVMF")
    search_dirs: list[Path] = []
    if dir_env:
        d_path = Path(dir_env).resolve()
        if d_path.is_dir():
            search_dirs.append(d_path)
        elif d_path.is_file():
            # If pointing to a single file, look in its parent
            search_dirs.append(d_path.parent)

    # Developer cache locations
    local_app_data = os.environ.get("LOCALAPPDATA", "")
    user_profile = os.environ.get("USERPROFILE", "")
    if local_app_data:
        search_dirs.append(Path(local_app_data) / "Malrynth" / "firmware")
    if user_profile:
        search_dirs.append(Path(user_profile) / ".malrynth" / "firmware")

    # QEMU installation directory
    qemu_bin, _ = find_qemu()
    if qemu_bin:
        search_dirs.append(qemu_bin.parent / "share")
        search_dirs.append(qemu_bin.parent)

    # Standard package locations
    search_dirs.append(Path(r"C:\ProgramData\chocolatey\lib\edk2-ovmf"))
    if user_profile:
        search_dirs.append(Path(user_profile) / "scoop" / "apps" / "edk2" / "current")
    if sys.platform != "win32":
        search_dirs.extend([
            Path("/usr/share/OVMF"),
            Path("/usr/share/edk2/ovmf"),
            Path("/usr/share/qemu"),
        ])

    pair_names = [
        ("OVMF_CODE_4M.fd", "OVMF_VARS_4M.fd"),
        ("OVMF_CODE.fd", "OVMF_VARS.fd"),
        ("edk2-x86_64-code.fd", "edk2-i386-vars.fd"),
        ("ovmf-x86_64-code.bin", "ovmf-x86_64-vars.bin"),
    ]

    known_code_names = [name for name, _ in pair_names] + [
        "edk2-x86_64-secure-code.fd",
        "edk2-aarch64-code.fd",
        "edk2-arm-code.fd",
    ]
    known_vars_names = [name for _, name in pair_names] + ["edk2-arm-vars.fd"]

    for s_dir in search_dirs:
        if not s_dir.is_dir():
            continue
        for code_name, vars_name in pair_names:
            c = s_dir / code_name
            v = s_dir / vars_name
            if c.is_file() and v.is_file():
                valid, reason = validate_firmware_pair(c, v)
                if valid:
                    return c.resolve(), v.resolve(), f"found in {s_dir}; {reason}"

        available_codes = [s_dir / name for name in known_code_names if (s_dir / name).is_file()]
        available_vars = [s_dir / name for name in known_vars_names if (s_dir / name).is_file()]
        if available_codes and available_vars:
            reasons = []
            for code in available_codes:
                for vars_file in available_vars:
                    valid, reason = validate_firmware_pair(code, vars_file)
                    if valid:
                        return code.resolve(), vars_file.resolve(), f"found in {s_dir}; {reason}"
                    reasons.append(f"{code.name} + {vars_file.name}: {reason}")
            return None, None, f"INVALID FIRMWARE PAIR -- {'; '.join(reasons)}"

    return None, None, "OVMF firmware not found. Set MALRYNTH_OVMF_CODE and MALRYNTH_OVMF_VARS or place firmware in %LOCALAPPDATA%\\Malrynth\\firmware"
