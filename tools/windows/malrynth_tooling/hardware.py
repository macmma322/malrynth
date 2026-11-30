"""Read-only, privacy-sanitized host hardware inspector v2 and compatibility profiler.

PRIVACY & SECURITY INVARIANTS (`docs/security/SECRETS-POLICY.md`, Constitution §13):
- Strictly read-only: never opens block/character device nodes for I/O or mutates firmware/OS state.
- Strictly sanitized: never reads or emits DMI serials (`product_serial`, `board_serial`,
  `chassis_serial`), `product_uuid`, disk serials/WWIDs, USB `serial` descriptors, network MAC
  addresses (`/sys/class/net/*/address`), Wi-Fi SSIDs, hostnames, usernames, or personal home paths.
- Honesty (Constitution §22): explicitly separates hardware detected on the host OS and drivers
  bound by the host OS (Linux/Windows) from Malrynth's actual M1C boot compatibility and native
  driver state (`early-gop-mmio-only`, `planned-m4-userspace`, `none`).
"""

from __future__ import annotations

import ctypes
import os
import platform
import re
import sys
from dataclasses import dataclass
from pathlib import Path

HARDWARE_SCHEMA_VERSION = "1.0.0"
M1A_MIN_MEMORY_BYTES = 512 * 1024 * 1024

TRACKED_CPU_FEATURES: tuple[str, ...] = (
    "nx",
    "lm",
    "apic",
    "x2apic",
    "tsc",
    "constant_tsc",
    "nonstop_tsc",
    "tsc_deadline_timer",
    "vmx",
    "svm",
)

EXCLUDED_PRIVATE_IDENTIFIERS: tuple[str, ...] = (
    "product_serial",
    "product_uuid",
    "board_serial",
    "chassis_serial",
    "disk_serial",
    "usb_serial",
    "mac_address",
    "wifi_ssid",
    "hostname",
    "username",
    "home_path",
)

_FORBIDDEN_KEYS: frozenset[str] = frozenset(
    {
        "serial",
        "serial_number",
        "product_serial",
        "board_serial",
        "chassis_serial",
        "disk_serial",
        "usb_serial",
        "product_uuid",
        "uuid",
        "mac",
        "mac_address",
        "hwaddr",
        "ssid",
        "bssid",
        "hostname",
        "username",
        "home_path",
    }
)

_MAC_ADDR_RE = re.compile(r"\b(?:[0-9a-fA-F]{2}:){5}[0-9a-fA-F]{2}\b")
_UUID_RE = re.compile(
    r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b"
)
_PERSONAL_PATH_RE = re.compile(r"(?:/home/[A-Za-z0-9._-]+|[A-Za-z]:[/\\]Users[/\\][A-Za-z0-9._-]+)")
_ADDR_SIZES_RE = re.compile(r"(\d+)\s+bits\s+physical,\s*(\d+)\s+bits\s+virtual")


@dataclass(frozen=True)
class LinuxProbeRoots:
    """Injectable Linux procfs/sysfs root paths for hermetic unit testing."""

    meminfo: Path = Path("/proc/meminfo")
    cpuinfo: Path = Path("/proc/cpuinfo")
    sys_cpu: Path = Path("/sys/devices/system/cpu")
    efi_dir: Path = Path("/sys/firmware/efi")
    dmi_dir: Path = Path("/sys/class/dmi/id")
    pci_dir: Path = Path("/sys/bus/pci/devices")
    usb_dir: Path = Path("/sys/bus/usb/devices")
    iommu_class_dir: Path = Path("/sys/class/iommu")
    iommu_groups_dir: Path = Path("/sys/kernel/iommu_groups")
    block_dir: Path = Path("/sys/class/block")
    net_dir: Path = Path("/sys/class/net")
    dev_kvm: Path = Path("/dev/kvm")


DEFAULT_LINUX_ROOTS = LinuxProbeRoots()


def _read_text(path: Path) -> str | None:
    try:
        return path.read_text(encoding="utf-8", errors="replace").strip()
    except OSError:
        return None


def assert_inventory_privacy_clean(payload: object, _trail: str = "root") -> None:
    """Verify recursively that no serials, UUIDs, MAC addresses, or personal paths exist."""
    if isinstance(payload, dict):
        for raw_k, val in payload.items():
            key_str = str(raw_k)
            if key_str.lower() in _FORBIDDEN_KEYS:
                raise ValueError(f"privacy violation: forbidden key {key_str!r} at {_trail}")
            # Skip checking our own constant documentation list of excluded identifier names.
            if key_str == "excluded_identifiers":
                continue
            assert_inventory_privacy_clean(val, f"{_trail}.{key_str}")
    elif isinstance(payload, (list, tuple)):
        for idx, item in enumerate(payload):
            assert_inventory_privacy_clean(item, f"{_trail}[{idx}]")
    elif isinstance(payload, str):
        if _MAC_ADDR_RE.search(payload):
            raise ValueError(f"privacy violation: MAC address pattern detected at {_trail}")
        if _UUID_RE.search(payload):
            raise ValueError(f"privacy violation: UUID pattern detected at {_trail}")
        if _PERSONAL_PATH_RE.search(payload):
            raise ValueError(f"privacy violation: personal user path detected at {_trail}")


