"""Process supervisor and stage-aware QEMU boot runner for Malrynth."""

from __future__ import annotations

import json
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from .config import (
    BOOT_FAIL_MARKER,
    BOOT_OK_MARKER,
    EXPECTED_BOOT_STAGE,
    KNOWN_SUCCESS_MARKERS,
    MalrynthConfig,
    stage_required_markers,
)
from .discovery import find_ovmf, find_qemu
from .locking import shared_build_lock
from .util import format_fail, format_info, format_ok, strip_ansi

_FAIL_LINE_RE = re.compile(r"^MALRYNTH_[A-Z0-9_]+_FAIL$")
_PANIC_LINE_RE = re.compile(r"^(KERNEL PANIC|EXCEPTION FAULT)($|:|\s)")


def _create_windows_kill_job(proc: subprocess.Popen[bytes]) -> int | None:
    """Assign a child process to a Job Object that kills descendants on close."""
    if sys.platform != "win32":
        return None
    try:
        import ctypes
        from ctypes import wintypes

        class BasicLimitInformation(ctypes.Structure):
            _fields_ = [
                ("PerProcessUserTimeLimit", ctypes.c_longlong),
                ("PerJobUserTimeLimit", ctypes.c_longlong),
                ("LimitFlags", wintypes.DWORD),
                ("MinimumWorkingSetSize", ctypes.c_size_t),
                ("MaximumWorkingSetSize", ctypes.c_size_t),
                ("ActiveProcessLimit", wintypes.DWORD),
                ("Affinity", ctypes.c_size_t),
                ("PriorityClass", wintypes.DWORD),
                ("SchedulingClass", wintypes.DWORD),
            ]

        class IoCounters(ctypes.Structure):
            _fields_ = [("ReadOperationCount", ctypes.c_ulonglong), ("WriteOperationCount", ctypes.c_ulonglong),
                        ("OtherOperationCount", ctypes.c_ulonglong), ("ReadTransferCount", ctypes.c_ulonglong),
                        ("WriteTransferCount", ctypes.c_ulonglong), ("OtherTransferCount", ctypes.c_ulonglong)]

        class ExtendedLimitInformation(ctypes.Structure):
            _fields_ = [
                ("BasicLimitInformation", BasicLimitInformation),
                ("IoInfo", IoCounters),
                ("ProcessMemoryLimit", ctypes.c_size_t),
                ("JobMemoryLimit", ctypes.c_size_t),
                ("PeakProcessMemoryUsed", ctypes.c_size_t),
                ("PeakJobMemoryUsed", ctypes.c_size_t),
            ]

        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        kernel32.CreateJobObjectW.restype = wintypes.HANDLE
        kernel32.SetInformationJobObject.argtypes = [wintypes.HANDLE, wintypes.INT, ctypes.c_void_p, wintypes.DWORD]
        kernel32.SetInformationJobObject.restype = wintypes.BOOL
        kernel32.AssignProcessToJobObject.argtypes = [wintypes.HANDLE, wintypes.HANDLE]
        kernel32.AssignProcessToJobObject.restype = wintypes.BOOL
        kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
        kernel32.CloseHandle.restype = wintypes.BOOL

        job = kernel32.CreateJobObjectW(None, None)
        if not job:
            return None
        info = ExtendedLimitInformation()
        info.BasicLimitInformation.LimitFlags = 0x2000  # JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        if not kernel32.SetInformationJobObject(
            job, 9, ctypes.byref(info), ctypes.sizeof(info)
        ) or not kernel32.AssignProcessToJobObject(job, wintypes.HANDLE(proc._handle)):
            kernel32.CloseHandle(job)
            return None
        return int(job)
    except (AttributeError, OSError, TypeError):
        return None


def _close_windows_job(job_handle: int | None) -> None:
    if not job_handle or sys.platform != "win32":
        return
    try:
        import ctypes
        ctypes.WinDLL("kernel32", use_last_error=True).CloseHandle(job_handle)
    except (AttributeError, OSError):
        pass


