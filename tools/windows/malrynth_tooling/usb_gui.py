"""Lightweight cross-platform Tkinter GUI prototype for Malrynth USB Creator v2.

Honesty & Safety Contract:
- **Disk Image File (`.img`)** creation and full GPT + Backup GPT + FAT32 + Manifest ABI v3
  verification are active and non-destructive.
- **Physical USB Drive** writes remain **structurally disabled** (`state="disabled"`,
  `PHYSICAL_USB_QUALIFICATION_AUTHORIZED = False`). Host block devices are enumerated strictly
  read-only so developers can inspect exclusion verdicts without risking host disks.
"""

from __future__ import annotations

import json
import os
import queue
import shutil
import struct
import subprocess
import sys
import tempfile
import threading
from datetime import datetime
from pathlib import Path

from .config import MalrynthConfig
from .manifest import build_media_manifest
from .usb import (
    create_mock_image,
    manifest_sidecar_path,
    plan_usb_image,
    verify_bootable_disk_image,
    verify_mock_image,
)
from .usb_backend import (
    CandidateBlockDevice,
    discover_host_block_devices,
    evaluate_device_safety,
)


def _synthetic_self_test_pe_loader() -> bytes:
    buf = bytearray(256)
    buf[0:2] = b"MZ"
    struct.pack_into("<I", buf, 0x3C, 0x80)
    buf[0x80:0x84] = b"PE\x00\x00"
    coff = 0x84
    struct.pack_into("<HH", buf, coff, 0x8664, 1)
    struct.pack_into("<H", buf, coff + 16, 72)
    opt = coff + 20
    struct.pack_into("<H", buf, opt, 0x20B)
    struct.pack_into("<H", buf, opt + 68, 10)
    return bytes(buf)


def _synthetic_self_test_elf_kernel() -> bytes:
    payload = b"MALRYNTH KERNEL ABI-V3 RELEASE\x00\x90"
    buf = bytearray(64 + 56 + len(payload))
    buf[0:4] = b"\x7fELF"
    buf[4] = 2
    buf[5] = 1
    buf[6] = 1
    struct.pack_into("<HH", buf, 0x10, 2, 0x3E)
    struct.pack_into("<Q", buf, 0x18, 0xFFFFFFFF80000000)
    struct.pack_into("<Q", buf, 0x20, 64)
    struct.pack_into("<HHH", buf, 0x34, 64, 56, 1)
    ph = 64
    struct.pack_into("<II", buf, ph, 1, 5)  # PT_LOAD, PF_R | PF_X
    struct.pack_into("<Q", buf, ph + 8, 120)
    struct.pack_into("<Q", buf, ph + 16, 0xFFFFFFFF80000000)
    struct.pack_into("<Q", buf, ph + 24, 0x10000000)
    struct.pack_into("<Q", buf, ph + 32, len(payload))
    struct.pack_into("<Q", buf, ph + 40, len(payload))
    struct.pack_into("<Q", buf, ph + 48, 0x1000)
    buf[120:] = payload
    return bytes(buf)


_DARK_THEME = {
    "background": "#171A1F",
    "surface": "#22262C",
    "elevated": "#2B3037",
    "border": "#3D444D",
    "text": "#E6E9ED",
    "muted": "#A0A9B2",
    "accent": "#8299AD",
    "warning": "#D0B181",
    "success": "#8DB29B",
    "error": "#C97878",
    "focus": "#D0B181",
    "button": "#2B3037",
    "button_hover": "#4E6375",
    "button_pressed": "#6E8497",
    "button_disabled": "#24282E",
    "input": "#1F2329",
    "scroll_trough": "#1D2126",
    "scroll_thumb": "#59636E",
    "active_tab": "#8299AD",
    "icon": "#D0B181",
}

_LIGHT_THEME = {
    "background": "#EEF1F4",
    "surface": "#F8FAFB",
    "elevated": "#FFFFFF",
    "border": "#CAD1D8",
    "text": "#1C242C",
    "muted": "#53616D",
    "accent": "#526C83",
    "warning": "#8A6840",
    "success": "#46705B",
    "error": "#9B3D3D",
    "focus": "#8A6840",
    "button": "#FFFFFF",
    "button_hover": "#DCE5EC",
    "button_pressed": "#B8C8D4",
    "button_disabled": "#E4E8EC",
    "input": "#FFFFFF",
    "scroll_trough": "#E2E7EB",
    "scroll_thumb": "#9BA8B3",
    "active_tab": "#526C83",
    "icon": "#8A6840",
}

OPERATION_STATES = ("idle", "validating", "creating", "verifying", "completed", "failed")
ICON_GLYPHS = {
    "logo": "M",
    "usb": "▣",
    "folder": "▱",
    "drive": "▤",
    "diagnostic": "⌁",
    "success": "✓",
    "warning": "!",
    "error": "×",
}


def get_theme_tokens(theme: str) -> dict[str, str]:
    """Return a copied token palette for the requested presentation theme."""
    normalized = theme.strip().lower()
    if normalized == "light":
        return dict(_LIGHT_THEME)
    return dict(_DARK_THEME)


def format_capacity(size_bytes: int | None) -> str:
    """Format a device capacity without turning an unknown value into a false zero."""
    if size_bytes is None or size_bytes <= 0:
        return "Unknown"
    mib = size_bytes / (1024 * 1024)
    if mib < 1024:
        return f"{mib:.0f} MiB"
    return f"{mib / 1024:.1f} GiB"


def format_mount_state(mounted_paths: tuple[str, ...] | None) -> str:
    """Describe mount evidence without conflating unavailable data with an empty list."""
    if mounted_paths is None:
        return "Unknown"
    if not mounted_paths:
        return "Unmounted"
    return f"Mounted: {', '.join(mounted_paths)}"


def format_log_entry(message: str, *, timestamp: str | None = None, severity: str = "info") -> str:
    """Format a stable, copyable diagnostic line for the visible log."""
    stamp = timestamp or datetime.now().astimezone().strftime("%H:%M:%S")
    return f"{stamp}  •  {severity.strip().upper()}  {message}"