def _windows_memory_bytes() -> int | None:
    if sys.platform != "win32" or not hasattr(ctypes, "windll"):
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


def _linux_memory_bytes(roots: LinuxProbeRoots = DEFAULT_LINUX_ROOTS) -> int | None:
    if sys.platform != "linux" and roots == DEFAULT_LINUX_ROOTS:
        return None
    content = _read_text(roots.meminfo)
    if not content:
        return None
    for line in content.splitlines():
        if line.startswith("MemTotal:"):
            try:
                return int(line.split()[1]) * 1024
            except (ValueError, IndexError):
                return None
    return None


def _host_memory_bytes(roots: LinuxProbeRoots = DEFAULT_LINUX_ROOTS) -> int | None:
    if roots != DEFAULT_LINUX_ROOTS or sys.platform == "linux":
        return _linux_memory_bytes(roots)
    if sys.platform == "win32":
        return _windows_memory_bytes()
    return None


def _firmware_mode(roots: LinuxProbeRoots = DEFAULT_LINUX_ROOTS) -> str:
    if roots != DEFAULT_LINUX_ROOTS or sys.platform == "linux":
        return "uefi" if roots.efi_dir.is_dir() else "unknown"
    if sys.platform == "win32" and hasattr(ctypes, "windll"):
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


def _linux_secure_boot_state(efi_dir: Path) -> str:
    efivars = efi_dir / "efivars"
    if not efivars.is_dir():
        return "unknown"
    try:
        matches = sorted(efivars.glob("SecureBoot-*"))
    except OSError:
        return "unknown"
    for var_path in matches:
        try:
            raw = var_path.read_bytes()
        except OSError:
            continue
        # efivarfs format: 4-byte uint32 attributes followed by 1-byte boolean payload.
        if len(raw) >= 5:
            val = raw[4]
            if val == 1:
                return "enabled"
            if val == 0:
                return "disabled"
    return "unknown"


def _windows_secure_boot_state() -> str:
    if sys.platform != "win32":
        return "unknown"
    try:
        import winreg  # type: ignore[import-not-found]

        with winreg.OpenKey(
            winreg.HKEY_LOCAL_MACHINE,
            r"SYSTEM\CurrentControlSet\Control\SecureBoot\State",
        ) as key:
            val, _ = winreg.QueryValueEx(key, "UEFISecureBootEnabled")
            if int(val) == 1:
                return "enabled"
            if int(val) == 0:
                return "disabled"
    except Exception:
        return "unknown"
    return "unknown"


def _dmi_summary(roots: LinuxProbeRoots = DEFAULT_LINUX_ROOTS) -> dict[str, str | None]:
    """Read strictly non-identifying vendor/model/BIOS version strings (never serials/UUIDs)."""
    if roots == DEFAULT_LINUX_ROOTS and sys.platform != "linux":
        return {
            "sys_vendor": None,
            "product_name": None,
            "board_vendor": None,
            "board_name": None,
            "bios_vendor": None,
            "bios_version": None,
        }
    base = roots.dmi_dir
    return {
        "sys_vendor": _read_text(base / "sys_vendor"),
        "product_name": _read_text(base / "product_name"),
        "board_vendor": _read_text(base / "board_vendor"),
        "board_name": _read_text(base / "board_name"),
        "bios_vendor": _read_text(base / "bios_vendor"),
        "bios_version": _read_text(base / "bios_version"),
    }


def _firmware_uefi_details(
    fw_mode: str,
    dmi: dict[str, str | None],
    roots: LinuxProbeRoots = DEFAULT_LINUX_ROOTS,
) -> dict[str, object]:
    uefi_bitness: int | None = None
    secure_boot = "unknown"

    if roots != DEFAULT_LINUX_ROOTS or sys.platform == "linux":
        if fw_mode == "uefi":
            fw_bits_raw = _read_text(roots.efi_dir / "fw_platform_size")
            if fw_bits_raw in {"32", "64"}:
                uefi_bitness = int(fw_bits_raw)
            secure_boot = _linux_secure_boot_state(roots.efi_dir)
    elif sys.platform == "win32":
        if fw_mode == "uefi":
            uefi_bitness = 64 if platform.machine() in {"AMD64", "x86_64"} else None
            secure_boot = _windows_secure_boot_state()

    return {
        "mode": fw_mode,
        "uefi_bitness": uefi_bitness,
        "secure_boot": secure_boot,
        "dmi": dict(dmi),
    }


