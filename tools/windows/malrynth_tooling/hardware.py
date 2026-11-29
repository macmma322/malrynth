"""Read-only host inventory and a conservative compatibility profile."""

from __future__ import annotations

import ctypes
import os
import platform
import sys
from pathlib import Path

M1A_MIN_MEMORY_BYTES = 512 * 1024 * 1024


def _read_text(path: Path) -> str | None:
    try:
        return path.read_text(encoding="utf-8", errors="replace").strip()
    except OSError:
        return None


def _windows_memory_bytes() -> int | None:
    if sys.platform != "win32":
        return None

    class MemoryStatusEx(ctypes.Structure):
        _fields_ = [
            ("dwLength", ctypes.c_uint32),
            ("dwMemoryLoad", ctypes.c_uint32),
            ("ullTotalPhys", ctypes.c_uint64),
            ("ullAvailPhys", ctypes.c_uint64),
            ("ullTotalPageFile", ctypes.c_uint64),
            ("ullAvailPageFile", ctypes.c_uint64),
            ("ullTotalVirtual", ctypes.c_uint64),
            ("ullAvailVirtual", ctypes.c_uint64),
            ("ullAvailExtendedVirtual", ctypes.c_uint64),
        ]

    try:
        status = MemoryStatusEx()
        status.dwLength = ctypes.sizeof(MemoryStatusEx)
        if ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(status)):
            return int(status.ullTotalPhys)
    except (AttributeError, OSError):
        return None
    return None


def _linux_memory_bytes() -> int | None:
    if sys.platform != "linux":
        return None
    content = _read_text(Path("/proc/meminfo"))
    if not content:
        return None
    for line in content.splitlines():
        if line.startswith("MemTotal:"):
            try:
                return int(line.split()[1]) * 1024
            except (ValueError, IndexError):
                return None
    return None


def _host_memory_bytes() -> int | None:
    if sys.platform == "linux":
        return _linux_memory_bytes()
    if sys.platform == "win32":
        return _windows_memory_bytes()
    return None


def _firmware_mode() -> str:
    if sys.platform == "linux":
        return "uefi" if Path("/sys/firmware/efi").is_dir() else "unknown"
    if sys.platform == "win32":
        try:
            firmware_type = ctypes.c_uint32(0)
            if ctypes.windll.kernel32.GetFirmwareType(ctypes.byref(firmware_type)):
                if firmware_type.value == 2:
                    return "uefi"
                if firmware_type.value == 1:
                    return "bios"
        except (AttributeError, OSError):
            return "unknown"
    return "unknown"


def _dmi_summary() -> dict[str, str | None]:
    if sys.platform != "linux":
        return {"sys_vendor": None, "product_name": None, "bios_version": None}
    base = Path("/sys/class/dmi/id")
    return {
        "sys_vendor": _read_text(base / "sys_vendor"),
        "product_name": _read_text(base / "product_name"),
        "bios_version": _read_text(base / "bios_version"),
    }


def _virtualization_summary() -> dict[str, object]:
    if sys.platform != "linux":
        return {"kvm_available": None, "cpu_vmx": None, "cpu_svm": None}
    cpuinfo = _read_text(Path("/proc/cpuinfo")) or ""
    flags: set[str] = set()
    for line in cpuinfo.splitlines():
        if line.startswith("flags"):
            _, _, rhs = line.partition(":")
            flags.update(rhs.split())
            break
    return {
        "kvm_available": Path("/dev/kvm").exists(),
        "cpu_vmx": "vmx" in flags if flags else None,
        "cpu_svm": "svm" in flags if flags else None,
    }


def _windows_block_inventory() -> tuple[list[str], list[dict[str, object]]]:
    drive_type_names = {
        0: "unknown",
        1: "no-root",
        2: "removable",
        3: "fixed",
        4: "remote",
        5: "cdrom",
        6: "ramdisk",
    }
    try:
        buf_len = ctypes.windll.kernel32.GetLogicalDriveStringsW(0, None)
        if buf_len <= 0:
            return [], []
        buf = ctypes.create_unicode_buffer(buf_len)
        written = ctypes.windll.kernel32.GetLogicalDriveStringsW(buf_len, buf)
        if written <= 0:
            return [], []
        roots = [item for item in buf[:written].split("\x00") if item]
    except (AttributeError, OSError):
        return [], []

    names: list[str] = []
    details: list[dict[str, object]] = []
    for root in sorted(roots):
        names.append(root)
        try:
            kind_id = int(ctypes.windll.kernel32.GetDriveTypeW(root))
        except (AttributeError, OSError):
            kind_id = 0
        details.append({"name": root, "drive_type": drive_type_names.get(kind_id, "unknown")})
    return names, details


def _linux_block_details(block_names: list[str]) -> list[dict[str, object]]:
    details: list[dict[str, object]] = []
    for name in block_names:
        if name.startswith("loop") or name.startswith("ram"):
            continue
        sys_dir = Path("/sys/class/block") / name
        removable_raw = _read_text(sys_dir / "removable")
        size_raw = _read_text(sys_dir / "size")
        model = _read_text(sys_dir / "device" / "model")
        vendor = _read_text(sys_dir / "device" / "vendor")
        try:
            size_bytes = int(size_raw) * 512 if size_raw is not None else None
        except ValueError:
            size_bytes = None
        details.append(
            {
                "name": name,
                "removable": removable_raw == "1" if removable_raw is not None else None,
                "size_bytes": size_bytes,
                "vendor": vendor,
                "model": model,
            }
        )
    return details


def _host_devices() -> dict[str, object]:
    if sys.platform == "win32":
        block_names, block_details = _windows_block_inventory()
        return {"block": block_names, "block_details": block_details, "network": []}
    if sys.platform != "linux":
        return {"block": [], "block_details": [], "network": []}

    def names(path: str) -> list[str]:
        try:
            return sorted(item.name for item in Path(path).iterdir())
        except OSError:
            return []

    block_names = names("/sys/class/block")
    return {
        "block": block_names,
        "block_details": _linux_block_details(block_names),
        "network": names("/sys/class/net"),
    }


def inspect_hardware() -> dict[str, object]:
    """Return a read-only, host-local inventory without opening devices."""
    machine = platform.machine()
    return {
        "platform": sys.platform,
        "system": platform.system(),
        "release": platform.release(),
        "machine": machine,
        "cpu_count": os.cpu_count(),
        "memory_bytes": _host_memory_bytes(),
        "firmware": _firmware_mode(),
        "dmi": _dmi_summary(),
        "virtualization": _virtualization_summary(),
        "devices": _host_devices(),
    }


def compatibility_profile(inventory: dict[str, object]) -> dict[str, object]:
    """Classify host facts without promising hardware support."""
    machine = str(inventory.get("machine", ""))
    memory_raw = inventory.get("memory_bytes")
    if isinstance(memory_raw, int):
        memory_sufficient: bool | str = memory_raw >= M1A_MIN_MEMORY_BYTES
    else:
        memory_sufficient = "unknown"

    notes = ["Inventory is read-only and does not certify hardware."]
    if memory_sufficient is False:
        notes.append("Observed host RAM is below the 512 MiB M1A validation baseline.")

    return {
        "status": "reference-only",
        "architecture_supported": machine in {"x86_64", "AMD64"},
        "uefi_required": True,
        "host_firmware": str(inventory.get("firmware", "unknown")),
        "memory_sufficient_m1a": memory_sufficient,
        "physical_driver_certification": "not evaluated",
        "notes": notes,
    }
