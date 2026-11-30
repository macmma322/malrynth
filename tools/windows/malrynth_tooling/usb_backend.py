"""Bounded shared Linux/Windows physical USB safety architecture and candidate qualification.

SAFETY INVARIANT:
Real block-device writes are **structurally disabled** (`PHYSICAL_USB_QUALIFICATION_AUTHORIZED = False`).
This module performs **read-only** host candidate enumeration, multi-gate safety evaluation,
TOCTOU hot-swap detection, and privilege-boundary command modeling only. It never opens
`/dev/sd*`, `/dev/nvme*`, or `\\\\.\\PhysicalDrive*` for writing.
"""

from __future__ import annotations

import ctypes
import hashlib
import json
import os
import re
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path

from .usb import MIN_ESP_SIZE_MIB, validate_safe_image_path

# Hard maintainer lock: MUST remain False until physical USB backend qualification is completed
# and explicitly authorized by the project lead.
PHYSICAL_USB_QUALIFICATION_AUTHORIZED: bool = False

MIN_PHYSICAL_USB_BYTES: int = max(64, MIN_ESP_SIZE_MIB) * 1024 * 1024
MAX_PHYSICAL_USB_BYTES: int = 2 * 1024 * 1024 * 1024 * 1024  # 2 TiB safety ceiling

PROTECTED_LINUX_MOUNT_POINTS: frozenset[str] = frozenset(
    {
        "/",
        "/boot",
        "/boot/efi",
        "/efi",
        "/home",
        "/usr",
        "/var",
        "/opt",
        "/srv",
        "/media/Data",
        "[SWAP]",
    }
)

_INTERNAL_DEVICE_PREFIXES = (
    "nvme",
    "loop",
    "ram",
    "zram",
    "dm-",
    "md",
    "mmcblk",
    "vd",
    "xvd",
    "sr",
    "zd",
)


@dataclass(frozen=True)
class CandidateBlockDevice:
    """Sanitized read-only representation of a host whole-disk block device."""

    device_id: str
    os_path: str
    bus: str
    removable: bool
    is_system_disk: bool
    is_internal: bool
    mounted_paths: tuple[str, ...]
    size_bytes: int
    vendor: str
    model: str
    identity_fingerprint: str


@dataclass(frozen=True)
class SafetyDecision:
    """Result of evaluating all six physical-media safety gates on a candidate device."""

    device_id: str
    os_path: str
    eligible_hardware_candidate: bool
    write_permitted: bool
    failed_gates: tuple[str, ...]
    reasons: tuple[str, ...]
    expected_confirmation: str


def compute_device_fingerprint(
    *,
    device_id: str,
    os_path: str,
    bus: str,
    removable: bool,
    size_bytes: int,
    vendor: str,
    model: str,
    dev_numbers: str = "",
) -> str:
    """Compute a privacy-safe SHA-256 identity fingerprint without collecting serial numbers."""
    material = "|".join(
        [
            device_id.strip(),
            os_path.strip(),
            bus.strip().lower(),
            "1" if removable else "0",
            str(size_bytes),
            vendor.strip(),
            model.strip(),
            dev_numbers.strip(),
        ]
    )
    return hashlib.sha256(material.encode("utf-8")).hexdigest()


def expected_confirmation_phrase(device: CandidateBlockDevice) -> str:
    """Return the exact destructive confirmation token required for ``device``."""
    return f"ERASE {device.os_path} [{device.identity_fingerprint[:12]}]"


def verify_device_unchanged(
    before: CandidateBlockDevice,
    after: CandidateBlockDevice,
) -> bool:
    """Verify a re-read device descriptor matches the originally inspected device (anti-TOCTOU)."""
    return (
        before.identity_fingerprint == after.identity_fingerprint
        and before.device_id == after.device_id
        and before.os_path == after.os_path
        and before.bus == after.bus
        and before.removable == after.removable
        and before.is_system_disk == after.is_system_disk
        and before.is_internal == after.is_internal
        and before.size_bytes == after.size_bytes
        and before.vendor == after.vendor
        and before.model == after.model
    )


