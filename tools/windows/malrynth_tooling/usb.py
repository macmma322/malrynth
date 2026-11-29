"""Safe USB-image planning with a mock-only backend."""

from __future__ import annotations

import hashlib
from dataclasses import dataclass
from pathlib import Path


@dataclass(frozen=True)
class UsbPlan:
    image: Path
    target: str
    size_bytes: int
    destructive: bool = False


def _sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as image:
        for chunk in iter(lambda: image.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def plan_usb_image(image: Path, target: str, size_mib: int) -> UsbPlan:
    """Build a plan that can target only the mock backend."""
    if not target.startswith("mock://"):
        raise ValueError("only mock:// targets are supported; physical devices are refused")
    if size_mib <= 0:
        raise ValueError("size-mib must be positive")
    return UsbPlan(image=image.resolve(), target=target, size_bytes=size_mib * 1024 * 1024)


def create_mock_image(plan: UsbPlan) -> Path:
    """Create a disposable image and return its SHA-256 sidecar path."""
    plan.image.parent.mkdir(parents=True, exist_ok=True)
    if plan.image.exists():
        raise FileExistsError(f"refusing to overwrite existing image: {plan.image}")
    with plan.image.open("xb") as image:
        image.truncate(plan.size_bytes)
    digest = _sha256_file(plan.image)
    sidecar = plan.image.with_suffix(plan.image.suffix + ".mock-target")
    sidecar.write_text(f"target={plan.target}\nsha256={digest}\n", encoding="utf-8")
    return sidecar
