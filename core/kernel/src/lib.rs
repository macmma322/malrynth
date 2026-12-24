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

/// Line Status Register bit 5 of a 16550 UART: transmit holding register empty.
pub const UART_LSR_THR_EMPTY: u8 = 1 << 5;
/// Floating x86 ISA I/O bus value returned when no UART decodes the port.
pub const UART_LSR_FLOATING_BUS: u8 = 0xFF;
/// Most line-status reads made for one byte. One character takes about 260 us at 38400 baud; even
/// at an optimistic 20 ns per port read this waits 20 ms, and about 1 s at a typical 1 us per read.
pub const UART_TX_POLL_LIMIT: u32 = 1_000_000;

/// Polls `read_lsr` until the UART can accept a byte. Returns `false` if the port is absent
/// (floating bus) or still busy after [`UART_TX_POLL_LIMIT`] reads.
pub fn uart_wait_transmit_ready(mut read_lsr: impl FnMut() -> u8) -> bool {
    for _ in 0..UART_TX_POLL_LIMIT {
        let lsr = read_lsr();
        if lsr == UART_LSR_FLOATING_BUS {
            return false;
        }
        if (lsr & UART_LSR_THR_EMPTY) != 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs the wait against a port that reports `busy` for `busy_reads` reads, then ready.
    fn wait(busy: u8, busy_reads: u32) -> (bool, u32) {
        let mut reads = 0;
        let ready = uart_wait_transmit_ready(|| {
            reads += 1;
            // Backstop so an unbounded wait fails this test instead of hanging it.
            assert!(reads <= UART_TX_POLL_LIMIT, "transmit wait is unbounded");
            if reads > busy_reads {
                UART_LSR_THR_EMPTY
            } else {
                busy
            }
        });
        (ready, reads)
    }

    #[test]
    fn uart_that_never_becomes_ready_is_reported_unavailable() {
        assert_eq!(wait(0x00, u32::MAX), (false, UART_TX_POLL_LIMIT));
    }

    #[test]
    fn uart_that_becomes_ready_on_the_last_poll_succeeds() {
        assert_eq!(
            wait(0x00, UART_TX_POLL_LIMIT - 1),
            (true, UART_TX_POLL_LIMIT)
        );
        assert_eq!(wait(0x00, 0), (true, 1));
    }

    #[test]
    fn floating_uart_bus_exits_on_the_first_read() {
        assert_eq!(wait(UART_LSR_FLOATING_BUS, u32::MAX), (false, 1));
    }
}
