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
import shutil
import struct
import subprocess
import sys
import tempfile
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
    PHYSICAL_USB_QUALIFICATION_AUTHORIZED,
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

        self.root.title("Malrynth USB Creator v2 (Prototype — Safe Disk Image Mode)")
        self.root.geometry("980x780")

        self.mode_var = tk.StringVar(value="disk_image")
        self.esp_dir_var = tk.StringVar(value=str(self.cfg.esp_dir))
        self.image_path_var = tk.StringVar(value=str(self.cfg.build_dir / "malrynth-esp.img"))
        self.size_mib_var = tk.StringVar(value="64")
        self.mock_target_var = tk.StringVar(value="mock://gui-disk-image")
        self.confirm_var = tk.BooleanVar(value=False)
        self.progress_var = tk.DoubleVar(value=0.0)
        self.preview_var = tk.StringVar(value="")

        self._build_widgets()
        self.refresh_candidates()
        self.refresh_manifest_summary()
        self._update_operation_preview()

    def _build_widgets(self) -> None:
        tk = self.tk
        ttk = self.ttk

        outer = ttk.Frame(self.root, padding=10)
        outer.pack(fill=tk.BOTH, expand=True)

        # Header & Architecture Banner
        hdr = ttk.Frame(outer)
        hdr.pack(fill=tk.X, pady=(0, 8))
        ttk.Label(
            hdr,
            text="Malrynth USB Creator v2 — Bootable Media & Safety Inspector",
            font=("TkDefaultFont", 12, "bold"),
        ).pack(anchor=tk.W)
        ttk.Label(
            hdr,
            text=(
                "Architecture: x86_64 UEFI (4-level paging, NX)   |   "
                "Media Layout: GPT + FAT32 ESP   |   "
                "Signing: Unsigned Pre-M5 (SHA-256 accidental-corruption check only)"
            ),
        ).pack(anchor=tk.W, pady=(2, 0))

        # 1. Mode Selector Frame
        mode_frame = ttk.LabelFrame(outer, text="1. Target Mode & Physical Write Lock", padding=8)
        mode_frame.pack(fill=tk.X, pady=4)

        self.disk_image_radio = ttk.Radiobutton(
            mode_frame,
            text="Disk Image File (.img — Enabled, Isolated Regular File)",
            variable=self.mode_var,
            value="disk_image",
        )
        self.disk_image_radio.grid(row=0, column=0, sticky=tk.W, padx=4, pady=2)

        self.physical_mode_radio = ttk.Radiobutton(
            mode_frame,
            text=(
                "Physical USB Drive (Disabled — Backend Qualification Pending, "
                "Read-Only Candidate Inspection Only)"
            ),
            variable=self.mode_var,
            value="physical_usb",
            state="disabled",
        )
        self.physical_mode_radio.grid(row=1, column=0, sticky=tk.W, padx=4, pady=2)

        badge_row = ttk.Frame(mode_frame)
        badge_row.grid(row=2, column=0, sticky=tk.EW, padx=4, pady=(4, 0))
        lock_state = (
            "Physical Writes Locked "
            f"(PHYSICAL_USB_QUALIFICATION_AUTHORIZED = {PHYSICAL_USB_QUALIFICATION_AUTHORIZED})"
        )
        self.physical_lock_badge = ttk.Label(
            badge_row,
            text=f"SAFETY BADGE: {lock_state}",
            foreground="#8B0000",
        )
        self.physical_lock_badge.pack(side=tk.LEFT)

        self.write_physical_button = ttk.Button(
            badge_row,
            text="Write Physical USB (Locked)",
            state="disabled",
        )
        self.write_physical_button.pack(side=tk.RIGHT, padx=4)

        # 2. Candidate Block Device Table (Read-Only)
        dev_frame = ttk.LabelFrame(
            outer,
            text="2. Host Block Device Safety Qualification (Strictly Read-Only)",
            padding=8,
        )
        dev_frame.pack(fill=tk.X, pady=4)

        cols = ("os_path", "bus", "removable", "size_mib", "mounts", "badge", "reason")
        self.device_tree = ttk.Treeview(dev_frame, columns=cols, show="headings", height=4)
        headings = {
            "os_path": ("Device", 115),
            "bus": ("Bus", 65),
            "removable": ("Removable", 80),
            "size_mib": ("Size (MiB)", 85),
            "mounts": ("Mounted Paths", 150),
            "badge": ("Write Status", 155),
            "reason": ("Qualification / Exclusion Verdict", 280),
        }
        for col, (title, width) in headings.items():
            self.device_tree.heading(col, text=title)
            self.device_tree.column(col, width=width, anchor=tk.W)
        self.device_tree.pack(side=tk.LEFT, fill=tk.X, expand=True)

        ttk.Button(dev_frame, text="Refresh Read-Only", command=self.refresh_candidates).pack(
            side=tk.RIGHT, padx=(6, 0), anchor=tk.N
        )

        # 3. Build / ESP & Output Image Configuration
        cfg_frame = ttk.LabelFrame(
            outer,
            text="3. Staged ESP Directory, Output Image & Manifest Summary",
            padding=8,
        )
        cfg_frame.pack(fill=tk.BOTH, expand=True, pady=4)

        form = ttk.Frame(cfg_frame)
        form.pack(fill=tk.X)
        ttk.Label(form, text="Staged ESP Directory:").grid(row=0, column=0, sticky=tk.W, pady=2)
        ttk.Entry(form, textvariable=self.esp_dir_var, width=58).grid(
            row=0, column=1, sticky=tk.EW, padx=4, pady=2
        )
        ttk.Button(form, text="Browse...", command=self._browse_esp_dir).grid(
            row=0, column=2, padx=2
        )
        ttk.Button(form, text="Inspect ESP", command=self.refresh_manifest_summary).grid(
            row=0, column=3, padx=2
        )

        ttk.Label(form, text="Output .img Path:").grid(row=1, column=0, sticky=tk.W, pady=2)
        ttk.Entry(form, textvariable=self.image_path_var, width=58).grid(
            row=1, column=1, sticky=tk.EW, padx=4, pady=2
        )
        ttk.Button(form, text="Save As...", command=self._browse_image_path).grid(
            row=1, column=2, padx=2
        )

        size_sub = ttk.Frame(form)
        size_sub.grid(row=1, column=3, sticky=tk.W, padx=2)
        ttk.Label(size_sub, text="MiB:").pack(side=tk.LEFT)
        ttk.Entry(size_sub, textvariable=self.size_mib_var, width=6).pack(side=tk.LEFT, padx=2)
        form.columnconfigure(1, weight=1)

        self.manifest_text = tk.Text(cfg_frame, height=7, wrap=tk.WORD, state=tk.DISABLED)
        self.manifest_text.pack(fill=tk.BOTH, expand=True, pady=(6, 0))

        # 4. Operation Preview, Confirmation, Progress & Actions
        act_frame = ttk.LabelFrame(
            outer,
            text="4. Operation Preview, Confirmation & Execution",
            padding=8,
        )
        act_frame.pack(fill=tk.BOTH, expand=True, pady=4)

        ttk.Label(act_frame, textvariable=self.preview_var).pack(anchor=tk.W)

        self.confirm_check = ttk.Checkbutton(
            act_frame,
            text=(
                "I confirm creating a new non-destructive GPT+FAT32 disk image (.img) "
                "at the regular file path above"
            ),
            variable=self.confirm_var,
        )
        self.confirm_check.pack(anchor=tk.W, pady=(4, 4))

        btn_row = ttk.Frame(act_frame)
        btn_row.pack(fill=tk.X, pady=2)
        self.create_img_button = ttk.Button(
            btn_row, text="Create .img", command=self.on_create_image
        )
        self.create_img_button.pack(side=tk.LEFT, padx=(0, 6))
        self.verify_img_button = ttk.Button(
            btn_row, text="Verify .img", command=self.on_verify_image
        )
        self.verify_img_button.pack(side=tk.LEFT, padx=(0, 12))

        self.progress_bar = ttk.Progressbar(
            btn_row, orient=tk.HORIZONTAL, mode="determinate", maximum=100.0, variable=self.progress_var
        )
        self.progress_bar.pack(side=tk.LEFT, fill=tk.X, expand=True)

        log_frame = ttk.Frame(act_frame)
        log_frame.pack(fill=tk.BOTH, expand=True, pady=(6, 0))
        self.log_text = tk.Text(log_frame, height=6, wrap=tk.WORD, state=tk.DISABLED)
        scroll = ttk.Scrollbar(log_frame, orient=tk.VERTICAL, command=self.log_text.yview)
        self.log_text.configure(yscrollcommand=scroll.set)
        self.log_text.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        scroll.pack(side=tk.RIGHT, fill=tk.Y)

    def log(self, message: str) -> None:
        tk = self.tk
        self.log_text.configure(state=tk.NORMAL)
        self.log_text.insert(tk.END, message + "\n")
        self.log_text.see(tk.END)
        self.log_text.configure(state=tk.DISABLED)

    def _set_manifest_display(self, content: str) -> None:
        tk = self.tk
        self.manifest_text.configure(state=tk.NORMAL)
        self.manifest_text.delete("1.0", tk.END)
        self.manifest_text.insert(tk.END, content)
        self.manifest_text.configure(state=tk.DISABLED)

    def _update_operation_preview(self) -> None:
        img = self.image_path_var.get().strip()
        mib = self.size_mib_var.get().strip()
        esp = self.esp_dir_var.get().strip()
        self.preview_var.set(
            f"Planned Action: Format {mib} MiB GPT + FAT32 ESP image at {img} "
            f"staging {esp} + /MALRYNTH/MANIFEST.JSN (Destructive physical writes: DISABLED)."
        )

    def _browse_esp_dir(self) -> None:
        from tkinter import filedialog

        selected = filedialog.askdirectory(initialdir=self.esp_dir_var.get() or str(self.cfg.root))
        if selected:
            self.esp_dir_var.set(selected)
            self.refresh_manifest_summary()
            self._update_operation_preview()

    def _browse_image_path(self) -> None:
        from tkinter import filedialog

        selected = filedialog.asksaveasfilename(
            defaultextension=".img",
            filetypes=[("Raw GPT Disk Image", "*.img"), ("All Files", "*.*")],
        )
        if selected:
            self.image_path_var.set(selected)
            self._update_operation_preview()

    def refresh_candidates(self) -> None:
        for item in self.device_tree.get_children():
            self.device_tree.delete(item)

        self.last_candidates = discover_host_block_devices()
        for dev in self.last_candidates:
            decision = evaluate_device_safety(dev)
            if "system_disk_exclusion" in decision.failed_gates:
                badge = "EXCLUDED (System Disk)"
            elif "usb_removable_transport" in decision.failed_gates:
                badge = "EXCLUDED (Internal/Non-USB)"
            elif "capacity_bounds" in decision.failed_gates:
                badge = "EXCLUDED (Capacity Bounds)"
            else:
                badge = "Physical Writes Locked"
            reason = decision.reasons[0] if decision.reasons else "Physical Writes Locked"
            mounts = ", ".join(dev.mounted_paths) if dev.mounted_paths else "(unmounted)"
            size_mib = dev.size_bytes // (1024 * 1024)
            self.device_tree.insert(
                "",
                self.tk.END,
                values=(
                    dev.os_path,
                    dev.bus,
                    "yes" if dev.removable else "no",
                    str(size_mib),
                    mounts,
                    badge,
                    reason,
                ),
            )
        self.log(
            f"Read-only scan inspected {len(self.last_candidates)} host block device(s); "
            "physical writes remain locked."
        )

    def refresh_manifest_summary(self) -> bool:
        self._update_operation_preview()
        esp = Path(self.esp_dir_var.get().strip())
        loader = esp / "EFI" / "BOOT" / "BOOTX64.EFI"
        kernel = esp / "malrynth" / "kernel.elf"
        if not loader.is_file() or not kernel.is_file():
            self._set_manifest_display(
                f"ESP artifacts not yet staged at {esp}.\n"
                "Run `./tools/build` (or `python3 tools/windows/malrynth.py build`) first.\n"
                f"Expected:\n  - {loader}\n  - {kernel}"
            )
            return False
        try:
            manifest = build_media_manifest(
                loader.read_bytes(),
                kernel.read_bytes(),
                repo_root=self.cfg.root,
            )
            art = manifest["artifacts"]
            assert isinstance(art, dict)
            l_art = art["loader"]
            k_art = art["kernel"]
            assert isinstance(l_art, dict) and isinstance(k_art, dict)
            markers = ", ".join(manifest["stage_required_markers"])  # type: ignore[arg-type]
            summary = (
                f"Manifest Schema v{manifest['schema_version']}  |  "
                f"Kernel {manifest['kernel_version']} ({manifest['build_profile']})  |  "
                f"Boot ABI v{manifest['boot_abi_version']}  |  Commit {str(manifest['build_commit'])[:12]}\n"
                f"Loader (/EFI/BOOT/BOOTX64.EFI): {l_art['size_bytes']} B, "
                f"PE32+ {l_art['pe_machine']}, sha256={str(l_art['sha256'])[:24]}...\n"
                f"Kernel (/MALRYNTH/KERNEL.ELF):  {k_art['size_bytes']} B, "
                f"entry={k_art['elf_entry']}, PT_LOAD={k_art['pt_load_count']}, "
                f"abi={k_art['abi_identity']}, sha256={str(k_art['sha256'])[:24]}...\n"
                f"Expected Milestone: {manifest['expected_milestone']} -> [{markers}]\n"
                f"Restrictions: UEFI x86_64 64-bit | CR4.LA57==0 | NX required | Secure Boot OFF\n"
                f"Integrity Notice: {manifest['integrity_notice']}"
            )
            self._set_manifest_display(summary)
            return True
        except Exception as exc:
            self._set_manifest_display(f"Manifest / ABI validation error:\n{exc}")
            self.log(f"FAIL: ESP inspection rejected: {exc}")
            return False

    def on_create_image(self) -> bool:
        self._update_operation_preview()
        if not self.confirm_var.get():
            msg = "Please check the confirmation box before creating a .img file."
            self.log(f"REFUSED: {msg}")
            if self.show_dialogs:
                from tkinter import messagebox

                messagebox.showwarning("Confirmation Required", msg)
            return False

        try:
            self.progress_var.set(10.0)
            self.root.update_idletasks()
            img_path = Path(self.image_path_var.get().strip())
            esp_dir = Path(self.esp_dir_var.get().strip())
            size_mib = int(self.size_mib_var.get().strip())
            target = self.mock_target_var.get().strip() or "mock://gui-disk-image"

            plan = plan_usb_image(
                img_path,
                target,
                size_mib,
                esp_dir=esp_dir,
                repo_root=self.cfg.root,
            )
            self.progress_var.set(45.0)
            self.root.update_idletasks()

            sidecar = create_mock_image(plan, repo_root=self.cfg.root)
            self.last_created_sidecar = sidecar
            self.progress_var.set(100.0)
            self.root.update_idletasks()
            self.log(f"CREATED: {plan.image} ({plan.size_bytes} bytes)")
            self.log(f"MANIFEST: {manifest_sidecar_path(plan.image)}")
            self.log(f"SIDECAR:  {sidecar}")
            return True
        except Exception as exc:
            self.progress_var.set(0.0)
            self.log(f"ERROR creating image: {exc}")
            if self.show_dialogs:
                from tkinter import messagebox

                messagebox.showerror("Image Creation Failed", str(exc))
            return False

    def on_verify_image(self) -> bool:
        try:
            self.progress_var.set(25.0)
            self.root.update_idletasks()
            img_path = Path(self.image_path_var.get().strip())
            sidecar = img_path.with_suffix(img_path.suffix + ".mock-target")
            if sidecar.is_file():
                report = verify_mock_image(img_path, repo_root=self.cfg.root)
            else:
                report = verify_bootable_disk_image(img_path, repo_root=self.cfg.root)
            self.last_verify_report = report
            self.progress_var.set(100.0)
            self.root.update_idletasks()
            self.log(
                f"VERIFIED: {report['image']} | layout={report['layout']} | "
                f"ABI v{report.get('boot_abi_version')} | "
                f"Primary+Backup GPT OK | FAT1==FAT2 OK | sha256={str(report['sha256'])[:16]}..."
            )
            return True
        except Exception as exc:
            self.progress_var.set(0.0)
            self.log(f"VERIFY FAILED: {exc}")
            if self.show_dialogs:
                from tkinter import messagebox

                messagebox.showerror("Image Verification Failed", str(exc))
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
