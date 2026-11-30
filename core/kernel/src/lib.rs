//! Testable kernel subsystems shared by the bare-metal entry point and host validation.

#![no_std]
#![forbid(unsafe_op_in_unsafe_fn)]
#![deny(missing_docs)]

/// Hardware-independent x86-64 descriptor layouts, exception metadata, and `#PF` decoding (M1C).
pub mod exceptions;
/// Early, non-allocating linear framebuffer diagnostics.
pub mod framebuffer;
/// Physical-memory ownership and allocation.
pub mod memory;
