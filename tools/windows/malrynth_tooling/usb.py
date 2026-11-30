"""Safe USB-image planning, isolated GPT/FAT32 ESP creation, and structural verification."""

from __future__ import annotations

import hashlib
import re
import stat
import struct
import uuid
import zlib
from dataclasses import dataclass
from pathlib import Path

from .manifest import (
    MANIFEST_FAT_NAME83,
    build_media_manifest,
    serialize_manifest,
    validate_manifest_against_payloads,
)
from .verify import validate_kernel_elf, validate_loader_pe

SECTOR_SIZE = 512
MIN_RAW_SIZE_MIB = 1
MIN_ESP_SIZE_MIB = 36
MAX_IMAGE_SIZE_MIB = 65536
PART_START_LBA = 2048
EFI_SYSTEM_PARTITION_GUID = uuid.UUID("C12A7328-F81F-11D2-BA4B-00A0C93EC93B").bytes_le
_MOCK_TARGET_RE = re.compile(r"^mock://[A-Za-z0-9][A-Za-z0-9._/-]*$")


@dataclass(frozen=True)
class UsbPlan:
    image: Path
    target: str
    size_bytes: int
    destructive: bool = False
    esp_dir: Path | None = None
    loader_path: Path | None = None
    kernel_path: Path | None = None