class BootRunnerResult:
    def __init__(
        self,
        status: str,
        serial_log_path: Path,
        cleaned_output: str,
        duration_seconds: float,
        run_directory: Path,
        expected_stage: str = EXPECTED_BOOT_STAGE,
        stderr_output: str = "",
        process_exit_code: int | None = None,
        debugcon_output: str = "",
    ) -> None:
        self.status = status
        self.serial_log_path = serial_log_path
        self.cleaned_output = cleaned_output
        self.duration_seconds = duration_seconds
        self.run_directory = run_directory
        self.expected_stage = expected_stage
        self.stderr_output = stderr_output
        self.process_exit_code = process_exit_code
        self.debugcon_output = debugcon_output

    @property
    def is_success(self) -> bool:
        return self.status == "ok"


def _terminate_process_tree(proc: subprocess.Popen[bytes]) -> None:
    """Terminate a process and all descendants without invoking a command shell."""
    job_handle = getattr(proc, "_malrynth_job_handle", None)
    if job_handle:
        _close_windows_job(job_handle)
        proc._malrynth_job_handle = None
    if proc.poll() is not None:
        return
    if sys.platform == "win32":
        pid = int(proc.pid)
        try:
            subprocess.run(
                [
                    "powershell.exe",
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    (
                        "$root="
                        + str(pid)
                        + "; $ids=@($root); do { $children=@(Get-CimInstance Win32_Process -ErrorAction SilentlyContinue | "
                        + "Where-Object { $ids -contains $_.ParentProcessId } | Select-Object -ExpandProperty ProcessId); "
                        + "$new=$children | Where-Object { $ids -notcontains $_ }; $ids += $new } while ($new.Count -gt 0); "
                        + "$ids | Sort-Object -Descending | ForEach-Object { Stop-Process -Id $_ -Force -ErrorAction SilentlyContinue }"
                    ),
                ],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                check=False,
                timeout=2.0,
            )
        except subprocess.TimeoutExpired:
            # Fall back to the direct process handle when a descendant tree is slow or
            # partially unresponsive. Cleanup failure must not mask the boot result.
            pass
        if proc.poll() is None:
            proc.kill()
    else:
        proc.terminate()
    try:
        proc.wait(timeout=3.0)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=3.0)


def _classify_output(
    content: str,
    expected_stage: str = EXPECTED_BOOT_STAGE,
    *,
    is_final: bool = False,
) -> str | None:
    """Apply the stage-aware boot correctness state machine.

    Returns one of:
      * ``"ok"``                   -- all required stage markers appeared in order with no faults
      * ``"fail-marker"``          -- explicit failure marker observed (even after success)
      * ``"unexpected-panic"``     -- ``KERNEL PANIC`` / ``EXCEPTION FAULT`` without clean fail-marker
      * ``"malformed-marker"``     -- line containing ``MALRYNTH_`` with invalid prefix/suffix/name
      * ``"contradictory-marker"`` -- duplicate stage marker line
      * ``"missing-stage-marker"`` -- final ``MALRYNTH_M0_BOOT_OK`` arrived without earlier stage markers
      * ``None``                   -- boot (or panic backtrace emission) still in progress
    """
    required = stage_required_markers(expected_stage)
    lines = [line.strip() for line in strip_ansi(content).splitlines() if line.strip()]
    seen_markers: list[str] = []
    saw_fail = False
    saw_panic = False

    for line in lines:
        if line == BOOT_FAIL_MARKER or _FAIL_LINE_RE.match(line):
            saw_fail = True
            continue
        if _PANIC_LINE_RE.match(line):
            saw_panic = True
            continue
        if "MALRYNTH_" in line:
            if line in KNOWN_SUCCESS_MARKERS:
                if line in seen_markers:
                    return "contradictory-marker"
                seen_markers.append(line)
            else:
                return "malformed-marker"

    if saw_fail:
        return "fail-marker"
    if saw_panic:
        if BOOT_OK_MARKER in seen_markers or is_final:
            return "unexpected-panic"
        return None

    req_idx = 0
    for marker in seen_markers:
        if req_idx < len(required) and marker == required[req_idx]:
            req_idx += 1
        elif marker == BOOT_OK_MARKER:
            return "missing-stage-marker"

    if req_idx == len(required):
        return "ok"
    if BOOT_OK_MARKER in seen_markers:
        return "missing-stage-marker"
    return None