def _parse_linux_cpu(roots: LinuxProbeRoots = DEFAULT_LINUX_ROOTS) -> dict[str, object]:
    cpuinfo = _read_text(roots.cpuinfo) or ""
    vendor_id: str | None = None
    model_name: str | None = None
    family: int | None = None
    model: int | None = None
    stepping: int | None = None
    max_phys_bits: int | None = None
    max_virt_bits: int | None = None
    flags: set[str] = set()

    logical_processors = 0
    core_pairs: set[tuple[str, str]] = set()
    socket_ids: set[str] = set()
    cur_phys_id: str | None = None
    cur_core_id: str | None = None

    def flush_proc() -> None:
        nonlocal cur_phys_id, cur_core_id
        if cur_phys_id is not None and cur_core_id is not None:
            core_pairs.add((cur_phys_id, cur_core_id))
        if cur_phys_id is not None:
            socket_ids.add(cur_phys_id)
        cur_phys_id = None
        cur_core_id = None

    for line in cpuinfo.splitlines():
        if not line.strip():
            flush_proc()
            continue
        key_raw, sep, rhs_raw = line.partition(":")
        if not sep:
            continue
        key = key_raw.strip().lower()
        val = rhs_raw.strip()
        if key == "processor":
            logical_processors += 1
        elif key == "vendor_id" and vendor_id is None:
            vendor_id = val
        elif key == "model name" and model_name is None:
            model_name = val
        elif key == "cpu family" and family is None:
            try:
                family = int(val)
            except ValueError:
                pass
        elif key == "model" and model is None:
            try:
                model = int(val)
            except ValueError:
                pass
        elif key == "stepping" and stepping is None:
            try:
                stepping = int(val)
            except ValueError:
                pass
        elif key == "address sizes" and max_phys_bits is None:
            m = _ADDR_SIZES_RE.search(val)
            if m:
                max_phys_bits = int(m.group(1))
                max_virt_bits = int(m.group(2))
        elif key == "flags" and not flags:
            flags.update(val.split())
        elif key == "physical id":
            cur_phys_id = val
        elif key == "core id":
            cur_core_id = val
    flush_proc()

    # Fallback physical core topology via /sys/devices/system/cpu/cpu*/topology/core_cpus_list
    if not core_pairs and roots.sys_cpu.is_dir():
        sibling_groups: set[str] = set()
        try:
            for cpu_dir in roots.sys_cpu.iterdir():
                if not re.fullmatch(r"cpu\d+", cpu_dir.name):
                    continue
                sib = _read_text(cpu_dir / "topology" / "core_cpus_list") or _read_text(
                    cpu_dir / "topology" / "thread_siblings_list"
                )
                if sib:
                    sibling_groups.add(sib)
        except OSError:
            pass
        physical_cores: int | None = len(sibling_groups) if sibling_groups else None
    else:
        physical_cores = len(core_pairs) if core_pairs else None

    logical_count = logical_processors if logical_processors > 0 else os.cpu_count()
    feature_map: dict[str, bool | None] = {
        feat: (feat in flags if flags else None) for feat in TRACKED_CPU_FEATURES
    }

    return {
        "vendor_id": vendor_id,
        "model_name": model_name,
        "family": family,
        "model": model,
        "stepping": stepping,
        "logical_cpus": logical_count,
        "physical_cores": physical_cores,
        "sockets": len(socket_ids) if socket_ids else (1 if logical_count else None),
        "max_phys_bits": max_phys_bits,
        "max_virt_bits": max_virt_bits,
        "features": feature_map,
    }


def _windows_cpu_details(machine: str) -> dict[str, object]:
    vendor_id: str | None = None
    model_name: str | None = None
    family: int | None = None
    stepping: int | None = None
    nx_present: bool | None = None

    if sys.platform == "win32":
        try:
            import winreg  # type: ignore[import-not-found]

            with winreg.OpenKey(
                winreg.HKEY_LOCAL_MACHINE,
                r"HARDWARE\DESCRIPTION\System\CentralProcessor\0",
            ) as key:
                vendor_id = str(winreg.QueryValueEx(key, "VendorIdentifier")[0]).strip()
                model_name = str(winreg.QueryValueEx(key, "ProcessorNameString")[0]).strip()
        except Exception:
            pass

        if hasattr(ctypes, "windll"):
            try:
                # PF_NX_ENABLED == 12
                nx_present = bool(ctypes.windll.kernel32.IsProcessorFeaturePresent(12))
            except (AttributeError, OSError):
                nx_present = None

            class SystemInfo(ctypes.Structure):
                _fields_ = [
                    ("wProcessorArchitecture", ctypes.c_uint16),
                    ("wReserved", ctypes.c_uint16),
                    ("dwPageSize", ctypes.c_uint32),
                    ("lpMinimumApplicationAddress", ctypes.c_void_p),
                    ("lpMaximumApplicationAddress", ctypes.c_void_p),
                    ("dwActiveProcessorMask", ctypes.c_size_t),
                    ("dwNumberOfProcessors", ctypes.c_uint32),
                    ("dwProcessorType", ctypes.c_uint32),
                    ("dwAllocationGranularity", ctypes.c_uint32),
                    ("wProcessorLevel", ctypes.c_uint16),
                    ("wProcessorRevision", ctypes.c_uint16),
                ]

            try:
                si = SystemInfo()
                ctypes.windll.kernel32.GetNativeSystemInfo(ctypes.byref(si))
                if si.wProcessorLevel:
                    family = int(si.wProcessorLevel)
                if si.wProcessorRevision:
                    stepping = int(si.wProcessorRevision & 0xFF)
            except (AttributeError, OSError):
                pass

    is_x64 = machine in {"x86_64", "AMD64"}
    features: dict[str, bool | None] = {feat: None for feat in TRACKED_CPU_FEATURES}
    if is_x64:
        features["lm"] = True
    features["nx"] = nx_present

    return {
        "vendor_id": vendor_id,
        "model_name": model_name,
        "family": family,
        "model": None,
        "stepping": stepping,
        "logical_cpus": os.cpu_count(),
        "physical_cores": None,
        "sockets": None,
        "max_phys_bits": None,
        "max_virt_bits": 48 if is_x64 else None,
        "features": features,
    }


