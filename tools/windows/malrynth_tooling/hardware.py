"""Read-only host inventory and a conservative compatibility profile."""

from __future__ import annotations

import os
import platform
import sys
from pathlib import Path


def _linux_memory_bytes() -> int | None:
    if sys.platform != "linux":
        return None
    try:
        for line in Path("/proc/meminfo").read_text(encoding="utf-8").splitlines():
            if line.startswith("MemTotal:"):
                return int(line.split()[1]) * 1024
    except (OSError, ValueError, IndexError):
        return None
    return None


def _linux_devices() -> dict[str, list[str]]:
    if sys.platform != "linux":
        return {"block": [], "network": []}
    def names(path: str) -> list[str]:
        try:
            return sorted(item.name for item in Path(path).iterdir())
        except OSError:
            return []
    return {"block": names("/sys/class/block"), "network": names("/sys/class/net")}


def inspect_hardware() -> dict[str, object]:
    """Return a read-only, host-local inventory without opening devices."""
    machine = platform.machine()
    return {
        "platform": sys.platform,
        "system": platform.system(),
        "release": platform.release(),
        "machine": machine,
        "cpu_count": os.cpu_count(),
        "memory_bytes": _linux_memory_bytes(),
        "devices": _linux_devices(),
    }


def compatibility_profile(inventory: dict[str, object]) -> dict[str, object]:
    """Classify host facts without promising hardware support."""
    machine = str(inventory.get("machine", ""))
    return {
        "status": "reference-only",
        "architecture_supported": machine in {"x86_64", "AMD64"},
        "uefi_required": True,
        "physical_driver_certification": "not evaluated",
        "notes": ["Inventory is read-only and does not certify hardware."],
    }