class MalrynthUsbCreatorApp:
    """Tkinter controller and view for safe `.img` media creation and read-only device inspection."""

    def __init__(
        self,
        root,
        *,
        repo_root: Path | None = None,
        show_dialogs: bool = True,
    ) -> None:
        import tkinter as tk
        from tkinter import ttk

        self.tk = tk
        self.ttk = ttk
        self.root = root
        self.cfg = MalrynthConfig(repo_root)
        self.show_dialogs = show_dialogs
        self.last_candidates: list[CandidateBlockDevice] = []
        self.last_created_sidecar: Path | None = None
        self.last_verify_report: dict[str, object] | None = None
        self._operation_queue: queue.Queue[tuple[str, str, object]] = queue.Queue()
        self._operation_running = False
        self._confirmed_signature: tuple[str, ...] | None = None
        self._trace_handles: list[tuple[object, str]] = []
        self._operation_name: str | None = None
        self._operation_stage: str = "idle"
        self._logo_animation_job = None
        self._logo_phase = 0
        self._device_rows: dict[str, tuple[CandidateBlockDevice, object]] = {}
        self._log_entries: list[str] = []

        self.root.title("MALRYNTH USB Creator v2")
        self.root.geometry("1100x760")
        self.root.minsize(900, 640)

        self.mode_var = tk.StringVar(value="disk_image")
        self.esp_dir_var = tk.StringVar(value=str(self.cfg.esp_dir))
        self.image_path_var = tk.StringVar(value=str(self.cfg.build_dir / "malrynth-esp.img"))
        self.size_mib_var = tk.StringVar(value="64")
        self.mock_target_var = tk.StringVar(value="mock://gui-disk-image")
        self.confirm_var = tk.BooleanVar(value=False)
        self.progress_var = tk.DoubleVar(value=0.0)
        self.preview_var = tk.StringVar(value="")
        self.theme_var = tk.StringVar(value="System")
        self.motion_var = tk.BooleanVar(value=os.environ.get("MALRYNTH_REDUCED_MOTION") == "1")
        self.operation_state_var = tk.StringVar(value="idle")
        self.operation_detail_var = tk.StringVar(value="Ready for review")
        self.operation_status_var = tk.StringVar(value="Idle")
        self.log_wrap_var = tk.BooleanVar(value=True)

        self._build_widgets()
        self._apply_theme()
        self.refresh_candidates()
        self.refresh_manifest_summary()
        self._update_operation_preview()

    def _build_widgets(self) -> None:
        tk = self.tk
        ttk = self.ttk

        outer = ttk.Frame(self.root, padding=(18, 14, 18, 16))
        outer.pack(fill=tk.BOTH, expand=True)

        header = ttk.Frame(outer)
        header.pack(fill=tk.X, pady=(0, 12))
        self.logo_canvas = tk.Canvas(header, width=42, height=42, highlightthickness=0, takefocus=0)
        self.logo_canvas.pack(side=tk.LEFT, padx=(0, 10))
        brand = ttk.Frame(header)
        brand.pack(side=tk.LEFT, fill=tk.X, expand=True)
        ttk.Label(brand, text="MALRYNTH", style="Brand.TLabel").pack(anchor=tk.W)
        ttk.Label(brand, text="USB CREATOR v2  /  SAFE MEDIA WORKBENCH", style="Muted.TLabel").pack(anchor=tk.W)
        controls = ttk.Frame(header)
        controls.pack(side=tk.RIGHT, anchor=tk.N)
        ttk.Label(controls, text="Theme", style="Muted.TLabel").pack(side=tk.LEFT, padx=(0, 6))
        self.theme_selector = ttk.Combobox(
            controls,
            textvariable=self.theme_var,
            values=("System", "Dark", "Light"),
            state="readonly",
            width=10,
        )
        self.theme_selector.pack(side=tk.LEFT)
        self.theme_selector.bind("<<ComboboxSelected>>", self._on_theme_changed)
        self.motion_check = ttk.Checkbutton(
            controls,
            text="Reduce motion",
            variable=self.motion_var,
            command=self._on_motion_changed,
            style="Header.TCheckbutton",
        )
        self.motion_check.pack(side=tk.LEFT, padx=(14, 0))

        ttk.Label(
            outer,
            text="Create an isolated disk image, inspect host media, and verify the resulting boot layout.",
            style="Intro.TLabel",
        ).pack(anchor=tk.W, pady=(0, 10))

        self.main_notebook = ttk.Notebook(outer)
        self.main_notebook.pack(fill=tk.BOTH, expand=True)
        create_tab = ttk.Frame(self.main_notebook, padding=12)
        hardware_tab = ttk.Frame(self.main_notebook, padding=12)
        details_tab = ttk.Frame(self.main_notebook, padding=12)
        self.main_notebook.add(create_tab, text="Create media")
        self.main_notebook.add(hardware_tab, text="Hardware")
        self.main_notebook.add(details_tab, text="Diagnostics")

        mode_card = ttk.LabelFrame(create_tab, text="Target mode", padding=12)
        mode_card.pack(fill=tk.X, pady=(0, 10))
        self.disk_image_radio = ttk.Radiobutton(
            mode_card,
            text="Disk image file (.img)",
            variable=self.mode_var,
            value="disk_image",
        )
        self.disk_image_radio.grid(row=0, column=0, sticky=tk.W, padx=(0, 18))
        self.physical_mode_radio = ttk.Radiobutton(
            mode_card,
            text="Physical USB drive (locked)",
            variable=self.mode_var,
            value="physical_usb",
            state="disabled",
        )
        self.physical_mode_radio.grid(row=0, column=1, sticky=tk.W)
        self.write_physical_button = ttk.Button(
            mode_card,
            text="Write physical USB (locked)",
            state="disabled",
        )
        self.write_physical_button.grid(row=0, column=2, sticky=tk.W, padx=(12, 0))
        self.physical_lock_badge = ttk.Label(
            mode_card,
            text="Physical Writes Locked",
            style="Warning.TLabel",
        )
        self.physical_lock_badge.grid(row=0, column=3, sticky=tk.E, padx=(12, 0))
        mode_card.columnconfigure(3, weight=1)

        source_card = ttk.LabelFrame(create_tab, text="Source artifact", padding=12)
        source_card.pack(fill=tk.X, pady=(0, 10))
        ttk.Label(source_card, text="Staged ESP directory", style="Section.TLabel").grid(row=0, column=0, sticky=tk.W)
        self.esp_entry = ttk.Entry(source_card, textvariable=self.esp_dir_var)
        self.esp_entry.grid(row=0, column=1, sticky=tk.EW, padx=(10, 8))
        ttk.Button(source_card, text="Browse", command=self._browse_esp_dir).grid(row=0, column=2, padx=(0, 6))
        ttk.Button(source_card, text="Inspect", command=self.refresh_manifest_summary).grid(row=0, column=3)
        source_card.columnconfigure(1, weight=1)

        destination_card = ttk.LabelFrame(create_tab, text="Destination", padding=12)
        destination_card.pack(fill=tk.X, pady=(0, 10))
        ttk.Label(destination_card, text="Output image path", style="Section.TLabel").grid(row=0, column=0, sticky=tk.W)
        self.image_entry = ttk.Entry(destination_card, textvariable=self.image_path_var)
        self.image_entry.grid(row=0, column=1, sticky=tk.EW, padx=(10, 8))
        ttk.Button(destination_card, text="Save as", command=self._browse_image_path).grid(row=0, column=2, padx=(0, 18))
        ttk.Label(destination_card, text="Size", style="Section.TLabel").grid(row=0, column=3, sticky=tk.W)
        self.size_entry = ttk.Entry(destination_card, textvariable=self.size_mib_var, width=9)
        self.size_entry.grid(row=0, column=4, sticky=tk.W)
        ttk.Label(destination_card, text="MiB", style="Muted.TLabel").grid(row=0, column=5, sticky=tk.W, padx=(6, 0))
        destination_card.columnconfigure(1, weight=1)

        summary_card = ttk.LabelFrame(create_tab, text="Integrity summary", padding=12)
        summary_card.pack(fill=tk.X, pady=(0, 10))
        self.manifest_text = tk.Text(summary_card, height=3, wrap=tk.WORD, state=tk.DISABLED)
        summary_scroll = ttk.Scrollbar(summary_card, orient=tk.VERTICAL, command=self.manifest_text.yview, style="Thin.Vertical.TScrollbar")
        self.manifest_text.configure(yscrollcommand=summary_scroll.set)
        self.manifest_text.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        summary_scroll.pack(side=tk.RIGHT, fill=tk.Y)

        operation_card = ttk.LabelFrame(create_tab, text="Review and run", padding=12)
        operation_card.pack(fill=tk.X)
        state_row = ttk.Frame(operation_card)
        state_row.pack(fill=tk.X, pady=(0, 7))
        self.operation_icon = ttk.Label(state_row, text=ICON_GLYPHS["logo"], style="OperationIcon.TLabel")
        self.operation_icon.pack(side=tk.LEFT, padx=(0, 8))
        state_text = ttk.Frame(state_row)
        state_text.pack(side=tk.LEFT, fill=tk.X, expand=True)
        self.operation_status_label = ttk.Label(state_text, textvariable=self.operation_status_var, style="OperationStatus.TLabel")
        self.operation_status_label.pack(anchor=tk.W)
        self.operation_detail_label = ttk.Label(state_text, textvariable=self.operation_detail_var, style="Muted.TLabel")
        self.operation_detail_label.pack(anchor=tk.W)
        self.stage_labels: dict[str, object] = {}
        for stage, label in (("validating", "Validate"), ("creating", "Create"), ("verifying", "Verify")):
            stage_label = ttk.Label(state_row, text=label, style="StageIdle.TLabel")
            stage_label.pack(side=tk.LEFT, padx=(8, 0))
            self.stage_labels[stage] = stage_label
        ttk.Label(operation_card, textvariable=self.preview_var, style="Muted.TLabel", wraplength=950).pack(anchor=tk.W)
        self.confirm_check = ttk.Checkbutton(
            operation_card,
            text="Confirm this isolated .img creation plan",
            variable=self.confirm_var,
            command=self._on_confirm_toggled,
        )
        self.confirm_check.pack(anchor=tk.W, pady=(8, 8))
        action_row = ttk.Frame(operation_card)
        action_row.pack(fill=tk.X)
        self.create_img_button = ttk.Button(action_row, text="Create .img", style="Primary.TButton", command=self.on_create_image)
        self.create_img_button.pack(side=tk.LEFT, padx=(0, 8))
        self.verify_img_button = ttk.Button(action_row, text="Verify image", command=self.on_verify_image)
        self.verify_img_button.pack(side=tk.LEFT, padx=(0, 12))
        self.progress_bar = ttk.Progressbar(action_row, orient=tk.HORIZONTAL, mode="determinate", maximum=100.0, variable=self.progress_var)
        self.progress_bar.pack(side=tk.LEFT, fill=tk.X, expand=True)

        hardware_card = ttk.LabelFrame(hardware_tab, text="Read-only host inventory", padding=12)
        hardware_card.pack(fill=tk.BOTH, expand=True)
        hardware_header = ttk.Frame(hardware_card)
        hardware_header.pack(fill=tk.X, pady=(0, 8))
        self.hardware_count_label = ttk.Label(hardware_header, text="No scan yet", style="Muted.TLabel")
        self.hardware_count_label.pack(side=tk.LEFT)
        ttk.Button(hardware_header, text="Refresh inventory", command=self.refresh_candidates).pack(side=tk.RIGHT)
        table_frame = ttk.Frame(hardware_card)
        table_frame.pack(fill=tk.BOTH, expand=True)
        cols = ("os_path", "bus", "removable", "capacity", "mounts", "badge", "reason")
        self.device_tree = ttk.Treeview(table_frame, columns=cols, show="headings", height=8)
        headings = {
            "os_path": ("Device", 140),
            "bus": ("Bus", 70),
            "removable": ("Removable", 88),
            "capacity": ("Capacity", 94),
            "mounts": ("Mounted paths", 170),
            "badge": ("Status", 170),
            "reason": ("Qualification / exclusion", 360),
        }
        for col, (title, width) in headings.items():
            self.device_tree.heading(col, text=title)
            self.device_tree.column(col, width=width, anchor=tk.W, stretch=col in {"mounts", "reason"})
        device_y = ttk.Scrollbar(table_frame, orient=tk.VERTICAL, command=self.device_tree.yview, style="Thin.Vertical.TScrollbar")
        device_x = ttk.Scrollbar(table_frame, orient=tk.HORIZONTAL, command=self.device_tree.xview, style="Thin.Horizontal.TScrollbar")
        self.device_tree.configure(yscrollcommand=device_y.set, xscrollcommand=device_x.set)
        self.device_tree.bind("<<TreeviewSelect>>", self._on_device_selected)
        self.device_tree.grid(row=0, column=0, sticky="nsew")
        device_y.grid(row=0, column=1, sticky="ns")
        device_x.grid(row=1, column=0, sticky="ew")
        table_frame.rowconfigure(0, weight=1)
        table_frame.columnconfigure(0, weight=1)

        device_detail_card = ttk.LabelFrame(hardware_card, text="Selected device details", padding=8)
        device_detail_card.pack(fill=tk.X, pady=(10, 0))
        detail_header = ttk.Frame(device_detail_card)
        detail_header.pack(fill=tk.X)
        self.hardware_detail_title = ttk.Label(detail_header, text="Select a device", style="Section.TLabel")
        self.hardware_detail_title.pack(side=tk.LEFT)
        self.hardware_detail_text = tk.Text(device_detail_card, height=4, wrap=tk.WORD, state=tk.DISABLED)
        detail_scroll = ttk.Scrollbar(device_detail_card, orient=tk.VERTICAL, command=self.hardware_detail_text.yview, style="Thin.Vertical.TScrollbar")
        self.hardware_detail_text.configure(yscrollcommand=detail_scroll.set)
        self.hardware_detail_text.pack(side=tk.LEFT, fill=tk.BOTH, expand=True, pady=(5, 0))
        detail_scroll.pack(side=tk.RIGHT, fill=tk.Y, pady=(5, 0))

        details_card = ttk.LabelFrame(details_tab, text="Technical details", padding=12)
        details_card.pack(fill=tk.BOTH, expand=True)
        self.details_notebook = ttk.Notebook(details_card)
        self.details_notebook.pack(fill=tk.BOTH, expand=True)
        manifest_tab = ttk.Frame(self.details_notebook, padding=8)
        log_tab = ttk.Frame(self.details_notebook, padding=8)
        self.details_notebook.add(manifest_tab, text="Manifest")
        self.details_notebook.add(log_tab, text="Diagnostic log")
        self.details_manifest_text = tk.Text(manifest_tab, wrap=tk.WORD, state=tk.DISABLED)
        details_manifest_scroll = ttk.Scrollbar(manifest_tab, orient=tk.VERTICAL, command=self.details_manifest_text.yview, style="Thin.Vertical.TScrollbar")
        self.details_manifest_text.configure(yscrollcommand=details_manifest_scroll.set)
        self.details_manifest_text.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        details_manifest_scroll.pack(side=tk.RIGHT, fill=tk.Y)
        log_toolbar = ttk.Frame(log_tab)
        log_toolbar.pack(fill=tk.X, pady=(0, 6))
        ttk.Label(log_toolbar, text="Operations and validation events", style="Muted.TLabel").pack(side=tk.LEFT)
        self.log_wrap_check = ttk.Checkbutton(log_toolbar, text="Wrap", variable=self.log_wrap_var, command=self._on_log_wrap_changed, style="Toolbar.TCheckbutton")
        self.log_wrap_check.pack(side=tk.RIGHT, padx=(8, 0))
        self.clear_log_button = ttk.Button(log_toolbar, text="Clear", style="Ghost.TButton", command=self.clear_log)
        self.clear_log_button.pack(side=tk.RIGHT, padx=(8, 0))
        self.copy_log_button = ttk.Button(log_toolbar, text="Copy log", command=self.copy_log)
        self.copy_log_button.pack(side=tk.RIGHT)
        self.log_text = tk.Text(log_tab, height=8, wrap=tk.WORD, state=tk.DISABLED)
        log_scroll = ttk.Scrollbar(log_tab, orient=tk.VERTICAL, command=self.log_text.yview, style="Thin.Vertical.TScrollbar")
        self.log_text.configure(yscrollcommand=log_scroll.set)
        self.log_text.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        log_scroll.pack(side=tk.RIGHT, fill=tk.Y)

        for variable in (self.mode_var, self.esp_dir_var, self.image_path_var, self.size_mib_var, self.mock_target_var):
            self._trace_handles.append((variable, variable.trace_add("write", self._on_plan_variable_changed)))

    def _resolve_theme(self) -> str:
        selected = self.theme_var.get().strip().lower()
        if selected == "light":
            return "Light"
        if selected == "dark":
            return "Dark"
        try:
            import winreg

            with winreg.OpenKey(
                winreg.HKEY_CURRENT_USER,
                r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
            ) as key:
                uses_light_theme = winreg.QueryValueEx(key, "AppsUseLightTheme")[0]
            return "Light" if int(uses_light_theme) == 1 else "Dark"
        except (ImportError, OSError, TypeError, ValueError):
            pass
        return "Dark"

    def _apply_theme(self) -> None:
        style = self.ttk.Style(self.root)
        try:
            style.theme_use("clam")
        except self.tk.TclError:
            pass
        colors = get_theme_tokens(self._resolve_theme())
        self._colors = colors
        self.root.configure(bg=colors["background"])
        self.root.option_add("*TCombobox*Listbox.background", colors["elevated"])
        self.root.option_add("*TCombobox*Listbox.foreground", colors["text"])
        self.root.option_add("*TCombobox*Listbox.selectBackground", colors["accent"])
        self.root.option_add("*TCombobox*Listbox.selectForeground", "#FFFFFF")
        style.configure("TFrame", background=colors["background"])
        style.configure("Surface.TFrame", background=colors["surface"])
        style.configure("TLabel", background=colors["background"], foreground=colors["text"])
        style.configure("Intro.TLabel", background=colors["background"], foreground=colors["muted"], font=("Segoe UI", 10))
        style.configure("Muted.TLabel", background=colors["background"], foreground=colors["muted"])
        style.configure("Brand.TLabel", background=colors["background"], foreground=colors["text"], font=("Segoe UI", 18, "bold"))
        style.configure("Section.TLabel", background=colors["surface"], foreground=colors["text"])
        style.configure("Warning.TLabel", background=colors["surface"], foreground=colors["warning"], font=("Segoe UI", 9, "bold"))
        style.configure("Icon.TLabel", background=colors["surface"], foreground=colors["icon"], font=("Segoe UI Symbol", 14, "bold"))
        style.configure("OperationIcon.TLabel", background=colors["surface"], foreground=colors["accent"], font=("Segoe UI", 16, "bold"))
        style.configure("OperationStatus.TLabel", background=colors["surface"], foreground=colors["text"], font=("Segoe UI", 10, "bold"))
        style.configure("StageIdle.TLabel", background=colors["surface"], foreground=colors["muted"], font=("Segoe UI", 8, "bold"))
        style.configure("StageActive.TLabel", background=colors["surface"], foreground=colors["accent"], font=("Segoe UI", 8, "bold"))
        style.configure("StageDone.TLabel", background=colors["surface"], foreground=colors["success"], font=("Segoe UI", 8, "bold"))
        style.configure("StageFailed.TLabel", background=colors["surface"], foreground=colors["error"], font=("Segoe UI", 8, "bold"))
        style.configure("Header.TCheckbutton", background=colors["background"], foreground=colors["muted"], focuscolor=colors["focus"])
        style.configure("Toolbar.TCheckbutton", background=colors["background"], foreground=colors["muted"], focuscolor=colors["focus"])
        style.configure("TLabelframe", background=colors["surface"], foreground=colors["muted"], bordercolor=colors["border"], borderwidth=1)
        style.configure("TLabelframe.Label", background=colors["surface"], foreground=colors["muted"])
        style.configure("TButton", background=colors["button"], foreground=colors["text"], bordercolor=colors["border"], borderwidth=1, focusthickness=2, focuscolor=colors["focus"], padding=(12, 6))
        style.map("TButton", background=[("pressed", colors["button_pressed"]), ("active", colors["button_hover"]), ("disabled", colors["button_disabled"])], foreground=[("disabled", colors["muted"])], bordercolor=[("focus", colors["focus"])])
        style.configure("Primary.TButton", background=colors["accent"], foreground="#FFFFFF", borderwidth=0, focusthickness=2, focuscolor=colors["focus"], padding=(14, 7))
        style.map("Primary.TButton", background=[("pressed", colors["button_pressed"]), ("active", colors["button_hover"]), ("disabled", colors["button_disabled"])], foreground=[("disabled", colors["muted"])])
        style.configure("Ghost.TButton", background=colors["surface"], foreground=colors["muted"], borderwidth=0, focusthickness=2, focuscolor=colors["focus"], padding=(8, 4))
        style.map("Ghost.TButton", background=[("pressed", colors["elevated"]), ("active", colors["elevated"]), ("disabled", colors["surface"])], foreground=[("active", colors["text"]), ("disabled", colors["muted"])])
        style.configure("Danger.TButton", background=colors["error"], foreground="#FFFFFF", borderwidth=0, focusthickness=2, focuscolor=colors["focus"], padding=(12, 6))
        style.configure("TRadiobutton", background=colors["surface"], foreground=colors["text"], focuscolor=colors["focus"])
        style.configure("TCheckbutton", background=colors["surface"], foreground=colors["text"], focuscolor=colors["focus"])
        style.configure("TEntry", fieldbackground=colors["input"], foreground=colors["text"], bordercolor=colors["border"], insertcolor=colors["text"], padding=(7, 5))
        style.map("TEntry", bordercolor=[("focus", colors["focus"])])
        style.configure("TCombobox", fieldbackground=colors["input"], background=colors["button"], foreground=colors["text"], bordercolor=colors["border"], arrowsize=14, padding=(7, 4))
        style.map("TCombobox", fieldbackground=[("readonly", colors["input"])], foreground=[("readonly", colors["text"])], bordercolor=[("focus", colors["focus"])])
        style.configure("Treeview", background=colors["elevated"], fieldbackground=colors["elevated"], foreground=colors["text"], bordercolor=colors["border"], rowheight=28)
        style.configure("Treeview.Heading", background=colors["surface"], foreground=colors["muted"], bordercolor=colors["border"])
        style.map("Treeview", background=[("selected", colors["accent"])], foreground=[("selected", "#FFFFFF")])
        style.configure("TNotebook", background=colors["background"], borderwidth=0, tabmargins=(0, 0, 0, 0))
        style.configure("TNotebook.Tab", background=colors["surface"], foreground=colors["muted"], borderwidth=0, padding=(14, 8))
        style.map("TNotebook.Tab", background=[("selected", colors["elevated"]), ("active", colors["button_hover"])], foreground=[("selected", colors["text"]), ("active", colors["text"])])
        style.configure("Thin.Vertical.TScrollbar", background=colors["scroll_thumb"], troughcolor=colors["scroll_trough"], bordercolor=colors["scroll_trough"], arrowcolor=colors["muted"], arrowsize=8, width=9)
        style.configure("Thin.Horizontal.TScrollbar", background=colors["scroll_thumb"], troughcolor=colors["scroll_trough"], bordercolor=colors["scroll_trough"], arrowcolor=colors["muted"], arrowsize=8, width=9)
        style.map("Thin.Vertical.TScrollbar", background=[("active", colors["accent"])])
        style.map("Thin.Horizontal.TScrollbar", background=[("active", colors["accent"])])
        style.configure("Horizontal.TProgressbar", background=colors["accent"], troughcolor=colors["scroll_trough"], bordercolor=colors["border"], thickness=6)
        style.configure("Treeview", borderwidth=0)
        if hasattr(self, "device_tree"):
            self.device_tree.tag_configure("excluded", foreground=colors["muted"])
            self.device_tree.tag_configure("locked", foreground=colors["warning"])
        self._draw_logo()
        for widget in (self.manifest_text, self.details_manifest_text, self.hardware_detail_text, self.log_text):
            widget.configure(
                bg=colors["elevated"],
                fg=colors["text"],
                insertbackground=colors["focus"],
                selectbackground=colors["accent"],
                selectforeground="#FFFFFF",
                highlightbackground=colors["border"],
                highlightcolor=colors["focus"],
                highlightthickness=1,
            )
        if hasattr(self, "log_text"):
            for severity, color in (("info", colors["muted"]), ("success", colors["success"]), ("warning", colors["warning"]), ("error", colors["error"])):
                self.log_text.tag_configure(f"severity-{severity}", foreground=color)

    def _draw_logo(self) -> None:
        canvas = self.logo_canvas
        colors = self._colors
        canvas.configure(bg=colors["background"])
        canvas.delete("all")
        accent = colors["warning"] if self._logo_phase else colors["accent"]
        canvas.create_polygon(21, 3, 38, 12, 38, 30, 21, 39, 4, 30, 4, 12, fill=colors["surface"], outline=colors["border"], width=1)
        canvas.create_line(11, 27, 11, 15, 16, 22, 21, 12, 26, 22, 31, 15, 31, 27, fill=accent, width=2, joinstyle="round")
        canvas.create_line(13, 30, 29, 30, fill=colors["border"], width=1)

    def _on_motion_changed(self) -> None:
        if self._operation_running:
            if self.motion_var.get():
                self.progress_bar.stop()
            elif self.progress_bar.cget("mode") == "indeterminate":
                self.progress_bar.start(80)

    def _animate_logo(self) -> None:
        if not self._operation_running or self.motion_var.get():
            self._logo_animation_job = None
            self._draw_logo()
            return
        self._logo_phase = 1 - self._logo_phase
        self._draw_logo()
        self._logo_animation_job = self.root.after(720, self._animate_logo)

    def _stop_logo_animation(self) -> None:
        if self._logo_animation_job is not None:
            try:
                self.root.after_cancel(self._logo_animation_job)
            except self.tk.TclError:
                pass
            self._logo_animation_job = None
        self._logo_phase = 0
        self._draw_logo()

    def _set_operation_state(self, state: str, detail: str) -> None:
        if state not in OPERATION_STATES:
            state = "failed"
        self._operation_stage = state
        status_text = {
            "idle": "Idle",
            "validating": "Validating",
            "creating": "Creating image",
            "verifying": "Verifying image",
            "completed": "Completed",
            "failed": "Failed",
        }[state]
        self.operation_state_var.set(state)
        self.operation_status_var.set(status_text)
        self.operation_detail_var.set(detail)
        style_name = {
            "completed": "StageDone.TLabel",
            "failed": "StageFailed.TLabel",
            "idle": "StageIdle.TLabel",
        }.get(state, "StageActive.TLabel")
        for stage, label in self.stage_labels.items():
            if state == "idle":
                label.configure(text=stage.title(), style="StageIdle.TLabel")
            elif state == "failed":
                label.configure(style="StageFailed.TLabel")
            elif stage == state:
                label.configure(text=f"{stage.title()}  •", style="StageActive.TLabel")
            elif stage in {"validating", "creating", "verifying"} and OPERATION_STATES.index(stage) < OPERATION_STATES.index(state):
                label.configure(text=f"{stage.title()}  ✓", style="StageDone.TLabel")
            else:
                label.configure(style=style_name if state in {"completed", "failed"} else "StageIdle.TLabel")
        if state == "completed":
            for stage, label in self.stage_labels.items():
                label.configure(text=f"{stage.title()}  ✓", style="StageDone.TLabel")
        if state == "failed":
            self.operation_icon.configure(text=ICON_GLYPHS["error"], style="StageFailed.TLabel")
        elif state == "completed":
            self.operation_icon.configure(text=ICON_GLYPHS["success"], style="StageDone.TLabel")
        elif state == "idle":
            self.operation_icon.configure(text=ICON_GLYPHS["logo"], style="OperationIcon.TLabel")
        else:
            self.operation_icon.configure(text=ICON_GLYPHS["logo"], style="OperationIcon.TLabel")

    def _on_log_wrap_changed(self) -> None:
        self.log_text.configure(wrap=self.tk.WORD if self.log_wrap_var.get() else self.tk.NONE)

    def _on_theme_changed(self, _event=None) -> None:
        self._apply_theme()

    def _plan_signature(self) -> tuple[str, ...]:
        return (
            self.mode_var.get().strip(),
            self.esp_dir_var.get().strip(),
            self.image_path_var.get().strip(),
            self.size_mib_var.get().strip(),
            self.mock_target_var.get().strip(),
        )

    def _on_plan_variable_changed(self, *_args) -> None:
        current = self._plan_signature()
        if self._confirmed_signature is not None and current != self._confirmed_signature:
            self._confirmed_signature = None
            if self.confirm_var.get():
                self.confirm_var.set(False)
        if not self._operation_running and self._operation_stage in {"completed", "failed"}:
            self._set_operation_state("idle", "The plan changed and needs a fresh review")
        self._update_operation_preview()

    def _on_confirm_toggled(self) -> None:
        self._confirmed_signature = self._plan_signature() if self.confirm_var.get() else None

    def _set_operation_running(self, running: bool) -> None:
        self._operation_running = running
        state = "disabled" if running else "normal"
        self.create_img_button.configure(state=state)
        self.verify_img_button.configure(state=state)
        self.confirm_check.configure(state=state)
        if not running:
            self._stop_logo_animation()

    def _queue_operation_stage(self, name: str, state: str, detail: str) -> None:
        self._operation_queue.put(("stage", name, (state, detail)))

    def _start_background_operation(self, name: str, operation) -> bool:
        self._operation_name = name
        self._set_operation_running(True)
        self._set_operation_state("validating", "Checking paths, artifacts and the current confirmation plan")
        self.progress_var.set(0.0)
        self.progress_bar.configure(mode="indeterminate")
        if not self.motion_var.get():
            self.progress_bar.start(80)
            if self._logo_animation_job is None:
                self._logo_animation_job = self.root.after(720, self._animate_logo)

        def worker() -> None:
            try:
                self._operation_queue.put((name, "success", operation(self._queue_operation_stage)))
            except Exception as exc:
                self._operation_queue.put((name, "error", exc))

        threading.Thread(target=worker, name=f"malrynth-{name}", daemon=True).start()
        self.root.after(80, self._poll_operation_queue)
        return True

    def _poll_operation_queue(self) -> None:
        try:
            name, status, payload = self._operation_queue.get_nowait()
        except queue.Empty:
            if self._operation_running:
                self.root.after(80, self._poll_operation_queue)
            return
        if name == "stage":
            operation_name, stage_payload = status, payload
            state, detail = stage_payload
            self._set_operation_state(state, detail)
            if self._operation_running:
                self.root.after(40, self._poll_operation_queue)
            return
        self.progress_bar.stop()
        self.progress_bar.configure(mode="determinate")
        self._set_operation_running(False)
        if status == "success":
            self.progress_var.set(100.0)
            self._set_operation_state("completed", "The operation finished and the result is ready to inspect")
            self._handle_operation_success(name, payload)
        else:
            self.progress_var.set(0.0)
            self._set_operation_state("failed", "Review the diagnostic log for the validation or backend error")
            self._handle_operation_error(name, payload)

    def _handle_operation_success(self, name: str, payload: object) -> None:
        if name == "create":
            plan, sidecar = payload
            self.last_created_sidecar = sidecar
            self.log(f"CREATED: {plan.image} ({plan.size_bytes} bytes)", severity="success")
            self.log(f"MANIFEST: {manifest_sidecar_path(plan.image)}", severity="info")
            self.log(f"SIDECAR:  {sidecar}", severity="info")
            return
        report = payload
        self.last_verify_report = report
        self.log(
            f"VERIFIED: {report['image']} | layout={report['layout']} | ABI v{report.get('boot_abi_version')} | "
            f"Primary+Backup GPT OK | FAT1==FAT2 OK | sha256={str(report['sha256'])[:16]}...",
            severity="success",
        )

    def _handle_operation_error(self, name: str, exc: object) -> None:
        message = str(exc)
        if name == "create":
            self.log(f"ERROR creating image: {message}", severity="error")
            title = "Image Creation Failed"
        else:
            self.log(f"VERIFY FAILED: {message}", severity="error")
            title = "Image Verification Failed"
        if self.show_dialogs:
            from tkinter import messagebox
            messagebox.showerror(title, message)

    def log(self, message: str, *, severity: str | None = None) -> None:
        tk = self.tk
        if severity is None:
            upper = message.upper()
            if upper.startswith(("ERROR", "FAIL", "VERIFY FAILED")):
                severity = "error"
            elif upper.startswith(("REFUSED", "WARN")):
                severity = "warning"
            elif upper.startswith(("CREATED", "VERIFIED", "OK", "SUCCESS")):
                severity = "success"
            else:
                severity = "info"
        entry = format_log_entry(message, severity=severity)
        self._log_entries.append(entry)
        self.log_text.configure(state=tk.NORMAL)
        tag = f"severity-{severity}"
        self.log_text.tag_configure(tag, foreground={"info": self._colors["muted"], "success": self._colors["success"], "warning": self._colors["warning"], "error": self._colors["error"]}.get(severity, self._colors["text"]))
        self.log_text.insert(tk.END, entry + "\n", tag)
        self.log_text.see(tk.END)
        self.log_text.configure(state=tk.DISABLED)

    def copy_log(self) -> None:
        content = "\n".join(self._log_entries).strip()
        self.root.clipboard_clear()
        self.root.clipboard_append(content)
        self.log("Diagnostic log copied to the clipboard.", severity="info")

    def clear_log(self) -> None:
        self._log_entries.clear()
        self.log_text.configure(state=self.tk.NORMAL)
        self.log_text.delete("1.0", self.tk.END)
        self.log_text.configure(state=self.tk.DISABLED)
        self._set_operation_state(self._operation_stage, self.operation_detail_var.get())

    def _on_device_selected(self, _event=None) -> None:
        selection = self.device_tree.selection()
        if not selection:
            self.hardware_detail_title.configure(text="Select a device")
            self._set_hardware_detail("Select a row to inspect the full read-only qualification evidence.")
            return
        device, decision = self._device_rows[selection[0]]
        icon = ICON_GLYPHS["usb"] if device.bus.lower() == "usb" else ICON_GLYPHS["drive"]
        self.hardware_detail_title.configure(text=f"{icon}  {device.os_path}  /  {device.model or 'Unnamed device'}")
        reason_lines = "\n".join(f"• {reason}" for reason in decision.reasons) or "• No failed qualification gates"
        self._set_hardware_detail(
            f"Bus {device.bus.upper()}   Capacity {format_capacity(device.size_bytes)}   "
            f"Removable {'Yes' if device.removable else 'No'}   Mounts {format_mount_state(device.mounted_paths)}\n"
            f"Qualification {'eligible candidate' if decision.eligible_hardware_candidate else 'excluded'}   "
            f"Physical writes {'permitted' if decision.write_permitted else 'locked'}\n"
            f"{reason_lines}"
        )

    def _set_hardware_detail(self, content: str) -> None:
        self.hardware_detail_text.configure(state=self.tk.NORMAL)
        self.hardware_detail_text.delete("1.0", self.tk.END)
        self.hardware_detail_text.insert(self.tk.END, content)
        self.hardware_detail_text.configure(state=self.tk.DISABLED)

    def _set_manifest_display(self, content: str) -> None:
        tk = self.tk
        for widget in (self.manifest_text, self.details_manifest_text):
            widget.configure(state=tk.NORMAL)
            widget.delete("1.0", tk.END)
            widget.insert(tk.END, content)
            widget.configure(state=tk.DISABLED)

    def _update_operation_preview(self) -> None:
        img = self.image_path_var.get().strip() or "(choose an output path)"
        mib = self.size_mib_var.get().strip() or "?"
        esp = self.esp_dir_var.get().strip() or "(choose a staged ESP)"
        self.preview_var.set(
            f"Plan  /  {mib} MiB GPT + FAT32 ESP  /  output {img}  /  source {esp}  /  physical writes locked"
        )

    def _browse_esp_dir(self) -> None:
        from tkinter import filedialog
        selected = filedialog.askdirectory(initialdir=self.esp_dir_var.get() or str(self.cfg.root))
        if selected:
            self.esp_dir_var.set(selected)
            self.refresh_manifest_summary()

    def _browse_image_path(self) -> None:
        from tkinter import filedialog
        selected = filedialog.asksaveasfilename(
            defaultextension=".img",
            filetypes=[("Raw GPT Disk Image", "*.img"), ("All Files", "*.*")],
        )
        if selected:
            self.image_path_var.set(selected)

    def refresh_candidates(self) -> None:
        for item in self.device_tree.get_children():
            self.device_tree.delete(item)
        self._device_rows.clear()

        self.last_candidates = discover_host_block_devices()
        for index, dev in enumerate(self.last_candidates):
            decision = evaluate_device_safety(dev)
            if "system_disk_exclusion" in decision.failed_gates:
                badge = "Excluded / system disk"
            elif "usb_removable_transport" in decision.failed_gates:
                badge = "Excluded / internal"
            elif "capacity_bounds" in decision.failed_gates:
                badge = "Excluded / capacity"
            else:
                badge = "Physical writes locked"
            reason = decision.reasons[0] if decision.reasons else "Physical writes locked"
            mounts = format_mount_state(dev.mounted_paths)
            icon = ICON_GLYPHS["usb"] if dev.bus.lower() == "usb" else ICON_GLYPHS["drive"]
            row_id = f"device-{index}"
            self._device_rows[row_id] = (dev, decision)
            self.device_tree.insert(
                "",
                self.tk.END,
                iid=row_id,
                tags=("locked" if not decision.write_permitted else "excluded",),
                values=(
                    f"{icon}  {dev.os_path}",
                    dev.bus.upper(),
                    "Yes" if dev.removable else "No",
                    format_capacity(dev.size_bytes),
                    mounts,
                    badge,
                    reason,
                ),
            )
        self.hardware_count_label.configure(text=f"{len(self.last_candidates)} device(s) inspected  /  read-only scan")
        self.log(
            f"Read-only scan inspected {len(self.last_candidates)} host block device(s); physical writes remain locked.",
            severity="info",
        )
        if self.last_candidates:
            first = next(iter(self._device_rows))
            self.device_tree.selection_set(first)
            self._on_device_selected()
        else:
            self._on_device_selected()

    def refresh_manifest_summary(self) -> bool:
        self._update_operation_preview()
        esp = Path(self.esp_dir_var.get().strip())
        loader = esp / "EFI" / "BOOT" / "BOOTX64.EFI"
        kernel = esp / "malrynth" / "kernel.elf"
        if not loader.is_file() or not kernel.is_file():
            self._set_manifest_display(
                f"ESP artifacts are not staged at {esp}.\n\n"
                "Run ./tools/build or python tools/windows/malrynth.py build first.\n\n"
                f"Expected\n  {loader}\n  {kernel}"
            )
            return False
        try:
            manifest = build_media_manifest(loader.read_bytes(), kernel.read_bytes(), repo_root=self.cfg.root)
            art = manifest["artifacts"]
            assert isinstance(art, dict)
            l_art = art["loader"]
            k_art = art["kernel"]
            assert isinstance(l_art, dict) and isinstance(k_art, dict)
            markers = ", ".join(manifest["stage_required_markers"])
            summary = (
                f"Manifest schema v{manifest['schema_version']}  /  kernel {manifest['kernel_version']} ({manifest['build_profile']})  /  "
                f"boot ABI v{manifest['boot_abi_version']}  /  commit {str(manifest['build_commit'])[:12]}\n\n"
                f"Loader  /EFI/BOOT/BOOTX64.EFI  {l_art['size_bytes']} B  /  PE32+ {l_art['pe_machine']}  /  sha256 {str(l_art['sha256'])[:24]}...\n"
                f"Kernel  /MALRYNTH/KERNEL.ELF  {k_art['size_bytes']} B  /  entry {k_art['elf_entry']}  /  PT_LOAD {k_art['pt_load_count']}  /  "
                f"abi {k_art['abi_identity']}  /  sha256 {str(k_art['sha256'])[:24]}...\n\n"
                f"Expected milestone  {manifest['expected_milestone']}  /  required markers [{markers}]\n"
                "Restrictions  UEFI x86_64 64-bit  /  CR4.LA57==0  /  NX required  /  Secure Boot OFF\n"
                f"Integrity notice  {manifest['integrity_notice']}"
            )
            self._set_manifest_display(summary)
            return True
        except Exception as exc:
            self._set_manifest_display(f"Manifest / ABI validation error\n{exc}")
            self.log(f"FAIL: ESP inspection rejected: {exc}", severity="error")
            return False

    def _create_image_sync(self, on_stage=None):
        img_path = Path(self.image_path_var.get().strip())
        esp_dir = Path(self.esp_dir_var.get().strip())
        size_mib = int(self.size_mib_var.get().strip())
        target = self.mock_target_var.get().strip() or "mock://gui-disk-image"
        if on_stage:
            on_stage("validating", "Checking the staged ESP and output path")
        plan = plan_usb_image(img_path, target, size_mib, esp_dir=esp_dir, repo_root=self.cfg.root)
        if on_stage:
            on_stage("creating", "Writing the isolated GPT + FAT32 image and manifest sidecars")
        sidecar = create_mock_image(plan, repo_root=self.cfg.root)
        return plan, sidecar

    def _verify_image_sync(self, on_stage=None):
        img_path = Path(self.image_path_var.get().strip())
        sidecar = img_path.with_suffix(img_path.suffix + ".mock-target")
        if on_stage:
            on_stage("verifying", "Checking GPT headers, FAT mirrors, artifacts and manifest hashes")
        if sidecar.is_file():
            return verify_mock_image(img_path, repo_root=self.cfg.root)
        return verify_bootable_disk_image(img_path, repo_root=self.cfg.root)

    def on_create_image(self) -> bool:
        self._update_operation_preview()
        if self._operation_running:
            return False
        if self.confirm_var.get() and self._confirmed_signature is None:
            self._confirmed_signature = self._plan_signature()
        if not self.confirm_var.get() or self._confirmed_signature != self._plan_signature():
            msg = "Review the current plan and confirm it before creating a .img file."
            self.log(f"REFUSED: {msg}", severity="warning")
            if self.show_dialogs:
                from tkinter import messagebox
                messagebox.showwarning("Confirmation Required", msg)
            return False
        try:
            int(self.size_mib_var.get().strip())
        except ValueError:
            msg = "Image size must be an integer number of MiB."
            self.log(f"REFUSED: {msg}", severity="warning")
            if self.show_dialogs:
                from tkinter import messagebox
                messagebox.showwarning("Invalid image size", msg)
            return False
        if self.show_dialogs:
            return self._start_background_operation("create", self._create_image_sync)
        try:
            self._set_operation_state("validating", "Checking the staged ESP and output path")
            self.progress_var.set(10.0)
            self._set_operation_state("creating", "Writing the isolated GPT + FAT32 image and manifest sidecars")
            plan, sidecar = self._create_image_sync()
            self.progress_var.set(100.0)
            self._set_operation_state("completed", "The image was created and is ready to verify")
            self._handle_operation_success("create", (plan, sidecar))
            return True
        except Exception as exc:
            self.progress_var.set(0.0)
            self._set_operation_state("failed", "Review the diagnostic log for the creation error")
            self._handle_operation_error("create", exc)
            return False

    def on_verify_image(self) -> bool:
        if self._operation_running:
            return False
        if self.show_dialogs:
            return self._start_background_operation("verify", self._verify_image_sync)
        try:
            self._set_operation_state("verifying", "Checking GPT headers, FAT mirrors, artifacts and manifest hashes")
            self.progress_var.set(25.0)
            report = self._verify_image_sync()
            self.progress_var.set(100.0)
            self._set_operation_state("completed", "Verification passed and the result is ready to inspect")
            self._handle_operation_success("verify", report)
            return True
        except Exception as exc:
            self.progress_var.set(0.0)
            self._set_operation_state("failed", "Review the diagnostic log for the verification error")
            self._handle_operation_error("verify", exc)
            return False