def _has_protected_mount(mounted_paths: tuple[str, ...], system_drive: str = "C:") -> list[str]:
    hits: list[str] = []
    sys_drive_norm = system_drive.rstrip("\\/").upper()
    for raw_mount in mounted_paths:
        cleaned = raw_mount.strip()
        if not cleaned:
            continue
        if cleaned in PROTECTED_LINUX_MOUNT_POINTS:
            hits.append(cleaned)
            continue
        if cleaned.startswith("/media/Data/") or cleaned.startswith("/boot/"):
            hits.append(cleaned)
            continue
        win_drive = cleaned.rstrip("\\/").upper()
        if win_drive in {sys_drive_norm, "C:"}:
            hits.append(cleaned)
    return hits


def evaluate_device_safety(
    device: CandidateBlockDevice,
    *,
    physical_qualification_authorized: bool = False,
    confirmation_token: str | None = None,
    reread_device: CandidateBlockDevice | None = None,
    min_bytes: int = MIN_PHYSICAL_USB_BYTES,
    max_bytes: int = MAX_PHYSICAL_USB_BYTES,
    system_drive: str | None = None,
) -> SafetyDecision:
    """Evaluate the 6-layer physical USB safety architecture against ``device``."""
    failed_gates: list[str] = []
    reasons: list[str] = []
    active_sys_drive = system_drive or os.environ.get("SystemDrive", "C:")

    # Gate 1: System / root / boot / ESP / workspace / swap disk exclusion
    protected_hits = _has_protected_mount(device.mounted_paths, system_drive=active_sys_drive)
    if device.is_system_disk or protected_hits:
        failed_gates.append("system_disk_exclusion")
        if protected_hits:
            reasons.append(
                f"Device backs protected system/workspace mount(s): {', '.join(protected_hits)}"
            )
        else:
            reasons.append("Device is flagged as a system/boot disk")

    # Gate 2: Removable USB transport requirement
    short_id = device.device_id.lower()
    is_virtual_or_internal_prefix = any(
        short_id.startswith(prefix) for prefix in _INTERNAL_DEVICE_PREFIXES
    )
    if (
        device.is_internal
        or device.bus.lower() != "usb"
        or not device.removable
        or is_virtual_or_internal_prefix
    ):
        failed_gates.append("usb_removable_transport")
        reasons.append(
            f"Requires external removable USB disk (observed bus={device.bus!r}, "
            f"removable={device.removable}, internal={device.is_internal})"
        )

    # Gate 3: Minimum / maximum capacity bounds
    if device.size_bytes < min_bytes or device.size_bytes > max_bytes:
        failed_gates.append("capacity_bounds")
        reasons.append(
            f"Device capacity {device.size_bytes} bytes outside allowed range "
            f"[{min_bytes}, {max_bytes}]"
        )

    eligible_hardware = len(failed_gates) == 0

    # Gate 4: Device identity re-verification (anti-hot-swap / TOCTOU)
    if reread_device is not None:
        if not verify_device_unchanged(device, reread_device):
            failed_gates.append("toctou_identity_recheck")
            reasons.append(
                "Device identity fingerprint changed between inspection and confirmation (TOCTOU abort)"
            )
    elif physical_qualification_authorized:
        failed_gates.append("toctou_identity_recheck")
        reasons.append("Fresh re-read device descriptor is mandatory before physical write")

    # Gate 5: Explicit destructive confirmation token matching target identity
    expected_phrase = expected_confirmation_phrase(device)
    if confirmation_token != expected_phrase:
        failed_gates.append("explicit_confirmation_phrase")
        reasons.append("Destructive confirmation phrase not supplied or does not match target")

    # Gate 6: Hard maintainer physical-write qualification lock
    if not (PHYSICAL_USB_QUALIFICATION_AUTHORIZED and physical_qualification_authorized):
        failed_gates.append("physical_qualification_lock")
        reasons.append(
            "Physical USB writes are structurally locked "
            "(PHYSICAL_USB_QUALIFICATION_AUTHORIZED=False) pending hardware qualification"
        )

    return SafetyDecision(
        device_id=device.device_id,
        os_path=device.os_path,
        eligible_hardware_candidate=eligible_hardware,
        write_permitted=(len(failed_gates) == 0),
        failed_gates=tuple(failed_gates),
        reasons=tuple(reasons),
        expected_confirmation=expected_phrase,
    )