def _copy_vars_template(template: Path, run_directory: Path) -> Path:
    """Copy pristine NVRAM state into one run directory and return the mutable path."""
    destination = run_directory / "vars.fd"
    shutil.copy2(template, destination)
    return destination


def _capture_qmp_screendump(qmp_addr: tuple[str, int], out_path: Path) -> None:
    try:
        out_path.parent.mkdir(parents=True, exist_ok=True)
        with socket.create_connection(qmp_addr, timeout=5.0) as sock:
            sock.settimeout(5.0)
            _ = sock.recv(4096)
            sock.sendall(b'{"execute":"qmp_capabilities"}\r\n')
            time.sleep(0.05)
            _ = sock.recv(4096)
            cmd = json.dumps({"execute": "screendump", "arguments": {"filename": str(out_path)}}) + "\r\n"
            sock.sendall(cmd.encode("utf-8"))
            deadline = time.monotonic() + 5.0
            buf = b""
            while time.monotonic() < deadline:
                chunk = sock.recv(4096)
                if not chunk:
                    break
                buf += chunk
                if b'"return"' in buf or b'"error"' in buf:
                    break
    except OSError:
        pass


def run_qemu_boot(
    repo_root: Path | None = None,
    timeout: float = 60.0,
    interactive: bool = False,
    quiet: bool = False,
    custom_command: list[str] | None = None,
    serial_log_override: Path | None = None,
    temp_root: Path | None = None,
    retain_run_dir: bool = False,
    esp_dir_override: Path | None = None,
    memory_mib: int = 1024,
    expected_stage: str = EXPECTED_BOOT_STAGE,
    cpu_model: str = "qemu64",
    smp: int = 1,
    drive_image: Path | None = None,
    screendump_path: Path | None = None,
    capture_debugcon: bool = False,
) -> BootRunnerResult:
    """Run QEMU, locking a checkout's shared ESP while it is active."""
    cfg = MalrynthConfig(repo_root)
    needs_lock = custom_command is None and drive_image is None and esp_dir_override is None
    if needs_lock:
        with shared_build_lock(cfg.root):
            return _run_qemu_boot(
                cfg.root, timeout, interactive, quiet, custom_command, serial_log_override,
                temp_root, retain_run_dir, esp_dir_override, memory_mib, expected_stage,
                cpu_model, smp, drive_image, screendump_path, capture_debugcon
            )
    return _run_qemu_boot(
        cfg.root, timeout, interactive, quiet, custom_command, serial_log_override,
        temp_root, retain_run_dir, esp_dir_override, memory_mib, expected_stage,
        cpu_model, smp, drive_image, screendump_path, capture_debugcon
    )