def _virtualization_summary(
    cpu_info: dict[str, object],
    roots: LinuxProbeRoots = DEFAULT_LINUX_ROOTS,
) -> dict[str, object]:
    if roots == DEFAULT_LINUX_ROOTS and sys.platform != "linux":
        return {"kvm_available": None, "cpu_vmx": None, "cpu_svm": None}
    feats = cpu_info.get("features")
    vmx = feats.get("vmx") if isinstance(feats, dict) else None
    svm = feats.get("svm") if isinstance(feats, dict) else None
    return {
        "kvm_available": roots.dev_kvm.exists(),
        "cpu_vmx": vmx,
        "cpu_svm": svm,
    }


def classify_pci_category(class_code_hex: str) -> str:
    """Classify a 24-bit PCI class code (`0xCCSSPP`) into a canonical Malrynth category."""
    cleaned = class_code_hex.strip().lower().removeprefix("0x")
    if len(cleaned) < 4:
        return "other"
    try:
        val = int(cleaned[:6].ljust(6, "0"), 16)
    except ValueError:
        return "other"
    base_class = (val >> 16) & 0xFF
    sub_class = (val >> 8) & 0xFF
    prog_if = val & 0xFF

    if base_class == 0x03:
        return "gpu"
    if base_class == 0x01:
        if sub_class == 0x08:
            return "storage_nvme"
        if sub_class == 0x06:
            return "storage_ahci"
        return "other"
    if base_class == 0x02:
        return "network"
    if base_class == 0x0C and sub_class == 0x03 and prog_if == 0x30:
        return "usb_xhci"
    if base_class == 0x04:
        return "audio"
    if base_class == 0x06:
        return "bridge"
    return "other"


def _normalize_hex(raw: str | None, digits: int = 4) -> str | None:
    if not raw:
        return None
    cleaned = raw.strip().lower().removeprefix("0x")
    if not cleaned or not all(c in "0123456789abcdef" for c in cleaned):
        return None
    return f"0x{cleaned.zfill(digits)}"


def _linux_pci_devices(roots: LinuxProbeRoots = DEFAULT_LINUX_ROOTS) -> list[dict[str, object]]:
    if not roots.pci_dir.is_dir():
        return []
    devices: list[dict[str, object]] = []
    try:
        entries = sorted(roots.pci_dir.iterdir(), key=lambda p: p.name)
    except OSError:
        return []

    for dev_dir in entries:
        vendor_id = _normalize_hex(_read_text(dev_dir / "vendor"), 4)
        device_id = _normalize_hex(_read_text(dev_dir / "device"), 4)
        class_code = _normalize_hex(_read_text(dev_dir / "class"), 6)
        if not vendor_id or not device_id or not class_code:
            continue
        subsys_vendor = _normalize_hex(_read_text(dev_dir / "subsystem_vendor"), 4)
        subsys_device = _normalize_hex(_read_text(dev_dir / "subsystem_device"), 4)
        revision = _normalize_hex(_read_text(dev_dir / "revision"), 2)

        host_driver: str | None = None
        driver_link = dev_dir / "driver"
        try:
            if driver_link.is_symlink() or driver_link.exists():
                host_driver = os.path.basename(os.readlink(driver_link))
        except OSError:
            host_driver = None

        iommu_group: int | None = None
        iommu_link = dev_dir / "iommu_group"
        try:
            if iommu_link.is_symlink() or iommu_link.exists():
                grp_name = os.path.basename(os.readlink(iommu_link))
                if grp_name.isdigit():
                    iommu_group = int(grp_name)
        except OSError:
            iommu_group = None

        devices.append(
            {
                "slot": dev_dir.name,
                "vendor_id": vendor_id,
                "device_id": device_id,
                "subsystem_vendor_id": subsys_vendor,
                "subsystem_device_id": subsys_device,
                "class_code": class_code,
                "revision": revision,
                "category": classify_pci_category(class_code),
                "host_driver": host_driver,
                "iommu_group": iommu_group,
            }
        )
    return devices


def _linux_usb_devices(roots: LinuxProbeRoots = DEFAULT_LINUX_ROOTS) -> list[dict[str, object]]:
    """Read sanitized USB device descriptors from sysfs (explicitly skipping `serial`)."""
    if not roots.usb_dir.is_dir():
        return []
    devices: list[dict[str, object]] = []
    try:
        entries = sorted(roots.usb_dir.iterdir(), key=lambda p: p.name)
    except OSError:
        return []

    for dev_dir in entries:
        # Skip USB interface directories such as `1-0:1.0`.
        if ":" in dev_dir.name:
            continue
        vendor_id = _normalize_hex(_read_text(dev_dir / "idVendor"), 4)
        product_id = _normalize_hex(_read_text(dev_dir / "idProduct"), 4)
        if not vendor_id or not product_id:
            continue
        bcd_device = _normalize_hex(_read_text(dev_dir / "bcdDevice"), 4)
        usb_version = _read_text(dev_dir / "version")
        device_class = _normalize_hex(_read_text(dev_dir / "bDeviceClass"), 2)
        product_name = _read_text(dev_dir / "product")
        # NOTE: `dev_dir / "serial"` is intentionally NEVER read per privacy policy.
        devices.append(
            {
                "bus_port": dev_dir.name,
                "vendor_id": vendor_id,
                "product_id": product_id,
                "bcd_device": bcd_device,
                "usb_version": usb_version,
                "device_class": device_class,
                "product_name": product_name,
            }
        )
    return devices