def execute_physical_usb_write(
    device: CandidateBlockDevice,
    image_path: Path,
    *,
    reread_device: CandidateBlockDevice | None = None,
    confirmation_token: str | None = None,
    physical_qualification_authorized: bool = False,
) -> None:
    """Refuse physical block-device writes unless every gate and the maintainer lock are cleared."""
    validate_safe_image_path(image_path)
    decision = evaluate_device_safety(
        device,
        physical_qualification_authorized=physical_qualification_authorized,
        confirmation_token=confirmation_token,
        reread_device=reread_device,
    )
    if not PHYSICAL_USB_QUALIFICATION_AUTHORIZED or not decision.write_permitted:
        joined = "; ".join(decision.reasons)
        raise PermissionError(
            f"Refusing physical write to {device.os_path} (failed gates: "
            f"{', '.join(decision.failed_gates)}): {joined}"
        )
    raise PermissionError("Physical USB backend execution remains disabled in this build")


# ---------------------------------------------------------------------------
# Read-only Linux sysfs / mountinfo / swaps discovery
# ---------------------------------------------------------------------------


def _read_text(path: Path) -> str | None:
    try:
        return path.read_text(encoding="utf-8", errors="replace").strip()
    except OSError:
        return None


def _unescape_mount_field(raw: str) -> str:
    return (
        raw.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
    )


def _parse_linux_mounts_and_swaps(
    mountinfo_path: Path,
    mounts_fallback_path: Path,
    swaps_path: Path,
) -> dict[str, set[str]]:
    """Map `/dev/<node>` names (both partitions and whole disks) to mounted paths / `[SWAP]`."""
    dev_mounts: dict[str, set[str]] = {}
    mountinfo_text = _read_text(mountinfo_path)
    if mountinfo_text:
        for line in mountinfo_text.splitlines():
            parts = line.split(" - ", 1)
            if len(parts) != 2:
                continue
            lhs = parts[0].split()
            rhs = parts[1].split()
            if len(lhs) < 5 or len(rhs) < 2:
                continue
            mount_point = _unescape_mount_field(lhs[4])
            mount_source = _unescape_mount_field(rhs[1])
            if mount_source.startswith("/dev/"):
                node = mount_source.removeprefix("/dev/")
                dev_mounts.setdefault(node, set()).add(mount_point)
    else:
        mounts_text = _read_text(mounts_fallback_path) or ""
        for line in mounts_text.splitlines():
            cols = line.split()
            if len(cols) >= 2 and cols[0].startswith("/dev/"):
                node = cols[0].removeprefix("/dev/")
                dev_mounts.setdefault(node, set()).add(_unescape_mount_field(cols[1]))

    swaps_text = _read_text(swaps_path) or ""
    for idx, line in enumerate(swaps_text.splitlines()):
        if idx == 0 and line.startswith("Filename"):
            continue
        cols = line.split()
        if cols and cols[0].startswith("/dev/"):
            node = cols[0].removeprefix("/dev/")
            dev_mounts.setdefault(node, set()).add("[SWAP]")

    return dev_mounts


def _classify_linux_bus(block_name: str, sysfs_link_target: str) -> str:
    low_link = sysfs_link_target.lower()
    low_name = block_name.lower()
    if "/usb" in low_link:
        return "usb"
    if "/nvme" in low_link or low_name.startswith("nvme"):
        return "nvme"
    if "/ata" in low_link or "/sata" in low_link:
        return "sata"
    if "/virtio" in low_link or low_name.startswith("vd"):
        return "virtio"
    if "/mmc" in low_link or low_name.startswith("mmcblk"):
        return "mmc"
    if "/virtual/" in low_link or low_name.startswith(("loop", "ram", "zram", "dm-", "md")):
        return "virtual"
    if "/scsi" in low_link:
        return "scsi"
    return "unknown"


