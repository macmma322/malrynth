//! Minimal 16550-compatible UART driver for early kernel diagnostics.
//!
//! This is the kernel's **only** output device at M0 and the mechanism by which the boot
//! smoke test observes success. It is deliberately polled and lock-free: it must work
//! before memory management, interrupts, scheduling or any allocator exists, and it must
//! keep working from inside a panic handler when kernel invariants are already broken.
//!
//! Status: **EXPERIMENTAL**. This driver moves to a proper user-space serial driver once
//! the driver framework exists (M4); it stays in the kernel only as a debug facility.

use crate::arch::x86_64::{inb, outb};
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, Ordering};

/// I/O port base of COM1 on IBM-PC-compatible hardware, including QEMU's `q35` machine.
const COM1_BASE: u16 = 0x3F8;

// Register offsets from the port base. With DLAB clear unless noted.
const REG_DATA: u16 = 0; // Transmit/receive buffer; divisor low when DLAB=1.
const REG_INT_ENABLE: u16 = 1; // Interrupt enable; divisor high when DLAB=1.
const REG_FIFO_CTRL: u16 = 2; // FIFO control (write).
const REG_LINE_CTRL: u16 = 3; // Line control, including the DLAB bit.
const REG_MODEM_CTRL: u16 = 4; // Modem control.
const REG_LINE_STATUS: u16 = 5; // Line status (read).
const REG_SCRATCH: u16 = 7; // 16550A scratchpad register (read/write presence check).

/// Line Status Register bit 5: transmit holding register empty.
const LSR_THR_EMPTY: u8 = 1 << 5;
/// Floating x86 ISA I/O bus value returned when no 16550 UART decodes `COM1_BASE`.
const LSR_FLOATING_BUS: u8 = 0xFF;
/// Line Control Register bit 7: Divisor Latch Access Bit.
const LCR_DLAB: u8 = 1 << 7;
/// Line Control Register value for 8 data bits, no parity, 1 stop bit.
const LCR_8N1: u8 = 0x03;

static COM1_UNAVAILABLE: AtomicBool = AtomicBool::new(false);

/// A polled 16550 UART.
#[derive(Clone, Copy)]
pub struct SerialPort {
    base: u16,
}

impl SerialPort {
    /// Creates a handle to the UART at `base` without touching the hardware.
    ///
    /// # Safety
    ///
    /// `base` must be the I/O port base of an actual 16550-compatible UART (or standard PC COM1
    /// port range), and the caller must ensure hardware access is serialized when SMP is active.
    pub const unsafe fn new(base: u16) -> Self {
        Self { base }
    }

    /// Initialises the UART for 38400 baud, 8N1, FIFOs enabled, interrupts disabled, and verifies
    /// hardware presence via `LCR` + `SCR` readback so machines with unpopulated (`0xFF`) or
    /// Super-I/O-disabled (`0x00`) `COM1` ports never hang before GOP framebuffer output.
    ///
    /// The divisor is 3 because the 16550 input clock is 115200 Hz: 115200 / 3 = 38400.
    pub fn init(self) {
        // SAFETY: every write/read below targets a documented 16550 register at `self.base`,
        // which the constructor's contract guarantees is the intended COM1 port range.
        unsafe {
            outb(self.base + REG_INT_ENABLE, 0x00); // Mask all UART interrupts.
            outb(self.base + REG_LINE_CTRL, LCR_DLAB); // Expose the divisor latch.
            outb(self.base + REG_DATA, 0x03); // Divisor low  = 3 -> 38400 baud.
            outb(self.base + REG_INT_ENABLE, 0x00); // Divisor high = 0.
            outb(self.base + REG_LINE_CTRL, LCR_8N1); // 8N1, clears DLAB.
            outb(self.base + REG_FIFO_CTRL, 0xC7); // Enable+clear FIFOs, 14-byte trigger.
            outb(self.base + REG_MODEM_CTRL, 0x03); // Assert DTR and RTS.

            // Architectural 16550A presence check: verify LCR retained `LCR_8N1` (`0x03`), LSR is
            // not floating (`0xFF`), and the scratchpad register (`REG_SCRATCH`) echoes `0x5A` and
            // `0xA5`. Both floating I/O (`0xFF`) and disabled Super-I/O (`0x00`) fail immediately.
            outb(self.base + REG_SCRATCH, 0x5A);
            let scr_a = inb(self.base + REG_SCRATCH);
            outb(self.base + REG_SCRATCH, 0xA5);
            let scr_b = inb(self.base + REG_SCRATCH);
            let lcr = inb(self.base + REG_LINE_CTRL);
            let lsr = inb(self.base + REG_LINE_STATUS);
            let present =
                lcr == LCR_8N1 && lsr != LSR_FLOATING_BUS && scr_a == 0x5A && scr_b == 0xA5;
            COM1_UNAVAILABLE.store(!present, Ordering::Release);
        }
    }

