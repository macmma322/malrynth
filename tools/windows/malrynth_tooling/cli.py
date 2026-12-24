"""Command line interface dispatcher for Malrynth Windows tooling."""

from __future__ import annotations

import argparse
import os
import subprocess
import sys
from pathlib import Path

from .build import build_image
from .config import EXPECTED_BOOT_STAGE, MalrynthConfig, TARGET_KERNEL, TARGET_LOADER
from .doctor import run_doctor
from .faults import check_fault_path
from .hardware import compatibility_profile, inspect_hardware
from .pe_diff import diff_pe
from .pe_inspect import format_pe_report, inspect_pe
from .panic import check_panic_path
from .m1d import check_m1d
from .repro import check_reproducible
from .runner import run_qemu_boot
from .usb import (
    create_mock_image,
    manifest_sidecar_path,
    plan_usb_image,
    verify_bootable_disk_image,
    verify_mock_image,
)
from .usb_gui import launch_usb_gui, run_gui_self_test
from .util import format_fail, format_info, format_ok, format_warn
from .verify import validate_kernel_elf, validate_loader_pe


def cmd_pe_inspect(args: argparse.Namespace) -> int:
    cfg = MalrynthConfig()
    target_path = Path(args.file).resolve() if args.file else (cfg.esp_dir / "EFI" / "BOOT" / "BOOTX64.EFI")
    try:
        pe = inspect_pe(target_path)
        print(format_pe_report(pe))
        return 0
    except Exception as e:
        print(format_fail(f"PE inspection failed: {e}"), file=sys.stderr)
        return 1


def cmd_pe_diff(args: argparse.Namespace) -> int:
    try:
        report = diff_pe(args.file_a, args.file_b)
        print(report.format_report())
        return 0 if report.is_identical else 1
    except Exception as e:
        print(format_fail(f"PE diff failed: {e}"), file=sys.stderr)
        return 1


def cmd_doctor(args: argparse.Namespace) -> int:
    return run_doctor()


def cmd_build(args: argparse.Namespace) -> int:
    return build_image(debug=args.debug, panic_test=args.panic_test)


def cmd_run(args: argparse.Namespace) -> int:
    result = run_qemu_boot(
        timeout=args.timeout,
        interactive=args.interactive,
        quiet=args.quiet,
        memory_mib=args.memory_mib,
        expected_stage=args.stage,
        cpu_model=args.cpu,
        smp=args.smp,
        drive_image=Path(args.drive_image) if args.drive_image else None,
        screendump_path=Path(args.screendump) if args.screendump else None,
    )
    return 0 if result.is_success else 1


def cmd_verify(args: argparse.Namespace) -> int:
    cfg = MalrynthConfig()
    loader_path = cfg.esp_dir / "EFI" / "BOOT" / "BOOTX64.EFI"
    kernel_path = cfg.esp_dir / "malrynth" / "kernel.elf"

    failures = 0
    try:
        loader_info = validate_loader_pe(loader_path)
        print(format_ok(f"loader PE/COFF valid: {loader_info['format']} ({loader_info['size_bytes']} bytes)"))
    except Exception as e:
        print(format_fail(f"loader validation failed: {e}"))
        failures += 1

    try:
        kernel_info = validate_kernel_elf(kernel_path)
        print(format_ok(f"kernel ELF valid: {kernel_info['format']} {kernel_info['type']} ({kernel_info['size_bytes']} bytes)"))
    except Exception as e:
        print(format_fail(f"kernel validation failed: {e}"))
        failures += 1

    return 0 if failures == 0 else 1


def cmd_check_panic_path(args: argparse.Namespace) -> int:
    return check_panic_path(timeout=args.timeout, expected_stage=args.stage)


def cmd_m1d_check(args: argparse.Namespace) -> int:
    print(format_info("M1D local APIC, timer, and MADT matrix"))
    return check_m1d(timeout=args.timeout)


def cmd_check_fault_path(args: argparse.Namespace) -> int:
    print(format_info("M1C 10-case controlled-fault regression suite"))
    return check_fault_path(timeout=args.timeout)


def cmd_check_reproducible(args: argparse.Namespace) -> int:
    print(format_info("Build reproducibility gate across differing directory lengths"))
    return check_reproducible()


