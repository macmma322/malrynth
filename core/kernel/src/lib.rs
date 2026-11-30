//! Testable kernel subsystems shared by the bare-metal entry point and host validation.

#![no_std]
#![forbid(unsafe_op_in_unsafe_fn)]
#![deny(missing_docs)]

/// Bounded, read-only ACPI RSDP, RSDT/XSDT, and MADT parser foundation (M1E prep).
pub mod acpi;
/// Hardware-independent x86-64 descriptor layouts, exception metadata, and `#PF` decoding (M1C).
pub mod exceptions;
/// Early, non-allocating linear framebuffer diagnostics.
pub mod framebuffer;
/// Hardware-independent interrupt-vector policy and Local APIC register/MSR models (M1D).
pub mod interrupts;
/// Physical-memory ownership and allocation.
pub mod memory;
/// Deterministic monotonic time arithmetic, calibration validation, and clamping (M1D).
pub mod time;