def _run_qemu_boot(
    repo_root: Path | None = None,
    timeout: float = 60.0,
    interactive: bool = False,
    quiet: bool = False,
    custom_command: list[str] | None = None,
    serial_log_override: Path | None = None,
    temp_root: Path | None = None,
    retain_run_dir: bool = False,
    esp_dir_override: Path | None = None,
    memory_mib: int = 1024,
    expected_stage: str = EXPECTED_BOOT_STAGE,
    cpu_model: str = "qemu64",
    smp: int = 1,
    drive_image: Path | None = None,
    screendump_path: Path | None = None,
    capture_debugcon: bool = False,
) -> BootRunnerResult:
    """Supervise QEMU until stage-configured markers, fault, process exit, cancellation, or timeout."""
    cfg = MalrynthConfig(repo_root)
    cfg.build_dir.mkdir(parents=True, exist_ok=True)
    required = stage_required_markers(expected_stage)
    if timeout <= 0:
        raise ValueError("timeout must be greater than zero")
    if memory_mib <= 0:
        raise ValueError("memory_mib must be greater than zero")
    if smp <= 0:
        raise ValueError("smp must be greater than zero")

    parent = str(temp_root.resolve()) if temp_root else None
    run_directory = Path(tempfile.mkdtemp(prefix="malrynth-qemu-", dir=parent))
    serial_log = serial_log_override or (run_directory / "serial.log")
    stderr_log = run_directory / "stderr.log"
    debugcon_log = run_directory / "debugcon.log"
    serial_log.parent.mkdir(parents=True, exist_ok=True)
    serial_log.write_text("", encoding="utf-8")

    def missing_result() -> BootRunnerResult:
        return BootRunnerResult(
            "missing-dependency", serial_log, "", 0.0, run_directory, expected_stage
        )

    qmp_port: int | None = None
    try:
        if custom_command is None:
            if drive_image is not None:
                resolved_img = drive_image.resolve()
                if not resolved_img.is_file():
                    print(format_fail(f"drive image missing: {resolved_img}"), file=sys.stderr)
                    return missing_result()
                drive_arg = f"format=raw,file={resolved_img}"
            else:
                esp_dir = esp_dir_override.resolve() if esp_dir_override else cfg.esp_dir
                loader_path = esp_dir / "EFI" / "BOOT" / "BOOTX64.EFI"
                kernel_path = esp_dir / "malrynth" / "kernel.elf"
                if not loader_path.is_file():
                    print(format_fail("no boot image; run build first"), file=sys.stderr)
                    return missing_result()
                if not kernel_path.is_file():
                    print(format_fail("no kernel image; run build first"), file=sys.stderr)
                    return missing_result()
                drive_arg = f"format=raw,file=fat:rw:{esp_dir}"

            qemu_bin, qemu_desc = find_qemu()
            if not qemu_bin:
                print(format_fail(f"QEMU binary missing ({qemu_desc})"), file=sys.stderr)
                return missing_result()
            ovmf_code, ovmf_vars, ovmf_desc = find_ovmf()
            if not ovmf_code or not ovmf_vars:
                print(format_fail(f"OVMF firmware missing ({ovmf_desc})"), file=sys.stderr)
                return missing_result()

            vars_copy = _copy_vars_template(ovmf_vars, run_directory)
            qemu_args = [
                str(qemu_bin),
                "-machine", "q35",
                "-m", str(memory_mib),
                "-cpu", cpu_model,
                "-smp", str(smp),
                "-drive", f"if=pflash,format=raw,readonly=on,file={ovmf_code}",
                "-drive", f"if=pflash,format=raw,file={vars_copy}",
                "-drive", drive_arg,
                "-display", "default" if interactive else "none",
                "-net", "none",
                "-no-reboot",
                "-serial", f"file:{serial_log}",
            ]
            if capture_debugcon:
                qemu_args.extend(
                    [
                        "-debugcon",
                        f"file:{debugcon_log}",
                        "-global",
                        "isa-debugcon.iobase=0x402",
                    ]
                )
            if screendump_path is not None:
                with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
                    probe.bind(("127.0.0.1", 0))
                    qmp_port = int(probe.getsockname()[1])
                qemu_args.extend(["-qmp", f"tcp:127.0.0.1:{qmp_port},server=on,wait=off"])
        else:
            qemu_args = list(custom_command)

        mode = "interactive" if interactive else "headless"
        print(
            format_info(
                f"booting Malrynth ({expected_stage}, {memory_mib} MiB, cpu={cpu_model}, "
                f"smp={smp}) under {mode} supervisor (timeout {timeout}s)"
            )
        )
        start_time = time.monotonic()
        deadline = start_time + timeout
        creationflags = subprocess.CREATE_NEW_PROCESS_GROUP if sys.platform == "win32" else 0
        with open(stderr_log, "wb") as err_f:
            proc = subprocess.Popen(
                qemu_args,
                stdout=subprocess.DEVNULL,
                stderr=err_f,
                shell=False,
                creationflags=creationflags,
            )
            proc._malrynth_job_handle = _create_windows_kill_job(proc)

        terminal_reason = "timeout"
        try:
            while time.monotonic() < deadline:
                content = (
                    serial_log.read_text(encoding="utf-8", errors="replace")
                    if serial_log.is_file()
                    else ""
                )
                marker_status = _classify_output(content, expected_stage=expected_stage)
                if marker_status is not None:
                    terminal_reason = "marker"
                    if (
                        marker_status == "ok"
                        and screendump_path is not None
                        and qmp_port is not None
                    ):
                        _capture_qmp_screendump(("127.0.0.1", qmp_port), screendump_path.resolve())
                    break
                if proc.poll() is not None:
                    terminal_reason = "process-exited"
                    break
                time.sleep(0.1)
        except KeyboardInterrupt:
            terminal_reason = "cancelled"
        finally:
            _terminate_process_tree(proc)

        duration = time.monotonic() - start_time
        process_exit_code = proc.poll()
        stderr_output = (
            stderr_log.read_text(encoding="utf-8", errors="replace")
            if stderr_log.is_file()
            else ""
        )
        debugcon_output = (
            debugcon_log.read_text(encoding="utf-8", errors="replace")
            if debugcon_log.is_file()
            else ""
        )
        raw_output = (
            serial_log.read_text(encoding="utf-8", errors="replace")
            if serial_log.is_file()
            else ""
        )
        cleaned = strip_ansi(raw_output)
        final_marker = _classify_output(
            cleaned, expected_stage=expected_stage, is_final=True
        )
        if terminal_reason == "cancelled":
            result_status = "cancelled"
        elif terminal_reason == "timeout":
            result_status = (
                "timeout" if final_marker in (None, "ok") else final_marker
            )
        elif final_marker is not None:
            result_status = final_marker
        else:
            result_status = "process-exited"

        if not quiet:
            print("----- serial output -----")
            for line in cleaned.splitlines():
                if line.strip():
                    print(line)
            print("-------------------------")

        req_desc = ", ".join(required)
        if result_status == "ok":
            print(format_ok(f"boot succeeded in {duration:.2f}s ({expected_stage}): observed {req_desc}"))
        elif result_status == "fail-marker":
            print(format_fail("kernel reported failure: observed failure marker"), file=sys.stderr)
        elif result_status == "unexpected-panic":
            print(format_fail("unexpected kernel panic or exception fault during normal boot"), file=sys.stderr)
        elif result_status == "malformed-marker":
            print(format_fail("malformed or unrecognized MALRYNTH_ marker line"), file=sys.stderr)
        elif result_status == "contradictory-marker":
            print(format_fail("duplicate or contradictory stage marker"), file=sys.stderr)
        elif result_status == "missing-stage-marker":
            print(format_fail(f"missing or out-of-order stage marker for {expected_stage} (expected {req_desc})"), file=sys.stderr)
        elif result_status == "process-exited":
            print(format_fail(f"QEMU exited before emitting stage {expected_stage} markers"), file=sys.stderr)
        elif result_status == "cancelled":
            print(format_fail("QEMU run cancelled before success marker"), file=sys.stderr)
        else:
            print(format_fail(f"timed out after {timeout}s waiting for {req_desc}"), file=sys.stderr)
        return BootRunnerResult(
            result_status,
            serial_log,
            cleaned,
            duration,
            run_directory,
            expected_stage,
            stderr_output,
            process_exit_code,
            debugcon_output,
        )
    finally:
        if not retain_run_dir:
            shutil.rmtree(run_directory, ignore_errors=True)