def _sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as image:
        for chunk in iter(lambda: image.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _sidecar_path(image: Path) -> Path:
    return image.with_suffix(image.suffix + ".mock-target")


def manifest_sidecar_path(image: Path) -> Path:
    """Return the host-side JSON manifest path written alongside an ESP ``.img``."""
    return image.with_suffix(image.suffix + ".manifest.json")


def validate_mock_target(target: str) -> str:
    if not _MOCK_TARGET_RE.fullmatch(target) or ".." in target.split("/"):
        raise ValueError(
            "only safe mock:// targets are supported; physical devices and traversal are refused"
        )
    return target


def validate_safe_image_path(image: Path) -> Path:
    raw = str(image)
    normalized_raw = raw.replace("\\", "/")
    if (
        normalized_raw.startswith("/dev/")
        or normalized_raw == "/dev"
        or raw.startswith("\\\\.\\")
        or raw.startswith("\\\\?\\")
    ):
        raise ValueError(f"refusing device-namespace image path: {image}")

    resolved = image.resolve()
    resolved_str = str(resolved).replace("\\", "/")
    if resolved_str.startswith("/dev/") or resolved_str == "/dev":
        raise ValueError(f"refusing resolved device-namespace image path: {resolved}")

    for candidate in (image, resolved):
        try:
            mode = candidate.lstat().st_mode
        except OSError:
            continue
        if (
            stat.S_ISBLK(mode)
            or stat.S_ISCHR(mode)
            or stat.S_ISFIFO(mode)
            or stat.S_ISSOCK(mode)
        ):
            raise ValueError(f"refusing special/device file path: {candidate}")

    return resolved


def plan_usb_image(
    image: Path,
    target: str,
    size_mib: int,
    *,
    esp_dir: Path | None = None,
    repo_root: Path | None = None,
) -> UsbPlan:
    """Build a plan that can target only the mock backend and safe image files."""
    validate_mock_target(target)
    safe_image = validate_safe_image_path(image)

    min_mib = MIN_ESP_SIZE_MIB if esp_dir is not None else MIN_RAW_SIZE_MIB
    if size_mib < min_mib:
        raise ValueError(f"size-mib must be at least {min_mib} MiB")
    if size_mib > MAX_IMAGE_SIZE_MIB:
        raise ValueError(f"size-mib exceeds safety ceiling of {MAX_IMAGE_SIZE_MIB} MiB")

    loader_path: Path | None = None
    kernel_path: Path | None = None
    resolved_esp: Path | None = None
    if esp_dir is not None:
        resolved_esp = esp_dir.resolve()
        loader_path = resolved_esp / "EFI" / "BOOT" / "BOOTX64.EFI"
        kernel_path = resolved_esp / "malrynth" / "kernel.elf"
        validate_loader_pe(loader_path)
        validate_kernel_elf(kernel_path)
        build_media_manifest(
            loader_path.read_bytes(),
            kernel_path.read_bytes(),
            repo_root=repo_root,
        )

    return UsbPlan(
        image=safe_image,
        target=target,
        size_bytes=size_mib * 1024 * 1024,
        destructive=False,
        esp_dir=resolved_esp,
        loader_path=loader_path,
        kernel_path=kernel_path,
    )


def _deterministic_guid(seed: bytes, label: bytes) -> bytes:
    digest = bytearray(hashlib.sha256(seed + label).digest()[:16])
    digest[6] = (digest[6] & 0x0F) | 0x40
    digest[8] = (digest[8] & 0x3F) | 0x80
    return uuid.UUID(bytes=bytes(digest)).bytes_le


def _compute_fat32_geometry(part_sectors: int) -> tuple[int, int, int]:
    """Select sectors_per_cluster, fat_sectors, and data_clusters >= 65525."""
    reserved_sectors = 32
    num_fats = 2
    for spc in (64, 32, 16, 8, 4, 2, 1):
        fat_sectors = 0
        data_clusters = 0
        for _ in range(4):
            usable = part_sectors - reserved_sectors - num_fats * fat_sectors
            if usable <= 0:
                data_clusters = 0
                break
            data_clusters = usable // spc
            fat_sectors = ((data_clusters + 2) * 4 + SECTOR_SIZE - 1) // SECTOR_SIZE
        if data_clusters >= 65525:
            return spc, fat_sectors, data_clusters
    raise ValueError("partition too small to form a valid FAT32 EFI System Partition")


def _fat_entry(name83: bytes, attr: int, start_cluster: int, file_size: int) -> bytes:
    if len(name83) != 11:
        raise ValueError("8.3 directory name must be 11 bytes")
    entry = bytearray(32)
    entry[0:11] = name83
    entry[11] = attr
    struct.pack_into("<H", entry, 20, (start_cluster >> 16) & 0xFFFF)
    struct.pack_into("<H", entry, 26, start_cluster & 0xFFFF)
    struct.pack_into("<I", entry, 28, file_size)
    return bytes(entry)


def _build_gpt_header(
    *,
    my_lba: int,
    alt_lba: int,
    first_usable_lba: int,
    last_usable_lba: int,
    disk_guid: bytes,
    entries_lba: int,
    num_entries: int,
    entry_size: int,
    entries_crc32: int,
) -> bytes:
    header = bytearray(SECTOR_SIZE)
    struct.pack_into(
        "<8sIIIIQQQQ16sQIII",
        header,
        0,
        b"EFI PART",
        0x00010000,
        92,
        0,
        0,
        my_lba,
        alt_lba,
        first_usable_lba,
        last_usable_lba,
        disk_guid,
        entries_lba,
        num_entries,
        entry_size,
        entries_crc32,
    )
    crc = zlib.crc32(header[:92]) & 0xFFFFFFFF
    struct.pack_into("<I", header, 16, crc)
    return bytes(header)


def _write_gpt_fat32_esp_image(
    fh,
    total_bytes: int,
    loader_bytes: bytes,
    kernel_bytes: bytes,
    manifest_bytes: bytes,
) -> None:
    total_sectors = total_bytes // SECTOR_SIZE
    last_lba = total_sectors - 1
    part_last_lba = total_sectors - 35
    part_sectors = part_last_lba - PART_START_LBA + 1
    first_usable_lba = 34
    last_usable_lba = total_sectors - 34

    spc, fat_sectors, data_clusters = _compute_fat32_geometry(part_sectors)
    cluster_size = spc * SECTOR_SIZE
    reserved_sectors = 32
    data_start_lba = PART_START_LBA + reserved_sectors + 2 * fat_sectors

    loader_clusters = max(1, (len(loader_bytes) + cluster_size - 1) // cluster_size)
    kernel_clusters = max(1, (len(kernel_bytes) + cluster_size - 1) // cluster_size)
    manifest_clusters = max(1, (len(manifest_bytes) + cluster_size - 1) // cluster_size)
    # Cluster allocation:
    #   2: root dir
    #   3: /EFI
    #   4: /MALRYNTH
    #   5: /EFI/BOOT
    #   6 .. 6+loader_clusters-1: BOOTX64.EFI
    #   kernel_start .. kernel_start+kernel_clusters-1: KERNEL.ELF
    #   manifest_start .. manifest_start+manifest_clusters-1: MANIFEST.JSN
    loader_start = 6
    kernel_start = loader_start + loader_clusters
    manifest_start = kernel_start + kernel_clusters
    total_used_clusters = 4 + loader_clusters + kernel_clusters + manifest_clusters
    if total_used_clusters > data_clusters:
        raise ValueError(
            f"image size ({total_bytes} bytes) is too small for staged ESP payloads"
        )

    seed = hashlib.sha256(loader_bytes + kernel_bytes + manifest_bytes).digest()
    disk_guid = _deterministic_guid(seed, b"disk")
    part_guid = _deterministic_guid(seed, b"esp")
    vol_id = struct.unpack_from("<I", hashlib.sha256(seed + b"vol").digest(), 0)[0]

    # Pre-allocate full image size cleanly, then write sparse/non-zero structures.
    fh.truncate(total_bytes)

    # 1. Protective MBR (LBA 0)
    mbr = bytearray(SECTOR_SIZE)
    mbr_part_sectors = min(total_sectors - 1, 0xFFFFFFFF)
    struct.pack_into(
        "<B3sB3sII",
        mbr,
        446,
        0x00,
        b"\x00\x02\x00",
        0xEE,
        b"\xFF\xFF\xFF",
        1,
        mbr_part_sectors,
    )
    mbr[510:512] = b"\x55\xAA"
    fh.seek(0)
    fh.write(mbr)

    # 2. GPT Partition Entries (128 * 128 bytes = 32 sectors)
    entries = bytearray(128 * 128)
    part_name = "MALRYNTH ESP".encode("utf-16-le")
    struct.pack_into(
        "<16s16sQQQ",
        entries,
        0,
        EFI_SYSTEM_PARTITION_GUID,
        part_guid,
        PART_START_LBA,
        part_last_lba,
        0,
    )
    entries[56 : 56 + len(part_name)] = part_name
    entries_crc = zlib.crc32(entries) & 0xFFFFFFFF

    primary_hdr = _build_gpt_header(
        my_lba=1,
        alt_lba=last_lba,
        first_usable_lba=first_usable_lba,
        last_usable_lba=last_usable_lba,
        disk_guid=disk_guid,
        entries_lba=2,
        num_entries=128,
        entry_size=128,
        entries_crc32=entries_crc,
    )
    backup_hdr = _build_gpt_header(
        my_lba=last_lba,
        alt_lba=1,
        first_usable_lba=first_usable_lba,
        last_usable_lba=last_usable_lba,
        disk_guid=disk_guid,
        entries_lba=total_sectors - 33,
        num_entries=128,
        entry_size=128,
        entries_crc32=entries_crc,
    )
    fh.seek(1 * SECTOR_SIZE)
    fh.write(primary_hdr)
    fh.write(entries)
    fh.seek((total_sectors - 33) * SECTOR_SIZE)
    fh.write(entries)
    fh.write(backup_hdr)

    # 3. FAT32 Boot Sector & Backup Boot Sector & FSInfo
    boot = bytearray(SECTOR_SIZE)
    boot[0:3] = b"\xEB\x58\x90"
    boot[3:11] = b"MSWIN4.1"
    struct.pack_into(
        "<HBHBHHBHHHII",
        boot,
        11,
        SECTOR_SIZE,
        spc,
        reserved_sectors,
        2,
        0,
        0,
        0xF8,
        0,
        63,
        255,
        PART_START_LBA,
        part_sectors,
    )
    struct.pack_into("<IHHIHH", boot, 36, fat_sectors, 0, 0, 2, 1, 6)
    boot[64] = 0x80
    boot[66] = 0x29
    struct.pack_into("<I11s8s", boot, 67, vol_id, b"MALRYNTHESP", b"FAT32   ")
    boot[510:512] = b"\x55\xAA"

    fsinfo = bytearray(SECTOR_SIZE)
    struct.pack_into("<I", fsinfo, 0, 0x41615252)
    struct.pack_into("<I", fsinfo, 484, 0x61417272)
    struct.pack_into("<I", fsinfo, 488, data_clusters - total_used_clusters)
    struct.pack_into("<I", fsinfo, 492, manifest_start + manifest_clusters)
    struct.pack_into("<I", fsinfo, 508, 0xAA550000)

    part_offset = PART_START_LBA * SECTOR_SIZE
    fh.seek(part_offset)
    fh.write(boot)
    fh.write(fsinfo)
    fh.seek(part_offset + 6 * SECTOR_SIZE)
    fh.write(boot)
    fh.write(fsinfo)

    # 4. FAT1 and FAT2
    fat_bytes = bytearray(fat_sectors * SECTOR_SIZE)
    struct.pack_into("<III", fat_bytes, 0, 0x0FFFFFF8, 0x0FFFFFFF, 0x0FFFFFFF)
    struct.pack_into("<III", fat_bytes, 3 * 4, 0x0FFFFFFF, 0x0FFFFFFF, 0x0FFFFFFF)
    for start_clus, count_clus in (
        (loader_start, loader_clusters),
        (kernel_start, kernel_clusters),
        (manifest_start, manifest_clusters),
    ):
        for clus in range(start_clus, start_clus + count_clus):
            nxt = 0x0FFFFFFF if clus == start_clus + count_clus - 1 else clus + 1
            struct.pack_into("<I", fat_bytes, clus * 4, nxt)

    fat1_offset = (PART_START_LBA + reserved_sectors) * SECTOR_SIZE
    fat2_offset = fat1_offset + fat_sectors * SECTOR_SIZE
    fh.seek(fat1_offset)
    fh.write(fat_bytes)
    fh.seek(fat2_offset)
    fh.write(fat_bytes)

    # 5. Directories and Payloads
    def write_cluster(cluster_num: int, payload: bytes) -> None:
        lba = data_start_lba + (cluster_num - 2) * spc
        fh.seek(lba * SECTOR_SIZE)
        fh.write(payload)

    root_dir = _fat_entry(b"EFI        ", 0x10, 3, 0) + _fat_entry(b"MALRYNTH   ", 0x10, 4, 0)
    efi_dir = (
        _fat_entry(b".          ", 0x10, 3, 0)
        + _fat_entry(b"..         ", 0x10, 0, 0)
        + _fat_entry(b"BOOT       ", 0x10, 5, 0)
    )
    malrynth_dir = (
        _fat_entry(b".          ", 0x10, 4, 0)
        + _fat_entry(b"..         ", 0x10, 0, 0)
        + _fat_entry(b"KERNEL  ELF", 0x20, kernel_start, len(kernel_bytes))
        + _fat_entry(MANIFEST_FAT_NAME83, 0x20, manifest_start, len(manifest_bytes))
    )
    boot_dir = (
        _fat_entry(b".          ", 0x10, 5, 0)
        + _fat_entry(b"..         ", 0x10, 3, 0)
        + _fat_entry(b"BOOTX64 EFI", 0x20, loader_start, len(loader_bytes))
    )

    write_cluster(2, root_dir)
    write_cluster(3, efi_dir)
    write_cluster(4, malrynth_dir)
    write_cluster(5, boot_dir)
    write_cluster(loader_start, loader_bytes)
    write_cluster(kernel_start, kernel_bytes)
    write_cluster(manifest_start, manifest_bytes)


def create_mock_image(plan: UsbPlan, *, repo_root: Path | None = None) -> Path:
    """Create a disposable image (plus `.manifest.json` if ESP-staged) and return its sidecar."""
    validate_mock_target(plan.target)
    validate_safe_image_path(plan.image)
    sidecar = _sidecar_path(plan.image)
    host_manifest = manifest_sidecar_path(plan.image)
    plan.image.parent.mkdir(parents=True, exist_ok=True)
    if plan.image.exists() or plan.image.is_symlink():
        raise FileExistsError(f"refusing to overwrite existing image: {plan.image}")
    if sidecar.exists() or sidecar.is_symlink():
        raise FileExistsError(f"refusing to overwrite existing sidecar: {sidecar}")
    if plan.esp_dir is not None and (host_manifest.exists() or host_manifest.is_symlink()):
        raise FileExistsError(f"refusing to overwrite existing manifest: {host_manifest}")

    records: list[str] = [
        f"target={plan.target}",
        f"size_bytes={plan.size_bytes}",
    ]
    image_created = False
    sidecar_created = False
    manifest_created = False
    try:
        manifest_bytes: bytes | None = None
        with plan.image.open("xb") as image:
            image_created = True
            if plan.esp_dir is not None:
                assert plan.loader_path is not None and plan.kernel_path is not None
                loader_bytes = plan.loader_path.read_bytes()
                kernel_bytes = plan.kernel_path.read_bytes()
                manifest = build_media_manifest(
                    loader_bytes,
                    kernel_bytes,
                    repo_root=repo_root,
                )
                manifest_bytes = serialize_manifest(manifest)
                _write_gpt_fat32_esp_image(
                    image,
                    plan.size_bytes,
                    loader_bytes,
                    kernel_bytes,
                    manifest_bytes,
                )
                records.append("layout=gpt-fat32-esp")
                records.append(f"boot_abi_version={manifest['boot_abi_version']}")
                records.append(f"loader_sha256={_sha256_bytes(loader_bytes)}")
                records.append(f"kernel_sha256={_sha256_bytes(kernel_bytes)}")
                records.append(f"manifest_sha256={_sha256_bytes(manifest_bytes)}")
            else:
                image.truncate(plan.size_bytes)
                records.append("layout=raw-mock")
        if manifest_bytes is not None:
            with host_manifest.open("xb") as mf:
                manifest_created = True
                mf.write(manifest_bytes)
        digest = _sha256_file(plan.image)
        records.append(f"sha256={digest}")
        with sidecar.open("x", encoding="utf-8") as sidecar_file:
            sidecar_created = True
            sidecar_file.write("\n".join(records) + "\n")
    except Exception:
        if sidecar_created:
            try:
                sidecar.unlink(missing_ok=True)
            except OSError:
                pass
        if manifest_created:
            try:
                host_manifest.unlink(missing_ok=True)
            except OSError:
                pass
        if image_created:
            try:
                plan.image.unlink(missing_ok=True)
            except OSError:
                pass
        raise
    return sidecar


def _parse_sidecar(sidecar: Path) -> dict[str, str]:
    if not sidecar.is_file():
        raise FileNotFoundError(f"missing mock-target sidecar: {sidecar}")
    parsed: dict[str, str] = {}
    for line in sidecar.read_text(encoding="utf-8").splitlines():
        if not line.strip():
            continue
        key, sep, value = line.partition("=")
        if not sep:
            raise ValueError(f"malformed sidecar line: {line!r}")
        parsed[key.strip()] = value.strip()
    return parsed


def _read_fat32_chain(
    fh,
    fat_table: bytes,
    data_start_lba: int,
    spc: int,
    start_cluster: int,
    size: int,
) -> bytes:
    cluster_size = spc * SECTOR_SIZE
    max_cluster_index = len(fat_table) // 4
    out = bytearray()
    cluster = start_cluster
    seen: set[int] = set()
    remaining = size
    while remaining > 0:
        if (
            cluster < 2
            or cluster >= 0x0FFFFFF8
            or cluster >= max_cluster_index
            or cluster in seen
        ):
            raise ValueError(f"corrupt FAT32 cluster chain at {cluster}")
        seen.add(cluster)
        lba = data_start_lba + (cluster - 2) * spc
        fh.seek(lba * SECTOR_SIZE)
        chunk = fh.read(min(cluster_size, remaining))
        if len(chunk) != min(cluster_size, remaining):
            raise ValueError(f"truncated cluster read at LBA {lba}")
        out.extend(chunk)
        remaining -= len(chunk)
        (next_entry,) = struct.unpack_from("<I", fat_table, cluster * 4)
        next_cluster = next_entry & 0x0FFFFFFF
        if remaining > 0:
            cluster = next_cluster
        elif next_cluster < 0x0FFFFFF8:
            raise ValueError(
                f"FAT32 cluster chain for {start_cluster} not terminated at end of file"
            )
    return bytes(out)


def _find_dir_entry(dir_bytes: bytes, name83: bytes) -> tuple[int, int]:
    for offset in range(0, len(dir_bytes), 32):
        entry = dir_bytes[offset : offset + 32]
        if len(entry) < 32 or entry[0] == 0x00:
            break
        if entry[0] == 0xE5:
            continue
        if entry[0:11] == name83:
            hi = struct.unpack_from("<H", entry, 20)[0]
            lo = struct.unpack_from("<H", entry, 26)[0]
            size = struct.unpack_from("<I", entry, 28)[0]
            return ((hi << 16) | lo), size
    raise ValueError(f"missing FAT32 directory entry: {name83!r}")


def _unpack_and_verify_gpt_header(raw_hdr: bytes, label: str) -> dict[str, object]:
    if len(raw_hdr) != SECTOR_SIZE or raw_hdr[:8] != b"EFI PART":
        raise ValueError(f"missing or invalid {label} GPT header signature")
    (
        _sig,
        revision,
        hdr_size,
        stored_crc,
        _reserved,
        my_lba,
        alt_lba,
        first_usable,
        last_usable,
        disk_guid,
        entries_lba,
        num_entries,
        entry_size,
        entries_crc,
    ) = struct.unpack_from("<8sIIIIQQQQ16sQIII", raw_hdr, 0)
    if revision != 0x00010000 or hdr_size < 92 or hdr_size > SECTOR_SIZE:
        raise ValueError(f"unsupported {label} GPT header revision/size ({revision:#x}, {hdr_size})")
    hdr_copy = bytearray(raw_hdr[:hdr_size])
    struct.pack_into("<I", hdr_copy, 16, 0)
    computed_crc = zlib.crc32(hdr_copy) & 0xFFFFFFFF
    if computed_crc != stored_crc:
        raise ValueError(f"{label} GPT header CRC32 mismatch")
    if num_entries < 1 or entry_size < 128 or (entry_size % 128) != 0:
        raise ValueError(f"{label} GPT invalid partition entry table geometry")
    return {
        "header_size": hdr_size,
        "my_lba": my_lba,
        "alt_lba": alt_lba,
        "first_usable_lba": first_usable,
        "last_usable_lba": last_usable,
        "disk_guid": disk_guid,
        "entries_lba": entries_lba,
        "num_entries": num_entries,
        "entry_size": entry_size,
        "entries_crc32": entries_crc,
    }


def _verify_fsinfo_sector(raw_fsinfo: bytes, label: str) -> None:
    if len(raw_fsinfo) != SECTOR_SIZE:
        raise ValueError(f"truncated {label} sector")
    (lead_sig,) = struct.unpack_from("<I", raw_fsinfo, 0)
    (struct_sig,) = struct.unpack_from("<I", raw_fsinfo, 484)
    (trail_sig,) = struct.unpack_from("<I", raw_fsinfo, 508)
    if lead_sig != 0x41615252 or struct_sig != 0x61417272 or trail_sig != 0xAA550000:
        raise ValueError(f"invalid {label} signatures")


def verify_bootable_disk_image(
    image: Path,
    *,
    repo_root: Path | None = None,
    expected_boot_abi: int | None = None,
) -> dict[str, object]:
    """Perform full standalone GPT (primary + backup), FAT32 (BPB + backup + FAT1==FAT2),
    cluster-chain, payload SHA-256, and `/MALRYNTH/MANIFEST.JSN` ABI v3 verification on ``image``.

    Works directly on raw `.img` files without requiring a `.mock-target` sidecar.
    """
    safe_image = validate_safe_image_path(image)
    if not safe_image.is_file():
        raise FileNotFoundError(f"image not found: {safe_image}")

    actual_size = safe_image.stat().st_size
    if actual_size < MIN_ESP_SIZE_MIB * 1024 * 1024 or (actual_size % SECTOR_SIZE) != 0:
        raise ValueError(
            f"invalid bootable disk image size {actual_size} bytes "
            f"(expected sector-aligned >= {MIN_ESP_SIZE_MIB} MiB)"
        )
    total_sectors = actual_size // SECTOR_SIZE
    last_lba = total_sectors - 1
    actual_sha = _sha256_file(safe_image)

    with safe_image.open("rb") as fh:
        # 1. Protective MBR
        mbr = fh.read(SECTOR_SIZE)
        if len(mbr) != SECTOR_SIZE or mbr[510:512] != b"\x55\xAA" or mbr[450] != 0xEE:
            raise ValueError("invalid protective MBR")
        (mbr_start_lba,) = struct.unpack_from("<I", mbr, 454)
        if mbr_start_lba != 1:
            raise ValueError(f"protective MBR partition start LBA must be 1, got {mbr_start_lba}")

        # 2. Primary GPT Header & Partition Entries
        primary = _unpack_and_verify_gpt_header(fh.read(SECTOR_SIZE), "primary")
        if primary["my_lba"] != 1 or primary["alt_lba"] != last_lba:
            raise ValueError(
                f"primary GPT LBA pointers invalid (my_lba={primary['my_lba']}, "
                f"alt_lba={primary['alt_lba']}, expected 1 and {last_lba})"
            )
        if primary["entries_lba"] != 2:
            raise ValueError(f"primary GPT entries_lba must be 2, got {primary['entries_lba']}")

        entries_bytes_len = int(primary["num_entries"]) * int(primary["entry_size"])
        entries_sectors = (entries_bytes_len + SECTOR_SIZE - 1) // SECTOR_SIZE
        first_usable = int(primary["first_usable_lba"])
        last_usable = int(primary["last_usable_lba"])
        if (
            first_usable < 2 + entries_sectors
            or last_usable > last_lba - entries_sectors
            or first_usable > last_usable
        ):
            raise ValueError("primary GPT usable LBA bounds invalid")

        fh.seek(int(primary["entries_lba"]) * SECTOR_SIZE)
        primary_entries = fh.read(entries_bytes_len)
        if (
            len(primary_entries) != entries_bytes_len
            or (zlib.crc32(primary_entries) & 0xFFFFFFFF) != primary["entries_crc32"]
        ):
            raise ValueError("primary GPT partition entry array CRC32 mismatch")

        # 3. Backup GPT Header & Backup Partition Entries
        fh.seek(last_lba * SECTOR_SIZE)
        backup = _unpack_and_verify_gpt_header(fh.read(SECTOR_SIZE), "backup")
        expected_backup_entries_lba = total_sectors - 1 - entries_sectors
        if backup["my_lba"] != last_lba or backup["alt_lba"] != 1:
            raise ValueError(
                f"backup GPT LBA pointers invalid (my_lba={backup['my_lba']}, "
                f"alt_lba={backup['alt_lba']}, expected {last_lba} and 1)"
            )
        if backup["disk_guid"] != primary["disk_guid"]:
            raise ValueError("backup GPT disk_guid does not match primary GPT")
        if (
            backup["first_usable_lba"] != primary["first_usable_lba"]
            or backup["last_usable_lba"] != primary["last_usable_lba"]
            or backup["num_entries"] != primary["num_entries"]
            or backup["entry_size"] != primary["entry_size"]
            or backup["entries_crc32"] != primary["entries_crc32"]
        ):
            raise ValueError("backup GPT metadata diverges from primary GPT")
        if backup["entries_lba"] != expected_backup_entries_lba:
            raise ValueError(
                f"backup GPT entries_lba mismatch: got {backup['entries_lba']}, "
                f"expected {expected_backup_entries_lba}"
            )
        fh.seek(expected_backup_entries_lba * SECTOR_SIZE)
        backup_entries = fh.read(entries_bytes_len)
        if (
            len(backup_entries) != entries_bytes_len
            or (zlib.crc32(backup_entries) & 0xFFFFFFFF) != backup["entries_crc32"]
        ):
            raise ValueError("backup GPT partition entry array CRC32 mismatch")
        if backup_entries != primary_entries:
            raise ValueError("backup GPT partition entries differ from primary GPT entries")

        # 4. ESP Partition Entry checks
        if primary_entries[0:16] != EFI_SYSTEM_PARTITION_GUID:
            raise ValueError("first GPT partition is not an EFI System Partition")
        if primary_entries[16:32] == b"\x00" * 16:
            raise ValueError("ESP partition unique GUID is all zeros")
        part_lba, part_last_lba = struct.unpack_from("<QQ", primary_entries, 32)
        if part_lba < first_usable or part_last_lba > last_usable or part_lba > part_last_lba:
            raise ValueError("ESP partition LBA range lies outside GPT usable bounds")

        # 5. FAT32 BPB, FSInfo, Backup Boot Sector, and FAT1 == FAT2
        fh.seek(part_lba * SECTOR_SIZE)
        bpb = fh.read(SECTOR_SIZE)
        if len(bpb) != SECTOR_SIZE or bpb[510:512] != b"\x55\xAA" or bpb[82:90] != b"FAT32   ":
            raise ValueError("invalid FAT32 boot sector")
        bytes_per_sec, spc, rsvd, num_fats = struct.unpack_from("<HBHB", bpb, 11)
        fat_secs, _, _, root_clus, fsinfo_sec, backup_boot_sec = struct.unpack_from(
            "<IHHIHH", bpb, 36
        )
        if (
            bytes_per_sec != SECTOR_SIZE
            or spc == 0
            or (spc & (spc - 1)) != 0
            or rsvd < 32
            or num_fats != 2
            or fat_secs == 0
        ):
            raise ValueError("invalid FAT32 BPB geometry")

        fh.seek((part_lba + fsinfo_sec) * SECTOR_SIZE)
        primary_fsinfo = fh.read(SECTOR_SIZE)
        _verify_fsinfo_sector(primary_fsinfo, "primary FSInfo")

        if backup_boot_sec == 0 or backup_boot_sec + 1 >= rsvd:
            raise ValueError(f"invalid FAT32 backup boot sector offset {backup_boot_sec}")
        fh.seek((part_lba + backup_boot_sec) * SECTOR_SIZE)
        backup_bpb = fh.read(SECTOR_SIZE)
        if backup_bpb != bpb:
            raise ValueError("FAT32 backup boot sector does not match primary BPB")
        backup_fsinfo = fh.read(SECTOR_SIZE)
        _verify_fsinfo_sector(backup_fsinfo, "backup FSInfo")
        if backup_fsinfo != primary_fsinfo:
            raise ValueError("FAT32 backup FSInfo does not match primary FSInfo")

        fat_byte_len = fat_secs * SECTOR_SIZE
        fat1_offset = (part_lba + rsvd) * SECTOR_SIZE
        fh.seek(fat1_offset)
        fat1 = fh.read(fat_byte_len)
        fat2 = fh.read(fat_byte_len)
        if len(fat1) != fat_byte_len or len(fat2) != fat_byte_len:
            raise ValueError("truncated FAT32 allocation tables")
        if fat1 != fat2:
            raise ValueError("FAT1 and FAT2 allocation tables do not match")
        fat0, fat1_eoc = struct.unpack_from("<II", fat1, 0)
        if (fat0 & 0x0FFFFFFF) != 0x0FFFFFF8 or (fat1_eoc & 0x0FFFFFFF) < 0x0FFFFFF8:
            raise ValueError("corrupt FAT32 reserved entries 0/1")

        # 6. Directory traversal & Payload + Manifest verification
        data_start_lba = part_lba + rsvd + num_fats * fat_secs
        cluster_bytes = spc * SECTOR_SIZE
        root_dir = _read_fat32_chain(fh, fat1, data_start_lba, spc, root_clus, cluster_bytes)
        efi_clus, _ = _find_dir_entry(root_dir, b"EFI        ")
        mal_clus, _ = _find_dir_entry(root_dir, b"MALRYNTH   ")
        efi_dir = _read_fat32_chain(fh, fat1, data_start_lba, spc, efi_clus, cluster_bytes)
        boot_clus, _ = _find_dir_entry(efi_dir, b"BOOT       ")
        boot_dir = _read_fat32_chain(fh, fat1, data_start_lba, spc, boot_clus, cluster_bytes)
        loader_clus, loader_size = _find_dir_entry(boot_dir, b"BOOTX64 EFI")
        mal_dir = _read_fat32_chain(fh, fat1, data_start_lba, spc, mal_clus, cluster_bytes)
        kernel_clus, kernel_size = _find_dir_entry(mal_dir, b"KERNEL  ELF")
        manifest_clus, manifest_size = _find_dir_entry(mal_dir, MANIFEST_FAT_NAME83)

        loader_bytes = _read_fat32_chain(fh, fat1, data_start_lba, spc, loader_clus, loader_size)
        kernel_bytes = _read_fat32_chain(fh, fat1, data_start_lba, spc, kernel_clus, kernel_size)
        manifest_bytes = _read_fat32_chain(
            fh, fat1, data_start_lba, spc, manifest_clus, manifest_size
        )

    manifest = validate_manifest_against_payloads(
        manifest_bytes,
        loader_bytes,
        kernel_bytes,
        repo_root=repo_root,
        expected_boot_abi=expected_boot_abi,
    )

    host_mf = manifest_sidecar_path(safe_image)
    if host_mf.is_file() and host_mf.read_bytes() != manifest_bytes:
        raise ValueError(
            f"host manifest sidecar {host_mf} diverges from embedded /MALRYNTH/MANIFEST.JSN"
        )

    return {
        "image": str(safe_image),
        "layout": "gpt-fat32-esp",
        "size_bytes": actual_size,
        "sha256": actual_sha,
        "loader_sha256": _sha256_bytes(loader_bytes),
        "kernel_sha256": _sha256_bytes(kernel_bytes),
        "manifest_sha256": _sha256_bytes(manifest_bytes),
        "boot_abi_version": manifest["boot_abi_version"],
        "expected_milestone": manifest["expected_milestone"],
        "primary_gpt_ok": True,
        "backup_gpt_ok": True,
        "fat_mirror_ok": True,
        "manifest": manifest,
    }


def verify_mock_image(image: Path, *, repo_root: Path | None = None) -> dict[str, object]:
    """Verify a disposable mock USB image and its GPT/FAT32 ESP + manifest contents if staged."""
    safe_image = validate_safe_image_path(image)
    if not safe_image.is_file():
        raise FileNotFoundError(f"image not found: {safe_image}")
    sidecar = _sidecar_path(safe_image)
    meta = _parse_sidecar(sidecar)

    target = validate_mock_target(meta.get("target", ""))
    actual_size = safe_image.stat().st_size
    if "size_bytes" in meta and int(meta["size_bytes"]) != actual_size:
        raise ValueError(f"size mismatch: expected {meta['size_bytes']}, got {actual_size}")

    actual_sha = _sha256_file(safe_image)
    if meta.get("sha256") != actual_sha:
        raise ValueError(f"image sha256 mismatch: expected {meta.get('sha256')}, got {actual_sha}")

    layout = meta.get("layout", "raw-mock")
    if layout == "gpt-fat32-esp":
        esp_report = verify_bootable_disk_image(safe_image, repo_root=repo_root)
        if esp_report["loader_sha256"] != meta.get("loader_sha256"):
            raise ValueError("staged BOOTX64.EFI hash mismatch against sidecar")
        if esp_report["kernel_sha256"] != meta.get("kernel_sha256"):
            raise ValueError("staged kernel.elf hash mismatch against sidecar")
        if "manifest_sha256" in meta and esp_report["manifest_sha256"] != meta["manifest_sha256"]:
            raise ValueError("staged MANIFEST.JSN hash mismatch against sidecar")
        esp_report["target"] = target
        return esp_report

    return {
        "image": str(safe_image),
        "target": target,
        "layout": layout,
        "size_bytes": actual_size,
        "sha256": actual_sha,
    }