def cmd_hardware_inspect(args: argparse.Namespace) -> int:
    inventory = inspect_hardware()
    compat = compatibility_profile(inventory)
    result = {"inventory": inventory, "compatibility": compat}
    if args.json:
        import json

        print(json.dumps(result, sort_keys=True))
    else:
        print(f"platform: {inventory['platform']}")
        print(f"system: {inventory['system']} {inventory['release']}")
        print(f"machine: {inventory['machine']}")
        print(f"cpu_count: {inventory['cpu_count']}")
        print(f"memory_bytes: {inventory['memory_bytes']}")
        print(f"firmware: {inventory['firmware']}")
        fw_uefi = inventory.get("firmware_uefi")
        if isinstance(fw_uefi, dict):
            print(f"secure_boot: {fw_uefi.get('secure_boot', 'unknown')}")
        print(f"memory_sufficient_m1a: {compat['memory_sufficient_m1a']}")
        print(f"compatibility: {compat['status']}")
        if "malrynth_boot_compatibility" in compat:
            print(f"malrynth_boot_compatibility: {compat['malrynth_boot_compatibility']}")
            print(f"malrynth_native_driver_status: {compat['malrynth_native_driver_status']}")
    return 0


def cmd_usb_create(args: argparse.Namespace) -> int:
    try:
        cfg = MalrynthConfig()
        esp_dir: Path | None = None
        if args.esp_dir:
            esp_dir = Path(args.esp_dir)
        elif args.stage_esp:
            esp_dir = cfg.esp_dir
        plan = plan_usb_image(Path(args.image), args.mock_target, args.size_mib, esp_dir=esp_dir)
        print(f"image: {plan.image}")
        print(f"target: {plan.target}")
        print(f"size_bytes: {plan.size_bytes}")
        print(f"layout: {'gpt-fat32-esp' if plan.esp_dir else 'raw-mock'}")
        if plan.esp_dir:
            print(f"esp_dir: {plan.esp_dir}")
        print("destructive: false")
        if args.dry_run:
            print("mode: dry-run")
            return 0
        sidecar = create_mock_image(plan)
        print(f"created: {plan.image}")
        print(f"mock_target_record: {sidecar}")
        if plan.esp_dir:
            print(f"manifest_record: {manifest_sidecar_path(plan.image)}")
        return 0
    except Exception as error:
        print(format_fail(f"USB image operation refused: {error}"), file=sys.stderr)
        return 1


def cmd_usb_verify(args: argparse.Namespace) -> int:
    try:
        img = Path(args.image)
        if args.standalone:
            report = verify_bootable_disk_image(img)
        else:
            report = verify_mock_image(img)
        print(f"verified: {report['image']}")
        if "target" in report:
            print(f"target: {report['target']}")
        print(f"layout: {report['layout']}")
        print(f"size_bytes: {report['size_bytes']}")
        print(f"sha256: {report['sha256']}")
        if "boot_abi_version" in report:
            print(f"boot_abi_version: {report['boot_abi_version']}")
        return 0
    except Exception as error:
        print(format_fail(f"USB image verification failed: {error}"), file=sys.stderr)
        return 1


def cmd_usb_gui(args: argparse.Namespace) -> int:
    if args.self_test or args.headless_check:
        try:
            report = run_gui_self_test()
            if args.json:
                import json

                print(json.dumps(report, sort_keys=True))
            else:
                print(f"usb_gui_self_test: {report['status']}")
                if report.get("status") == "passed":
                    print(f"verified_layout: {report['verified_layout']}")
                    print(f"boot_abi_version: {report['boot_abi_version']}")
            return 0
        except Exception as error:
            print(format_fail(f"USB GUI self-test failed: {error}"), file=sys.stderr)
            return 1
    return launch_usb_gui()