def _linux_iommu_summary(roots: LinuxProbeRoots = DEFAULT_LINUX_ROOTS) -> dict[str, object]:
    units: list[str] = []
    if roots.iommu_class_dir.is_dir():
        try:
            units = sorted(p.name for p in roots.iommu_class_dir.iterdir())
        except OSError:
            units = []

    group_count = 0
    if roots.iommu_groups_dir.is_dir():
        try:
            group_count = sum(
                1 for p in roots.iommu_groups_dir.iterdir() if p.name.isdigit()
            )
        except OSError:
            group_count = 0

    if units and group_count > 0:
        state = "active-host-os"
    elif units:
        state = "present-no-groups"
    else:
        state = "not-detected"

    return {
        "hardware_units": units,
        "unit_count": len(units),
        "group_count": group_count,
        "operational_state": state,
    }


def _windows_pci_usb_inventory() -> tuple[list[dict[str, object]], list[dict[str, object]]]:
    """Read-only Windows PnP registry enumeration (never collecting instance serials)."""
    if sys.platform != "win32":
        return [], []
    pci_out: list[dict[str, object]] = []
    usb_out: list[dict[str, object]] = []
    try:
        import winreg  # type: ignore[import-not-found]

        pci_re = re.compile(
            r"VEN_([0-9A-Fa-f]{4})&DEV_([0-9A-Fa-f]{4})(?:&SUBSYS_([0-9A-Fa-f]{4})([0-9A-Fa-f]{4}))?(?:&REV_([0-9A-Fa-f]{2}))?"
        )
        with winreg.OpenKey(
            winreg.HKEY_LOCAL_MACHINE, r"SYSTEM\CurrentControlSet\Enum\PCI"
        ) as pci_key:
            idx = 0
            while True:
                try:
                    hw_key_name = winreg.EnumKey(pci_key, idx)
                except OSError:
                    break
                idx += 1
                m = pci_re.search(hw_key_name)
                if not m:
                    continue
                vid = f"0x{m.group(1).lower()}"
                did = f"0x{m.group(2).lower()}"
                sub_dev = f"0x{m.group(3).lower()}" if m.group(3) else None
                sub_ven = f"0x{m.group(4).lower()}" if m.group(4) else None
                rev = f"0x{m.group(5).lower()}" if m.group(5) else None
                service: str | None = None
                try:
                    with winreg.OpenKey(pci_key, hw_key_name) as dev_k:
                        first_inst = winreg.EnumKey(dev_k, 0)
                        with winreg.OpenKey(dev_k, first_inst) as inst_k:
                            service = str(winreg.QueryValueEx(inst_k, "Service")[0])
                except OSError:
                    service = None
                pci_out.append(
                    {
                        "slot": f"pci-{idx - 1:03d}",
                        "vendor_id": vid,
                        "device_id": did,
                        "subsystem_vendor_id": sub_ven,
                        "subsystem_device_id": sub_dev,
                        "class_code": "0x000000",
                        "revision": rev,
                        "category": "other",
                        "host_driver": service,
                        "iommu_group": None,
                    }
                )

        usb_re = re.compile(r"VID_([0-9A-Fa-f]{4})&PID_([0-9A-Fa-f]{4})")
        with winreg.OpenKey(
            winreg.HKEY_LOCAL_MACHINE, r"SYSTEM\CurrentControlSet\Enum\USB"
        ) as usb_key:
            idx = 0
            while True:
                try:
                    usb_hw = winreg.EnumKey(usb_key, idx)
                except OSError:
                    break
                idx += 1
                m = usb_re.search(usb_hw)
                if not m:
                    continue
                usb_out.append(
                    {
                        "bus_port": f"usb-{idx - 1:03d}",
                        "vendor_id": f"0x{m.group(1).lower()}",
                        "product_id": f"0x{m.group(2).lower()}",
                        "bcd_device": None,
                        "usb_version": None,
                        "device_class": None,
                        "product_name": None,
                    }
                )
    except Exception:
        return pci_out, usb_out
    return pci_out, usb_out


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
    if not hasattr(ctypes, "windll"):
        return [], []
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


def _linux_block_details(
    block_names: list[str],
    roots: LinuxProbeRoots = DEFAULT_LINUX_ROOTS,
) -> list[dict[str, object]]:
    details: list[dict[str, object]] = []
    for name in block_names:
        if name.startswith("loop") or name.startswith("ram"):
            continue
        sys_dir = roots.block_dir / name
        if (sys_dir / "partition").is_file():
            continue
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