    /// Writes one byte, spinning until the transmit holding register is empty when `COM1` was
    /// verified present during [`Self::init`].
    pub fn write_byte(self, byte: u8) {
        if COM1_UNAVAILABLE.load(Ordering::Acquire) {
            return;
        }
        // SAFETY: reads the documented Line Status Register and writes the transmit
        // register of the UART at `self.base`; neither has side effects beyond the UART.
        unsafe {
            loop {
                let lsr = inb(self.base + REG_LINE_STATUS);
                if lsr == LSR_FLOATING_BUS {
                    COM1_UNAVAILABLE.store(true, Ordering::Release);
                    return;
                }
                if (lsr & LSR_THR_EMPTY) != 0 {
                    break;
                }
                core::hint::spin_loop();
            }
            outb(self.base + REG_DATA, byte);
        }
    }

    /// Writes a string, translating `\n` to CRLF so terminals render it correctly.
    pub fn write_str_raw(self, s: &str) {
        for byte in s.bytes() {
            if byte == b'\n' {
                self.write_byte(b'\r');
            }
            self.write_byte(byte);
        }
    }
}

struct SerialFmtWriter(SerialPort);

impl Write for SerialFmtWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.0.write_str_raw(s);
        Ok(())
    }
}

/// Immutable COM1 port descriptor. Using a `Copy` handle + stack-local [`SerialFmtWriter`]
/// eliminates `static mut` `&mut` aliasing UB if a CPU exception fires mid-`println!`.
/// Hardware port serialization across multiple CPUs will be added in M1F before SMP starts.
// SAFETY: `COM1_BASE` (`0x3F8`) is the architectural x86 PC COM1 port base.
const COM1: SerialPort = unsafe { SerialPort::new(COM1_BASE) };

/// Initialises COM1. Call once before [`print!`] or [`println!`].
///
/// # Safety
///
/// Must be called only from the single-threaded early-boot path before other CPUs start.
pub unsafe fn init() {
    COM1.init();
}

/// Writes formatted output to COM1 with maskable interrupts temporarily disabled (`IF == 0`
/// restored on exit) so external interrupt handlers cannot interleave UART register writes.
///
/// # Safety
///
/// Must only be reached while hardware port access is single-CPU (or spinlock-serialized in M1F).
pub unsafe fn _print(args: fmt::Arguments<'_>) {
    crate::arch::x86_64::without_interrupts(|| {
        let mut writer = SerialFmtWriter(COM1);
        let _ = writer.write_fmt(args);
    });
}

/// Writes formatted output to the kernel serial console, without a trailing newline.
#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => {{
        // Formatting happens outside the unsafe block so that caller-supplied expressions
        // are never silently granted unsafe context.
        let args = format_args!($($arg)*);
        // SAFETY: M0 is single-threaded with interrupts disabled; see serial::_print.
        unsafe { $crate::serial::_print(args) }
    }};
}

/// Writes formatted output to the kernel serial console, followed by a newline.
#[macro_export]
macro_rules! println {
    () => { $crate::print!("\n") };
    ($($arg:tt)*) => {{
        $crate::print!($($arg)*);
        $crate::print!("\n");
    }};
}
