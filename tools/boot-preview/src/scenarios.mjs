/**
 * Deterministic scenarios A through J for Malrynth Boot & Recovery Preview.
 *
 * Strictly separates verified `e2c6fe5` M1D kernel milestones (`origin: "kernel_verified"`)
 * from explicitly simulated future milestones (`origin: "simulated_future"`).
 */

import { SCHEMA_VERSION } from "./event_contract.mjs";

function ev(seq, timestampMs, type, fields = {}) {
  return Object.freeze({
    schemaVersion: SCHEMA_VERSION,
    seq,
    timestampMs,
    type,
    origin: fields.origin || "kernel_verified",
    ...fields,
  });
}

const VERIFIED_CORE_SEQUENCE = [
  ev(1, 0, "boot_phase_changed", {
    phase: "firmware_handoff",
    serialLine: "malboot: UEFI GOP linear framebuffer validated (BOOT_ABI_VERSION=3)",
  }),
  ev(2, 40, "boot_phase_changed", {
    phase: "initial_static",
    serialLine: "malboot: ExitBootServices complete; entering higher-half kernel",
  }),
  ev(3, 90, "stage_started", {
    stageId: "preparing_startup",
    detail: "Validating BootInfo header and canonical physical map",
  }),
  ev(4, 240, "stage_completed", {
    stageId: "preparing_startup",
    kernelMarker: "MALRYNTH_M1A_MEMORY_OK",
    detail: "M1A physical memory ownership active",
  }),
  ev(5, 260, "stage_started", {
    stageId: "initializing_memory",
    detail: "Installing 4-level W^X page tables and RAM-only direct map (ADR-0006/0007)",
  }),
  ev(6, 560, "stage_completed", {
    stageId: "initializing_memory",
    kernelMarker: "MALRYNTH_M1B_VMEM_OK",
    detail: "Higher-half W^X paging + WriteThrough GOP MMIO mapped",
  }),
  ev(7, 590, "stage_started", {
    stageId: "initializing_exceptions",
    detail: "Loading GDT, 64-bit TSS (IST1 double-fault stack), and 256-entry IDT",
  }),
  ev(8, 860, "stage_completed", {
    stageId: "initializing_exceptions",
    kernelMarker: "MALRYNTH_M1C_EXCEPTIONS_OK",
    detail: "Exception table and #BP self-test verified",
  }),
  ev(9, 890, "stage_started", {
    stageId: "initializing_time",
    detail: "Calibrating Local APIC monotonic timer",
  }),
  ev(10, 1180, "stage_completed", {
    stageId: "initializing_time",
    kernelMarker: "MALRYNTH_M1D_LOCAL_TIMER_OK",
    detail: "Monotonic timer verified",
  }),
  ev(11, 1210, "stage_started", {
    stageId: "initializing_interrupts",
    detail: "Parsing ACPI MADT and routing I/O APIC GSI 2 -> vector 0x31",
  }),
  ev(12, 1520, "stage_completed", {
    stageId: "initializing_interrupts",
    kernelMarker: "MALRYNTH_M1D_IOAPIC_OK",
    serialLine: "MALRYNTH_M1D_IOAPIC_OK\n[ 1520 ms] MALRYNTH_M1E_MADT_OK",
    detail: "MADT + I/O APIC routing verified",
  }),
];