def discover_linux_block_devices(
    *,
    sys_block_root: Path = Path("/sys/class/block"),
    mountinfo_path: Path = Path("/proc/self/mountinfo"),
    mounts_fallback_path: Path = Path("/proc/mounts"),
    swaps_path: Path = Path("/proc/swaps"),
) -> list[CandidateBlockDevice]:
    """Enumerate whole-disk block devices on Linux using read-only sysfs and procfs files."""
    if not sys_block_root.is_dir():
        return []

    dev_mounts = _parse_linux_mounts_and_swaps(mountinfo_path, mounts_fallback_path, swaps_path)
    candidates: list[CandidateBlockDevice] = []

    try:
        entries = sorted(sys_block_root.iterdir(), key=lambda p: p.name)
    except OSError:
        return []

    for entry in entries:
        name = entry.name
        # Skip partition nodes (`partition` file exists inside partition sysfs dirs)
        if (entry / "partition").is_file():
            continue

        try:
            link_target = os.readlink(entry)
        except OSError:
            link_target = str(entry)

        bus = _classify_linux_bus(name, link_target)
        removable = (_read_text(entry / "removable") == "1")
        size_raw = _read_text(entry / "size")
        try:
            size_bytes = int(size_raw) * 512 if size_raw is not None else 0
        except ValueError:
            size_bytes = 0

        vendor = _read_text(entry / "device" / "vendor") or ""
        model = _read_text(entry / "device" / "model") or ""
        dev_numbers = _read_text(entry / "dev") or ""

        # Collect mounts on the whole disk AND all child partitions (`entry/<part>/partition`).
        mounts: set[str] = set(dev_mounts.get(name, set()))
        try:
            for sub in entry.iterdir():
                if sub.is_dir() and (sub / "partition").is_file():
                    mounts.update(dev_mounts.get(sub.name, set()))
        except OSError:
            pass
        # Fallback prefix match for simulated trees without child partition subdirs.
        for dev_node, node_mounts in dev_mounts.items():
            if dev_node != name and dev_node.startswith(name):
                suffix = dev_node[len(name) :]
                if suffix.isdigit() or (suffix.startswith("p") and suffix[1:].isdigit()):
                    mounts.update(node_mounts)

        sorted_mounts = tuple(sorted(mounts))
        protected = _has_protected_mount(sorted_mounts)
        is_system = len(protected) > 0
        is_internal = (not removable) or bus in {"nvme", "sata", "virtual", "mmc", "virtio"}
        os_path = f"/dev/{name}"
        fingerprint = compute_device_fingerprint(
            device_id=name,
            os_path=os_path,
            bus=bus,
            removable=removable,
            size_bytes=size_bytes,
            vendor=vendor,
            model=model,
            dev_numbers=dev_numbers,
        )
        candidates.append(
            CandidateBlockDevice(
                device_id=name,
                os_path=os_path,
                bus=bus,
                removable=removable,
                is_system_disk=is_system,
                is_internal=is_internal,
                mounted_paths=sorted_mounts,
                size_bytes=size_bytes,
                vendor=vendor,
                model=model,
                identity_fingerprint=fingerprint,
            )
        )

    return candidates


# ---------------------------------------------------------------------------
# Read-only Windows CIM / Win32 logical-drive discovery
# ---------------------------------------------------------------------------