def _host_devices(roots: LinuxProbeRoots = DEFAULT_LINUX_ROOTS) -> dict[str, object]:
    if roots == DEFAULT_LINUX_ROOTS and sys.platform == "win32":
        block_names, block_details = _windows_block_inventory()
        return {"block": block_names, "block_details": block_details, "network": []}
    if roots == DEFAULT_LINUX_ROOTS and sys.platform != "linux":
        return {"block": [], "block_details": [], "network": []}

    def names(path: Path) -> list[str]:
        try:
            return sorted(item.name for item in path.iterdir())
        except OSError:
            return []

    block_names = names(roots.block_dir)
    # Only interface names (e.g. `lo`, `wlan0`) are listed; `/sys/class/net/*/address` (MAC)
    # is NEVER read.
    net_names = names(roots.net_dir)
    return {
        "block": block_names,
        "block_details": _linux_block_details(block_names, roots=roots),
        "network": net_names,
    }


def inspect_hardware(*, linux_roots: LinuxProbeRoots | None = None) -> dict[str, object]:
    """Return a read-only, privacy-sanitized host hardware inventory."""
    roots = linux_roots if linux_roots is not None else DEFAULT_LINUX_ROOTS
    use_linux = linux_roots is not None or sys.platform == "linux"
    machine = platform.machine()
    fw_mode = _firmware_mode(roots) if linux_roots is not None else _firmware_mode()
    dmi = _dmi_summary(roots)

    if use_linux:
        cpu_info = _parse_linux_cpu(roots)
        pci_devices = _linux_pci_devices(roots)
        usb_devices = _linux_usb_devices(roots)
        iommu_info = _linux_iommu_summary(roots)
    elif sys.platform == "win32":
        cpu_info = _windows_cpu_details(machine)
        pci_devices, usb_devices = _windows_pci_usb_inventory()
        iommu_info = {
            "hardware_units": [],
            "unit_count": 0,
            "group_count": 0,
            "operational_state": "unknown",
        }
    else:
        cpu_info = _windows_cpu_details(machine)
        pci_devices, usb_devices = [], []
        iommu_info = {
            "hardware_units": [],
            "unit_count": 0,
            "group_count": 0,
            "operational_state": "unknown",
        }

    fw_uefi = _firmware_uefi_details(fw_mode, dmi, roots=roots)
    virt = _virtualization_summary(cpu_info, roots=roots)

    inventory: dict[str, object] = {
        "schema_version": HARDWARE_SCHEMA_VERSION,
        "privacy_sanitized": True,
        "excluded_identifiers": list(EXCLUDED_PRIVATE_IDENTIFIERS),
        "platform": "linux" if linux_roots is not None else sys.platform,
        "system": "Linux" if linux_roots is not None else platform.system(),
        "release": platform.release(),
        "machine": machine,
        "cpu_count": cpu_info.get("logical_cpus") or os.cpu_count(),
        "memory_bytes": _host_memory_bytes(roots),
        "firmware": fw_mode,
        "dmi": {
            "sys_vendor": dmi.get("sys_vendor"),
            "product_name": dmi.get("product_name"),
            "bios_version": dmi.get("bios_version"),
        },
        "cpu": cpu_info,
        "firmware_uefi": fw_uefi,
        "virtualization": virt,
        "pci_devices": pci_devices,
        "usb_devices": usb_devices,
        "iommu": iommu_info,
        "devices": _host_devices(roots),
    }

    assert_inventory_privacy_clean(inventory)
    return inventory