export const SCENARIOS = Object.freeze({
  A_fast_boot: Object.freeze({
    id: "A_fast_boot",
    recommendedMode: "standard",
    recommendedMotion: "normal",
    durationMs: 110,
    events: [
      ev(1, 0, "boot_phase_changed", {
        phase: "initial_static",
        serialLine: "malboot: fast NVMe/UEFI handoff (BOOT_ABI_VERSION=3)",
      }),
      ev(2, 25, "stage_completed", {
        stageId: "preparing_startup",
        kernelMarker: "MALRYNTH_M1A_MEMORY_OK",
        detail: "Physical memory verified",
      }),
      ev(3, 50, "stage_completed", {
        stageId: "initializing_memory",
        kernelMarker: "MALRYNTH_M1B_VMEM_OK",
        detail: "Higher-half paging active",
      }),
      ev(4, 75, "stage_completed", {
        stageId: "initializing_exceptions",
        kernelMarker: "MALRYNTH_M1C_EXCEPTIONS_OK",
        detail: "GDT/TSS/IDT active",
      }),
      ev(5, 95, "stage_completed", {
        stageId: "initializing_interrupts",
        kernelMarker: "MALRYNTH_M1D_IOAPIC_OK",
        detail: "LAPIC + I/O APIC ready",
      }),
      ev(6, 110, "handoff_ready", {
        target: "kernel_m1d_idle",
        detail: "Fast boot completed at 110 ms — immediate transition with 0 ms hold",
      }),
    ],
  }),

  B_normal_boot: Object.freeze({
    id: "B_normal_boot",
    recommendedMode: "standard",
    recommendedMotion: "normal",
    durationMs: 2850,
    events: [
      ...VERIFIED_CORE_SEQUENCE,
      ev(13, 1580, "stage_started", {
        origin: "simulated_future",
        stageId: "preparing_devices",
        detail: "Simulated (M4 target): enumerating IOMMU-confined user-space drivers",
      }),
      ev(14, 1980, "stage_completed", {
        origin: "simulated_future",
        stageId: "preparing_devices",
        detail: "Simulated (M4 target): core storage & input drivers ready",
      }),
      ev(15, 2020, "stage_started", {
        origin: "simulated_future",
        stageId: "starting_services",
        detail: "Simulated (M5 target): launching capability-scoped system services",
      }),
      ev(16, 2440, "stage_completed", {
        origin: "simulated_future",
        stageId: "starting_services",
        detail: "Simulated (M5 target): VFS and service broker active",
      }),
      ev(17, 2480, "stage_started", {
        origin: "simulated_future",
        stageId: "preparing_desktop",
        detail: "Simulated (M6 target): handoff to native display compositor",
      }),
      ev(18, 2820, "stage_completed", {
        origin: "simulated_future",
        stageId: "preparing_desktop",
        detail: "Simulated (M6 target): compositor surface ready",
      }),
      ev(19, 2850, "handoff_ready", {
        origin: "simulated_future",
        target: "simulated_desktop_session",
        detail: "Simulated future desktop session ready — 0 ms hold",
      }),
    ],
  }),

  C_slow_init: Object.freeze({
    id: "C_slow_init",
    recommendedMode: "standard",
    recommendedMotion: "normal",
    durationMs: 6400,
    events: [
      ...VERIFIED_CORE_SEQUENCE.slice(0, 10),
      ev(11, 1240, "stage_started", {
        stageId: "initializing_interrupts",
        detail: "Waiting for extended ACPI MADT / firmware APIC verification (honest indeterminate state)",
      }),
      ev(12, 1300, "progress_unavailable", {
        detail: "Remaining duration unknown — displaying honest indeterminate indicator only",
      }),
    ],
  }),

  D_recoverable_warning: Object.freeze({
    id: "D_recoverable_warning",
    recommendedMode: "standard",
    recommendedMotion: "normal",
    durationMs: 2600,
    events: [
      ...VERIFIED_CORE_SEQUENCE,
      ev(13, 1600, "stage_started", {
        origin: "simulated_future",
        stageId: "preparing_devices",
        detail: "Simulated (M4 target): probing optional secondary peripheral",
      }),
      ev(14, 1860, "warning_issued", {
        origin: "simulated_future",
        stageId: "preparing_devices",
        code: "WARN_OPTIONAL_DEVICE_UNAVAILABLE",
        detail: "Simulated (M4): Optional secondary audio/PCIe device did not respond; continuing with core functionality.",
      }),
      ev(15, 2050, "stage_skipped", {
        origin: "simulated_future",
        stageId: "preparing_devices",
        detail: "Optional peripheral skipped; required devices operational.",
      }),
      ev(16, 2120, "stage_started", {
        origin: "simulated_future",
        stageId: "starting_services",
        detail: "Simulated (M5 target): starting remaining core services",
      }),
      ev(17, 2520, "stage_completed", {
        origin: "simulated_future",
        stageId: "starting_services",
        detail: "Core services operational with 1 retained warning",
      }),
      ev(18, 2600, "handoff_ready", {
        origin: "simulated_future",
        target: "simulated_desktop_session",
      }),
    ],
  }),

  E_unsupported_hardware: Object.freeze({
    id: "E_unsupported_hardware",
    recommendedMode: "standard",
    recommendedMotion: "normal",
    durationMs: 1100,
    events: [
      ...VERIFIED_CORE_SEQUENCE.slice(0, 8),
      ev(9, 900, "stage_started", {
        stageId: "initializing_time",
        detail: "Querying CPUID Local APIC presence",
      }),
      ev(10, 1080, "unsupported_hardware", {
        code: "ERR_CPU_LACKS_LOCAL_APIC",
        stageId: "initializing_time",
        requirement: "x86-64 Hardware Local APIC (CPUID.01H:EDX.APIC = 1)",
        detail: "The processor did not report an enabled Local APIC required for Malrynth monotonic timing and interrupt delivery.",
        evidence: [
          "Check: CPUID.01H:EDX[bit 9] == 0 (CpuLacksLocalApic)",
          "Boot ABI: v3 · Kernel: 0.0.1-dev (ABI-V3 RELEASE)",
          "Completed prior stages: M1A, M1B, M1C",
          "Terminal marker: MALRYNTH_M0_BOOT_FAIL",
        ],
      }),
    ],
  }),

  F_fatal_boot_failure: Object.freeze({
    id: "F_fatal_boot_failure",
    recommendedMode: "standard",
    recommendedMotion: "normal",
    durationMs: 920,
    events: [
      ...VERIFIED_CORE_SEQUENCE.slice(0, 5),
      ev(6, 780, "stage_failed", {
        stageId: "initializing_memory",
        code: "ERR_FB_DIRECT_MAP_CACHE_ALIAS",
        fatal: true,
        detail: "Framebuffer MMIO physical range overlapped WB RAM direct map (ADR-0006 invariant refused).",
        evidence: [
          "Error: FramebufferError::DirectMapCacheAlias",
          "Stage: M1B higher-half virtual memory & MMIO mapping",
          "Invariant: ADR-0006 RAM-only direct map disjoint from MMIO window",
          "Terminal marker: MALRYNTH_M0_BOOT_FAIL",
        ],
      }),
    ],
  }),

  G_kernel_panic: Object.freeze({
    id: "G_kernel_panic",
    recommendedMode: "standard",
    recommendedMotion: "normal",
    durationMs: 960,
    events: [
      ...VERIFIED_CORE_SEQUENCE.slice(0, 8),
      ev(9, 920, "kernel_panic", {
        code: "EXC_0E_PAGE_FAULT",
        category: "Kernel Page Fault (#PF · Protection Violation)",
        stageId: "initializing_exceptions",
        reference: "MLR-PF-0E-0003-W",
        detail: "Supervisor write attempted to read-only kernel page (CR0.WP=1 protection enforced).",
        exception: {
          vector: "0x0E (#PF)",
          errorCode: "0x0000000000000003 (P=1, W=1, U=0, RSVD=0, I/D=0)",
          faultAddress: "0xFFFF_FFFF_8001_2040",
          rip: "0xFFFF_FFFF_8000_4A18",
          rsp: "0xFFFF_E000_0001_3F40",
          cs: "0x0008",
          rflags: "0x0000000000010046",
          stack: "boot_stack (guarded, IST1 ready for #DF)",
          serialMirrored: true,
        },
      }),
    ],
  }),

  H_recovery_mode: Object.freeze({
    id: "H_recovery_mode",
    recommendedMode: "standard",
    recommendedMotion: "normal",
    durationMs: 420,
    events: [
      ...VERIFIED_CORE_SEQUENCE.slice(0, 4),
      ev(5, 400, "recovery_requested", {
        origin: "simulated_future",
        reason: "Offline recovery interface concept preview (M5 / H3 future target).",
      }),
    ],
  }),

  I_reduced_motion: Object.freeze({
    id: "I_reduced_motion",
    recommendedMode: "standard",
    recommendedMotion: "reduced",
    durationMs: 1850,
    events: [
      ...VERIFIED_CORE_SEQUENCE,
      ev(13, 1850, "handoff_ready", {
        target: "kernel_m1d_idle",
        detail: "Verified M1D kernel ready with reduced motion active — zero information lost",
      }),
    ],
  }),

  J_renderer_unavailable: Object.freeze({
    id: "J_renderer_unavailable",
    recommendedMode: "diagnostic",
    recommendedMotion: "static",
    durationMs: 1650,
    events: [
      ev(1, 0, "renderer_status", {
        available: false,
        reason: "FramebufferError::NotPresent (headless UEFI or unsupported BitMask format)",
      }),
      ...VERIFIED_CORE_SEQUENCE.slice(2),
      ev(13, 1650, "handoff_ready", {
        target: "kernel_m1d_idle",
        detail: "Kernel completed full M1D boot via serial console without graphics",
      }),
    ],
  }),
});