def parse_windows_cim_disks(
    records: list[dict[str, object]],
    *,
    system_drive: str = "C:",
) -> list[CandidateBlockDevice]:
    """Convert sanitized Windows CIM/Storage disk records into ``CandidateBlockDevice`` items."""
    sys_norm = system_drive.rstrip("\\/").upper()
    results: list[CandidateBlockDevice] = []

    for rec in records:
        disk_num = rec.get("Number", rec.get("Index", 0))
        device_id = f"PhysicalDrive{disk_num}"
        os_path = str(rec.get("DeviceId") or rec.get("DeviceID") or f"\\\\.\\{device_id}")
        raw_bus = str(rec.get("BusType") or rec.get("InterfaceType") or "unknown").strip().lower()
        if raw_bus in {"usb", "7"}:
            bus = "usb"
        elif raw_bus in {"nvme", "17"}:
            bus = "nvme"
        elif raw_bus in {"sata", "ata", "3", "11"}:
            bus = "sata"
        elif raw_bus in {"scsi", "1", "sas", "10"}:
            bus = "scsi"
        else:
            bus = raw_bus or "unknown"

        media_type = str(rec.get("MediaType") or "").lower()
        removable = bool(rec.get("IsRemovable", False) or "removable" in media_type)
        raw_mounts = rec.get("DriveLetters") or rec.get("MountedPaths") or []
        mounts_list: list[str] = []
        if isinstance(raw_mounts, list):
            for item in raw_mounts:
                letter = str(item).strip()
                if letter:
                    if len(letter) == 1 and letter.isalpha():
                        letter = f"{letter.upper()}:\\"
                    mounts_list.append(letter)
        sorted_mounts = tuple(sorted(set(mounts_list)))

        has_sys_drive = any(m.rstrip("\\/").upper() == sys_norm for m in sorted_mounts)
        is_system = bool(
            rec.get("IsSystem", False)
            or rec.get("IsBoot", False)
            or has_sys_drive
            or str(disk_num) == "0"
            and has_sys_drive
        )
        is_internal = (not removable) or bus in {"nvme", "sata", "scsi", "raid", "virtual"}
        try:
            size_bytes = int(rec.get("Size") or 0)
        except (TypeError, ValueError):
            size_bytes = 0
        vendor = str(rec.get("Manufacturer") or rec.get("Vendor") or "").strip()
        model = str(rec.get("Model") or rec.get("FriendlyName") or "").strip()

        fingerprint = compute_device_fingerprint(
            device_id=device_id,
            os_path=os_path,
            bus=bus,
            removable=removable,
            size_bytes=size_bytes,
            vendor=vendor,
            model=model,
            dev_numbers=str(disk_num),
        )
        results.append(
            CandidateBlockDevice(
                device_id=device_id,
                os_path=os_path,
                bus=bus,
                removable=removable,
                is_system_disk=is_system,
                is_internal=is_internal,
                mounted_paths=sorted_mounts,
                size_bytes=size_bytes,
                vendor=vendor,
                model=model,
                identity_fingerprint=fingerprint,
            )
        )

    return sorted(results, key=lambda d: d.device_id)


def discover_windows_block_devices() -> list[CandidateBlockDevice]:
    """Read-only Windows disk enumeration using PowerShell `Get-Disk` JSON or Win32 fallback."""
    if sys.platform != "win32":
        return []

    ps_script = (
        "Get-Disk | Select-Object Number,FriendlyName,Manufacturer,Model,Size,"
        "BusType,IsSystem,IsBoot,@{Name='IsRemovable';Expression={$_.BusType -eq 'USB'}},"
        "@{Name='DriveLetters';Expression={(Get-Partition -DiskNumber $_.Number "
        "-ErrorAction SilentlyContinue | Where-Object DriveLetter | "
        "ForEach-Object { $_.DriveLetter + ':\\' })}} | ConvertTo-Json -Compress"
    )
    try:
        res = subprocess.run(
            ["powershell", "-NoProfile", "-NonInteractive", "-Command", ps_script],
            capture_output=True,
            text=True,
            timeout=6.0,
            check=False,
        )
        if res.returncode == 0 and res.stdout.strip():
            parsed = json.loads(res.stdout)
            records = parsed if isinstance(parsed, list) else [parsed]
            return parse_windows_cim_disks(
                records, system_drive=os.environ.get("SystemDrive", "C:")
            )
    except (OSError, subprocess.SubprocessError, json.JSONDecodeError):
        pass

    # Fallback: read-only logical drive classification via GetLogicalDriveStringsW / GetDriveTypeW
    fallback_records: list[dict[str, object]] = []
    try:
        buf_len = ctypes.windll.kernel32.GetLogicalDriveStringsW(0, None)
        if buf_len > 0:
            buf = ctypes.create_unicode_buffer(buf_len)
            written = ctypes.windll.kernel32.GetLogicalDriveStringsW(buf_len, buf)
            roots = [item for item in buf[:written].split("\x00") if item]
            sys_drive = os.environ.get("SystemDrive", "C:").rstrip("\\/").upper()
            for idx, root in enumerate(sorted(roots)):
                dtype = int(ctypes.windll.kernel32.GetDriveTypeW(root))
                is_rem = dtype == 2
                fallback_records.append(
                    {
                        "Number": idx,
                        "DeviceID": root,
                        "BusType": "USB" if is_rem else "SATA",
                        "IsRemovable": is_rem,
                        "IsSystem": root.rstrip("\\/").upper() == sys_drive,
                        "IsBoot": root.rstrip("\\/").upper() == sys_drive,
                        "DriveLetters": [root],
                        "Size": 0,
                        "Model": "Win32 Logical Volume",
                    }
                )
    except (AttributeError, OSError):
        return []
    return parse_windows_cim_disks(
        fallback_records, system_drive=os.environ.get("SystemDrive", "C:")
    )