def compatibility_profile(inventory: dict[str, object]) -> dict[str, object]:
    """Produce a versioned (`1.0.0`) compatibility profile strictly separating host OS driver
    activity from Malrynth's actual M1C boot and native driver capabilities.
    """
    machine = str(inventory.get("machine", ""))
    arch_ok = machine in {"x86_64", "AMD64"}

    memory_raw = inventory.get("memory_bytes")
    if isinstance(memory_raw, int):
        memory_sufficient: bool | str = memory_raw >= M1A_MIN_MEMORY_BYTES
    else:
        memory_sufficient = "unknown"

    fw_mode = str(inventory.get("firmware", "unknown"))
    fw_uefi = inventory.get("firmware_uefi")
    if isinstance(fw_uefi, dict):
        uefi_bits = fw_uefi.get("uefi_bitness")
        secure_boot = str(fw_uefi.get("secure_boot", "unknown"))
    else:
        uefi_bits = None
        secure_boot = "unknown"

    cpu_dict = inventory.get("cpu")
    cpu_features = cpu_dict.get("features") if isinstance(cpu_dict, dict) else None
    nx_flag = cpu_features.get("nx") if isinstance(cpu_features, dict) else None

    pci_list = inventory.get("pci_devices")
    pci_items: list[dict[str, object]] = pci_list if isinstance(pci_list, list) else []
    usb_list = inventory.get("usb_devices")
    usb_items: list[dict[str, object]] = usb_list if isinstance(usb_list, list) else []
    iommu_dict = inventory.get("iommu") if isinstance(inventory.get("iommu"), dict) else {}

    def pci_by_cats(*cats: str) -> list[dict[str, object]]:
        return [d for d in pci_items if str(d.get("category")) in cats]

    def active_drivers(devs: list[dict[str, object]]) -> list[str]:
        return sorted({str(d["host_driver"]) for d in devs if d.get("host_driver")})

    gpu_devs = pci_by_cats("gpu")
    storage_devs = pci_by_cats("storage_nvme", "storage_ahci")
    net_devs = pci_by_cats("network")
    xhci_devs = pci_by_cats("usb_xhci")
    audio_devs = pci_by_cats("audio")

    # Machine-level boot compatibility verdict
    if not arch_ok:
        boot_compat = "blocked-unsupported-architecture"
    elif nx_flag is False:
        boot_compat = "blocked-cpu-missing-nx"
    elif fw_mode == "bios":
        boot_compat = "blocked-legacy-bios"
    elif uefi_bits == 32:
        boot_compat = "blocked-32bit-uefi"
    elif secure_boot == "enabled":
        boot_compat = "blocked-secure-boot"
    elif memory_sufficient is False:
        boot_compat = "blocked-insufficient-ram"
    elif fw_mode != "uefi" or memory_sufficient == "unknown":
        boot_compat = "unknown-firmware-or-ram"
    else:
        boot_compat = "compatible-m1c-candidate"

    notes: list[str] = [
        "Inventory is read-only and does not certify hardware.",
        "Host OS bound drivers (Linux/Windows) do not imply Malrynth native driver support.",
    ]
    if memory_sufficient is False:
        notes.append("Observed host RAM is below the 512 MiB M1A validation baseline.")
    if secure_boot == "enabled":
        notes.append(
            "UEFI Secure Boot is enabled; Malrynth pre-M5 binaries are unsigned and require Secure Boot disabled."
        )
    elif secure_boot == "unknown":
        notes.append(
            "UEFI Secure Boot state could not be read; verify Secure Boot is disabled before booting Malrynth media."
        )

    unknown_or_unsupported: list[str] = [
        "SMP multi-core AP bring-up, APIC timer calibration, and ACPI power/thermal management (M1C executes on single BSP in ring 0 only)",
        "GPU hardware command submission, 3D/compute acceleration, and native display mode-setting (only UEFI GOP linear framebuffer MMIO is used)",
        "Native NVMe / AHCI storage drivers and filesystems (kernel.elf is loaded by UEFI firmware prior to ExitBootServices; storage planned for M4 user-space)",
        "Native Ethernet / Wi-Fi / Bluetooth networking (planned for M4 user-space)",
        "Runtime USB xHCI host controller and HID/mass-storage drivers (planned for M4 user-space)",
        "Audio subsystem and HDA/SOF codecs (unsupported)",
        "Malrynth-owned IOMMU DMA remapping tables (host IOMMU presence detected, not yet programmed by Malrynth)",
    ]
    if secure_boot != "disabled":
        unknown_or_unsupported.append(
            "UEFI Secure Boot verification (no Malrynth signing keys exist prior to M5)"
        )

    all_host_drivers = active_drivers(pci_items)

    device_classes: dict[str, dict[str, object]] = {
        "cpu": {
            "detected_hardware": {
                "architecture": machine,
                "vendor_id": cpu_dict.get("vendor_id") if isinstance(cpu_dict, dict) else None,
                "model_name": cpu_dict.get("model_name") if isinstance(cpu_dict, dict) else None,
                "logical_cpus": inventory.get("cpu_count"),
                "physical_cores": cpu_dict.get("physical_cores") if isinstance(cpu_dict, dict) else None,
                "max_phys_bits": cpu_dict.get("max_phys_bits") if isinstance(cpu_dict, dict) else None,
                "max_virt_bits": cpu_dict.get("max_virt_bits") if isinstance(cpu_dict, dict) else None,
                "nx": nx_flag,
            },
            "host_os_driver_active": ["host-kernel-scheduler"],
            "malrynth_boot_compatibility": (
                "compatible-m1c-candidate"
                if (arch_ok and nx_flag is not False)
                else "blocked-cpu-contract"
            ),
            "malrynth_native_driver_status": "none",
            "malrynth_verified_functionality": "unverified-on-this-machine",
            "unknown_or_unsupported": [
                "SMP application processor startup (BSP only in M1C)",
                "5-level paging (CR4.LA57 must be 0 at UEFI handoff)",
                "CPU frequency scaling and C-state power management",
            ],
        },
        "firmware": {
            "detected_hardware": {
                "mode": fw_mode,
                "uefi_bitness": uefi_bits,
                "secure_boot": secure_boot,
            },
            "host_os_driver_active": ["efivarfs" if fw_mode == "uefi" else "none"],
            "malrynth_boot_compatibility": (
                "blocked-legacy-bios"
                if fw_mode == "bios"
                else (
                    "blocked-32bit-uefi"
                    if uefi_bits == 32
                    else (
                        "blocked-secure-boot"
                        if secure_boot == "enabled"
                        else ("compatible-m1c-candidate" if fw_mode == "uefi" else "unknown")
                    )
                )
            ),
            "malrynth_native_driver_status": "none",
            "malrynth_verified_functionality": "unverified-on-this-machine",
            "unknown_or_unsupported": [
                "UEFI Runtime Services post-ExitBootServices",
                "ACPI AML namespace evaluation",
                "UEFI Secure Boot signed loader/kernel (planned M5)",
            ],
        },
        "gpu": {
            "detected_hardware": [
                {
                    "slot": d["slot"],
                    "vendor_id": d["vendor_id"],
                    "device_id": d["device_id"],
                }
                for d in gpu_devs
            ],
            "host_os_driver_active": active_drivers(gpu_devs),
            "malrynth_boot_compatibility": (
                "compatible-m1c-candidate" if fw_mode == "uefi" else "unknown"
            ),
            "malrynth_native_driver_status": "early-gop-mmio-only",
            "malrynth_verified_functionality": "unverified-on-this-machine",
            "unknown_or_unsupported": [
                "Native PCI/DRM GPU driver, mode-setting, multi-monitor, and 3D/compute acceleration",
                "Relies solely on pre-ExitBootServices UEFI GOP 32-bit BGRX/RGBX linear framebuffer",
            ],
        },
        "storage": {
            "detected_hardware": [
                {
                    "slot": d["slot"],
                    "category": d["category"],
                    "vendor_id": d["vendor_id"],
                    "device_id": d["device_id"],
                }
                for d in storage_devs
            ],
            "host_os_driver_active": active_drivers(storage_devs),
            "malrynth_boot_compatibility": "compatible-m1c-candidate",
            "malrynth_native_driver_status": "planned-m4-userspace",
            "malrynth_verified_functionality": "unverified-on-this-machine",
            "unknown_or_unsupported": [
                "Post-ExitBootServices NVMe and AHCI block drivers (planned M4 user-space)",
                "MalrynthFS or FAT32 mounting inside the kernel",
            ],
        },
        "network": {
            "detected_hardware": [
                {
                    "slot": d["slot"],
                    "vendor_id": d["vendor_id"],
                    "device_id": d["device_id"],
                }
                for d in net_devs
            ],
            "host_os_driver_active": active_drivers(net_devs),
            "malrynth_boot_compatibility": "compatible-m1c-candidate",
            "malrynth_native_driver_status": "planned-m4-userspace",
            "malrynth_verified_functionality": "unverified-on-this-machine",
            "unknown_or_unsupported": [
                "All Ethernet, Wi-Fi, and network protocol stacks (planned M4 user-space)",
            ],
        },
        "usb": {
            "detected_hardware": {
                "xhci_controllers": [
                    {
                        "slot": d["slot"],
                        "vendor_id": d["vendor_id"],
                        "device_id": d["device_id"],
                    }
                    for d in xhci_devs
                ],
                "usb_device_count": len(usb_items),
            },
            "host_os_driver_active": active_drivers(xhci_devs),
            "malrynth_boot_compatibility": "compatible-m1c-candidate",
            "malrynth_native_driver_status": "planned-m4-userspace",
            "malrynth_verified_functionality": "unverified-on-this-machine",
            "unknown_or_unsupported": [
                "Runtime xHCI controller, USB hub, HID keyboard/mouse, and USB mass-storage drivers (UEFI firmware reads boot USB pre-ExitBootServices only)",
            ],
        },
        "audio": {
            "detected_hardware": [
                {
                    "slot": d["slot"],
                    "vendor_id": d["vendor_id"],
                    "device_id": d["device_id"],
                }
                for d in audio_devs
            ],
            "host_os_driver_active": active_drivers(audio_devs),
            "malrynth_boot_compatibility": "compatible-m1c-candidate",
            "malrynth_native_driver_status": "none",
            "malrynth_verified_functionality": "unverified-on-this-machine",
            "unknown_or_unsupported": [
                "PCI HDA / DSP / USB audio drivers and user-space audio routing",
            ],
        },
        "iommu": {
            "detected_hardware": {
                "hardware_units": iommu_dict.get("hardware_units", []),
                "group_count": iommu_dict.get("group_count", 0),
                "host_state": iommu_dict.get("operational_state", "unknown"),
            },
            "host_os_driver_active": (
                ["host-iommu-active"]
                if iommu_dict.get("operational_state") == "active-host-os"
                else []
            ),
            "malrynth_boot_compatibility": "compatible-m1c-candidate",
            "malrynth_native_driver_status": "planned-m4-userspace",
            "malrynth_verified_functionality": "unverified-on-this-machine",
            "unknown_or_unsupported": [
                "Malrynth DMAR/IVRS ACPI table parsing and DMA remapping domain enforcement (required before granting user-space drivers DMA in M4)",
            ],
        },
    }

    profile: dict[str, object] = {
        "schema_version": HARDWARE_SCHEMA_VERSION,
        "status": "reference-only",
        "architecture_supported": arch_ok,
        "uefi_required": True,
        "host_firmware": fw_mode,
        "memory_sufficient_m1a": memory_sufficient,
        "physical_driver_certification": "not evaluated",
        "detected_hardware": {
            "architecture": machine,
            "memory_bytes": memory_raw,
            "firmware_mode": fw_mode,
            "uefi_bitness": uefi_bits,
            "secure_boot": secure_boot,
            "pci_device_count": len(pci_items),
            "usb_device_count": len(usb_items),
            "iommu_unit_count": iommu_dict.get("unit_count", 0),
        },
        "host_os_driver_active": all_host_drivers,
        "malrynth_boot_compatibility": boot_compat,
        "malrynth_native_driver_status": "early-gop-mmio-only",
        "malrynth_verified_functionality": "unverified-on-this-machine",
        "reference_emulator_baseline": "qemu-only",
        "unknown_or_unsupported": unknown_or_unsupported,
        "device_classes": device_classes,
        "notes": notes,
    }

    assert_inventory_privacy_clean(profile)
    return profile