def cmd_test(args: argparse.Namespace) -> int:
    cfg = MalrynthConfig()
    failures = 0

    def step(name: str, cmd_list: list[str], env: dict[str, str] | None = None) -> bool:
        print(format_info(name))
        res = subprocess.run(cmd_list, cwd=str(cfg.root), env=env)
        if res.returncode == 0:
            print(format_ok(name))
            return True
        else:
            print(format_fail(name))
            nonlocal failures
            failures += 1
            return False

    # 1. Formatting
    step("formatting", ["cargo", "fmt", "--all", "--", "--check"])

    # 2. Lint ABI
    step("lint (abi, host)", ["cargo", "clippy", "--locked", "-p", "malrynth-abi", "--all-targets", "--", "-D", "warnings"])

    # 3. Lint Loader
    loader_env = os.environ.copy()
    loader_env["CARGO_ENCODED_RUSTFLAGS"] = cfg.loader_encoded_rustflags
    loader_env.pop("RUSTFLAGS", None)
    step(
        "lint (loader)",
        ["cargo", "clippy", "--locked", "-p", "malboot", "--target", TARGET_LOADER, "--", "-D", "warnings"],
        env=loader_env,
    )

    # 4. Lint Kernel
    kernel_env = os.environ.copy()
    kernel_env["CARGO_ENCODED_RUSTFLAGS"] = cfg.kernel_encoded_rustflags
    kernel_env.pop("RUSTFLAGS", None)
    step(
        "lint (kernel)",
        ["cargo", "clippy", "--locked", "-p", "malrynth-kernel", "--target", TARGET_KERNEL, "--", "-D", "warnings"],
        env=kernel_env,
    )

    # 5. Lint Kernel (panic-test + fault-test)
    step(
        "lint (kernel, panic-test)",
        [
            "cargo", "clippy", "--locked", "-p", "malrynth-kernel", "--target", TARGET_KERNEL,
            "--features", "panic-test", "--", "-D", "warnings",
        ],
        env=kernel_env,
    )
    step(
        "lint (kernel, fault-test)",
        [
            "cargo", "clippy", "--locked", "-p", "malrynth-kernel", "--target", TARGET_KERNEL,
            "--features", "fault-test", "--", "-D", "warnings",
        ],
        env=kernel_env,
    )

    # 6. Unit tests
    step("unit tests (abi)", ["cargo", "test", "--locked", "-p", "malrynth-abi"])
    step("unit tests (loader memory map)", ["cargo", "test", "--locked", "-p", "malboot", "--lib"])
    step("unit tests (kernel memory)", ["cargo", "test", "--locked", "-p", "malrynth-kernel", "--lib"])

    # 7. Build
    print(format_info("build"))
    if build_image() == 0:
        print(format_ok("build"))
    else:
        print(format_fail("build"))
        failures += 1

    # 8. Boot smoke test (if requested and QEMU/OVMF present)
    if not args.skip_boot:
        boots = max(1, args.boots)
        for i in range(1, boots + 1):
            print(format_info(f"boot smoke test {i}/{boots}"))
            res = run_qemu_boot(timeout=60.0, quiet=True)
            if res.is_success:
                print(format_ok(f"boot smoke test {i}/{boots}"))
            else:
                print(format_fail(f"boot smoke test {i}/{boots}"))
                failures += 1
        print(format_info("panic path"))
        if check_panic_path(cfg.root) == 0:
            print(format_ok("panic path"))
        else:
            print(format_fail("panic path"))
            failures += 1
    else:
        print(format_warn("boot smoke tests skipped (--skip-boot)"))

    print()
    if failures == 0:
        print(format_ok("all checks passed"))
        return 0
    else:
        print(format_fail(f"{failures} check(s) failed"))
        return 1


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="malrynth",
        description="Malrynth Operating System Windows Tooling (Experimental)",
    )
    subparsers = parser.add_subparsers(dest="command", required=True)

    # doctor
    p_doctor = subparsers.add_parser("doctor", help="Inspect host and toolchain readiness")
    p_doctor.set_defaults(func=cmd_doctor)

    # build
    p_build = subparsers.add_parser("build", help="Build Malrynth loader, kernel, and ESP")
    p_build.add_argument("--debug", action="store_true", help="Build debug profile instead of release")
    p_build.add_argument("--panic-test", action="store_true", help="Build kernel with panic-test feature")
    p_build.set_defaults(func=cmd_build)

    # run
    p_run = subparsers.add_parser("run", help="Boot Malrynth image under supervised QEMU")
    p_run.add_argument("--timeout", type=float, default=60.0, help="Boot timeout in seconds (default 60)")
    p_run.add_argument("--memory-mib", type=int, default=1024, help="Guest RAM in MiB")
    p_run.add_argument("--stage", default=EXPECTED_BOOT_STAGE, help="Expected milestone stage (M0|M1A|M1B|M1C)")
    p_run.add_argument("--cpu", default="qemu64", help="QEMU CPU model (default: qemu64)")
    p_run.add_argument("--smp", type=int, default=1, help="Guest vCPU count (default: 1)")
    p_run.add_argument("--drive-image", default=None, help="Boot a raw GPT/FAT32 disk image instead of esp/")
    p_run.add_argument("--screendump", default=None, help="Capture framebuffer PPM screendump via QMP")
    p_run.add_argument("--interactive", action="store_true", help="Run QEMU interactively in console")
    p_run.add_argument("--quiet", action="store_true", help="Suppress serial output dump")
    p_run.set_defaults(func=cmd_run)

    # verify
    p_verify = subparsers.add_parser("verify", help="Validate binary artifacts in esp/")
    p_verify.set_defaults(func=cmd_verify)

    p_panic = subparsers.add_parser("check-panic-path", help="Validate deliberate kernel panic diagnostics")
    p_panic.add_argument("--timeout", type=float, default=60.0, help="Panic boot timeout in seconds")
    p_panic.add_argument("--stage", default=EXPECTED_BOOT_STAGE, help="Expected milestone stage (M0|M1A|M1B|M1C)")
    p_panic.set_defaults(func=cmd_check_panic_path)

    p_m1d = subparsers.add_parser(
        "m1d-check",
        help="Validate native M1D local-APIC/timer/MADT invariants on supported and unsupported CPUs",
    )
    p_m1d.add_argument("--timeout", type=float, default=45.0, help="Timeout per QEMU matrix case")
    p_m1d.set_defaults(func=cmd_m1d_check)

    p_fault = subparsers.add_parser(
        "check-fault-path",
        help="Validate all 10 M1C controlled CPU exception/memory-protection fault cases",
    )
    p_fault.add_argument("--timeout", type=float, default=45.0, help="Timeout per fault boot case")
    p_fault.set_defaults(func=cmd_check_fault_path)

    p_repro = subparsers.add_parser(
        "check-reproducible",
        help="Verify byte-identical loader PE and kernel ELF builds across directory lengths",
    )
    p_repro.set_defaults(func=cmd_check_reproducible)

    p_hardware = subparsers.add_parser("hardware-inspect", help="Read-only host inventory and compatibility profile")
    p_hardware.add_argument("--json", action="store_true", help="Emit machine-readable JSON")
    p_hardware.set_defaults(func=cmd_hardware_inspect)

    p_usb = subparsers.add_parser("usb-create", help="Create a disposable mock USB image")
    p_usb.add_argument("--image", required=True, help="New disposable image path")
    p_usb.add_argument("--size-mib", type=int, default=64, help="Image size in MiB (default 64)")
    p_usb.add_argument("--mock-target", required=True, help="Required mock:// target identifier")
    p_usb.add_argument("--stage-esp", action="store_true", help="Format GPT/FAT32 ESP and stage built esp/ artifacts")
    p_usb.add_argument("--esp-dir", default=None, help="Explicit ESP directory to stage into a GPT/FAT32 image")
    p_usb.add_argument("--dry-run", action="store_true", help="Plan only, create no files")
    p_usb.set_defaults(func=cmd_usb_create)

    p_usb_verify = subparsers.add_parser("usb-verify", help="Verify a disposable mock USB image and sidecar")
    p_usb_verify.add_argument("--image", required=True, help="Disposable mock image path")
    p_usb_verify.add_argument(
        "--standalone",
        action="store_true",
        help="Verify a bootable GPT+FAT32 .img directly without requiring a .mock-target sidecar",
    )
    p_usb_verify.set_defaults(func=cmd_usb_verify)

    p_usb_gui = subparsers.add_parser("usb-gui", help="Launch Malrynth USB Creator v2 GUI prototype")
    p_usb_gui.add_argument(
        "--self-test",
        action="store_true",
        help="Run automated widget-tree and controller self-test",
    )
    p_usb_gui.add_argument(
        "--headless-check",
        action="store_true",
        help="Alias for --self-test (uses xvfb-run when DISPLAY is absent)",
    )
    p_usb_gui.add_argument("--json", action="store_true", help="Emit self-test report as JSON")
    p_usb_gui.set_defaults(func=cmd_usb_gui)

    # pe-inspect
    p_pe_inspect = subparsers.add_parser("pe-inspect", help="Inspect structural PE/COFF header of a binary")
    p_pe_inspect.add_argument("file", nargs="?", default=None, help="Path to PE/EFI binary (default: esp/EFI/BOOT/BOOTX64.EFI)")
    p_pe_inspect.set_defaults(func=cmd_pe_inspect)

    # pe-diff
    p_pe_diff = subparsers.add_parser("pe-diff", help="Structurally compare two PE/COFF binaries")
    p_pe_diff.add_argument("file_a", help="First PE/EFI binary path")
    p_pe_diff.add_argument("file_b", help="Second PE/EFI binary path")
    p_pe_diff.set_defaults(func=cmd_pe_diff)

    # test
    p_test = subparsers.add_parser("test", help="Run formatting, lints, unit tests, and build")
    p_test.add_argument("--boots", type=int, default=3, help="Number of repeated boot smoke tests (default 3)")
    p_test.add_argument("--skip-boot", action="store_true", help="Skip QEMU boot smoke tests")
    p_test.set_defaults(func=cmd_test)

    args = parser.parse_args(argv)
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