def discover_host_block_devices() -> list[CandidateBlockDevice]:
    """Read-only host block-device enumeration for the active OS."""
    if sys.platform == "linux":
        return discover_linux_block_devices()
    if sys.platform == "win32":
        return discover_windows_block_devices()
    return []


# ---------------------------------------------------------------------------
# Privilege boundary & helper modeling (non-executing specification)
# ---------------------------------------------------------------------------


def plan_privilege_elevation_workflow(
    device: CandidateBlockDevice,
    image_path: Path,
    *,
    platform_name: str | None = None,
) -> dict[str, object]:
    """Model the OS-native privilege boundary for future physical qualification.

    Never executes elevated commands; always sets ``executable: False`` while
    ``PHYSICAL_USB_QUALIFICATION_AUTHORIZED`` is ``False``.
    """
    safe_img = validate_safe_image_path(image_path)
    decision = evaluate_device_safety(device)
    plat = platform_name or sys.platform

    if plat.startswith("linux"):
        unmount_steps = [
            ["udisksctl", "unmount", "--no-user-interaction", "-b", device.os_path]
        ]
        return {
            "platform": "linux",
            "executable": False,
            "blocked_by": "PHYSICAL_USB_QUALIFICATION_AUTHORIZED=False",
            "privilege_mechanism": "UDisks2 D-Bus OpenDevice / Polkit pkexec helper",
            "unmount_commands_planned": unmount_steps if device.mounted_paths else [],
            "write_helper_planned": [
                "pkexec",
                "malrynth-usb-write-helper",
                "--target",
                device.os_path,
                "--expected-fingerprint",
                device.identity_fingerprint,
                "--image",
                str(safe_img),
                "--verify-readback",
            ],
            "safety_decision": {
                "eligible_hardware_candidate": decision.eligible_hardware_candidate,
                "write_permitted": decision.write_permitted,
                "failed_gates": list(decision.failed_gates),
            },
        }

    if plat in {"win32", "windows"}:
        if not re.fullmatch(r"\\\\\.\\PhysicalDrive\d+", device.os_path):
            target_desc = device.os_path
        else:
            target_desc = device.os_path
        return {
            "platform": "win32",
            "executable": False,
            "blocked_by": "PHYSICAL_USB_QUALIFICATION_AUTHORIZED=False",
            "privilege_mechanism": (
                "UAC-elevated helper via ShellExecuteExW('runas') using Win32 "
                "FSCTL_LOCK_VOLUME + FSCTL_DISMOUNT_VOLUME + CreateFileW raw sector write "
                "(avoids unverified DiskPart scripting)"
            ),
            "target_device": target_desc,
            "expected_fingerprint": device.identity_fingerprint,
            "image": str(safe_img),
            "post_write_verification": "full SHA-256 read-back + primary/backup GPT check",
            "safety_decision": {
                "eligible_hardware_candidate": decision.eligible_hardware_candidate,
                "write_permitted": decision.write_permitted,
                "failed_gates": list(decision.failed_gates),
            },
        }

    return {
        "platform": plat,
        "executable": False,
        "blocked_by": "unsupported_host_platform",
    }