export const SCENARIO_ORDER = Object.freeze(Object.keys(SCENARIOS));

export const RECOVERY_ACTIONS = Object.freeze([
  Object.freeze({
    id: "continue_startup",
    group: "safe",
    status: "simulated",
    destructive: false,
    requiresConfirm: false,
  }),
  Object.freeze({
    id: "view_diagnostics",
    group: "safe",
    status: "readonly",
    destructive: false,
    requiresConfirm: false,
  }),
  Object.freeze({
    id: "hardware_compat",
    group: "safe",
    status: "readonly",
    destructive: false,
    requiresConfirm: false,
  }),
  Object.freeze({
    id: "verify_integrity",
    group: "safe",
    status: "simulated",
    destructive: false,
    requiresConfirm: false,
    demonstratesDeterminateProgress: true,
  }),
  Object.freeze({
    id: "reduced_boot",
    group: "safe",
    status: "simulated",
    destructive: false,
    requiresConfirm: false,
  }),
  Object.freeze({
    id: "known_good",
    group: "safe",
    status: "simulated",
    destructive: false,
    requiresConfirm: false,
  }),
  Object.freeze({
    id: "update_history",
    group: "safe",
    status: "readonly",
    destructive: false,
    requiresConfirm: false,
  }),
  Object.freeze({
    id: "restart",
    group: "safe",
    status: "simulated",
    destructive: false,
    requiresConfirm: false,
  }),
  Object.freeze({
    id: "shut_down",
    group: "safe",
    status: "simulated",
    destructive: false,
    requiresConfirm: false,
  }),
  Object.freeze({
    id: "restore_state",
    group: "protected",
    status: "unavailable",
    destructive: true,
    requiresConfirm: true,
  }),
  Object.freeze({
    id: "recovery_terminal",
    group: "protected",
    status: "unavailable",
    destructive: false,
    requiresConfirm: true,
  }),
]);