def run_gui_self_test(*, repo_root: Path | None = None) -> dict[str, object]:
    """Instantiate the Tkinter widget tree, verify physical-write locks, exercise `.img`
    creation + verification via GUI callbacks, and destroy the window cleanly.
    """
    try:
        import tkinter as tk
    except ImportError as exc:
        return {"status": "skipped-no-tkinter", "reason": str(exc)}

    try:
        root = tk.Tk()
    except tk.TclError as exc:
        xvfb = shutil.which("xvfb-run")
        if xvfb and os.environ.get("MALRYNTH_GUI_UNDER_XVFB") != "1":
            cfg = MalrynthConfig(repo_root)
            cli_script = cfg.root / "tools" / "windows" / "malrynth.py"
            env = os.environ.copy()
            env["MALRYNTH_GUI_UNDER_XVFB"] = "1"
            res = subprocess.run(
                [xvfb, "-a", sys.executable, str(cli_script), "usb-gui", "--self-test", "--json"],
                capture_output=True,
                text=True,
                env=env,
                timeout=30.0,
                check=False,
            )
            if res.returncode == 0 and res.stdout.strip():
                return json.loads(res.stdout.strip().splitlines()[-1])
            raise RuntimeError(
                f"xvfb-run GUI self-test failed (rc={res.returncode}): {res.stderr.strip()}"
            ) from exc
        return {"status": "skipped-no-display", "reason": str(exc)}

    try:
        root.withdraw()
        app = MalrynthUsbCreatorApp(root, repo_root=repo_root, show_dialogs=False)
        root.update_idletasks()

        # Verify that the native Tk focus chain reaches the actionable controls. Tk/ttk
        # supplies the visible focus indicator on Windows, so this check keeps keyboard
        # traversal from regressing when the widget tree changes.
        focus_targets: list[str] = []

        def collect_focusable(widget) -> None:
            for child in widget.winfo_children():
                try:
                    if str(child.cget("takefocus")) != "0":
                        focus_targets.append(child.winfo_class())
                except tk.TclError:
                    pass
                collect_focusable(child)

        collect_focusable(root)
        if not any(target in {"TButton", "TCheckbutton", "TRadiobutton", "TEntry"} for target in focus_targets):
            raise AssertionError(f"keyboard focus chain did not reach actionable controls: {focus_targets!r}")

        phys_radio_state = str(app.physical_mode_radio.cget("state"))
        phys_btn_state = str(app.write_physical_button.cget("state"))
        badge_text = str(app.physical_lock_badge.cget("text"))
        if phys_radio_state != "disabled":
            raise AssertionError(f"physical_mode_radio must be disabled, got {phys_radio_state!r}")
        if phys_btn_state != "disabled":
            raise AssertionError(f"write_physical_button must be disabled, got {phys_btn_state!r}")
        if "Physical Writes Locked" not in badge_text:
            raise AssertionError(f"unexpected physical lock badge text: {badge_text!r}")
        if app.operation_state_var.get() != "idle":
            raise AssertionError(f"unexpected initial operation state: {app.operation_state_var.get()!r}")
        if "Physical writes" not in app.hardware_detail_text.get("1.0", tk.END):
            raise AssertionError("selected hardware detail did not expose qualification evidence")

        app.theme_var.set("Light")
        app._apply_theme()
        if app._colors["background"] == get_theme_tokens("Dark")["background"]:
            raise AssertionError("light theme did not update the token palette")
        app.theme_var.set("Dark")
        app._apply_theme()
        app.motion_var.set(True)
        app._on_motion_changed()
        app.motion_var.set(False)

        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            esp = tmp_path / "esp"
            (esp / "EFI" / "BOOT").mkdir(parents=True)
            (esp / "malrynth").mkdir(parents=True)
            (esp / "EFI" / "BOOT" / "BOOTX64.EFI").write_bytes(_synthetic_self_test_pe_loader())
            (esp / "malrynth" / "kernel.elf").write_bytes(_synthetic_self_test_elf_kernel())

            out_img = tmp_path / "gui-selftest.img"
            app.esp_dir_var.set(str(esp))
            app.image_path_var.set(str(out_img))
            app.size_mib_var.set("36")
            if not app.refresh_manifest_summary():
                raise AssertionError("refresh_manifest_summary failed on valid synthetic ESP")

            # Unconfirmed click must refuse cleanly without creating the file.
            app.confirm_var.set(False)
            if app.on_create_image() or out_img.exists():
                raise AssertionError("unconfirmed image creation must be refused")

            # Confirmed click must create .img + .manifest.json + .mock-target and verify cleanly.
            app.confirm_var.set(True)
            if not app.on_create_image():
                raise AssertionError("confirmed GUI image creation failed")
            if not out_img.is_file() or not manifest_sidecar_path(out_img).is_file():
                raise AssertionError("expected .img and .manifest.json were not created")
            if not app.on_verify_image():
                raise AssertionError("GUI image verification failed")

            report = app.last_verify_report
            if not report or report.get("layout") != "gpt-fat32-esp":
                raise AssertionError(f"unexpected verify report: {report!r}")
            if report.get("boot_abi_version") != 3:
                raise AssertionError(f"unexpected boot_abi_version: {report!r}")
            if app.progress_var.get() != 100.0:
                raise AssertionError(f"expected progress 100.0, got {app.progress_var.get()}")
            if app.operation_state_var.get() != "completed":
                raise AssertionError(f"expected completed operation state, got {app.operation_state_var.get()!r}")

            # Editing a plan after confirmation must invalidate the confirmation state.
            app.size_mib_var.set("37")
            if app.confirm_var.get():
                raise AssertionError("plan edits must invalidate the confirmation checkbox")
            if app.on_create_image():
                raise AssertionError("creation must refuse an unconfirmed changed plan")

            # The backend must keep duplicate output creation from overwriting an image.
            app.confirm_var.set(True)
            if app.on_create_image():
                raise AssertionError("duplicate image creation must be refused")

        return {
            "status": "passed",
            "physical_mode_disabled": True,
            "physical_write_disabled": True,
            "candidate_count": len(app.last_candidates),
            "keyboard_focus_targets": focus_targets,
            "verified_layout": "gpt-fat32-esp",
            "boot_abi_version": 3,
        }
    finally:
        try:
            root.destroy()
        except Exception:
            pass


def launch_usb_gui(*, repo_root: Path | None = None) -> int:
    """Launch the interactive Malrynth USB Creator v2 window."""
    import tkinter as tk

    root = tk.Tk()
    MalrynthUsbCreatorApp(root, repo_root=repo_root, show_dialogs=True)
    root.mainloop()
    return 0
