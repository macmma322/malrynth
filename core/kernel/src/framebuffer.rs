//! Early, non-allocating linear framebuffer diagnostics.
//!
//! Validates UEFI GOP framebuffer geometry and M1A ownership reservation before writing any
//! pixel, and renders a fixed-grid status display using an embedded 8x8 bitmap font.
//!
//! All geometry checks, pixel encoding, font lookup, and layout logic are safe Rust and
//! unit-tested on the host against in-memory buffers. Only [`MmioPixelSink::write_pixel`]
//! performs volatile MMIO writes inside the validated, exclusively reserved framebuffer range.

use crate::memory::{CanonicalRegion, OwnershipKind, PAGE_SIZE, PhysicalAddress, PhysicalFrame};
use core::fmt::{self, Write};
use malrynth_abi::{BootInfo, Framebuffer, PixelFormat};

/// Pixel dimensions of each bitmap glyph cell.
pub const GLYPH_WIDTH: u32 = 8;
/// Vertical dimensions of each bitmap glyph cell.
pub const GLYPH_HEIGHT: u32 = 8;

/// Reasons an early framebuffer cannot be used for diagnostics.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FramebufferError {
    /// No framebuffer was reported by the loader.
    NotPresent,
    /// Pixel format is `None` or unsupported for 32-bit linear writes.
    UnsupportedFormat,
    /// Base address is zero or not 4-byte aligned.
    InvalidBaseAddress,
    /// Width, height, or stride is invalid (`width == 0`, `height == 0`, or `stride_px < width`).
    InvalidGeometry,
    /// Stride/height/byte size arithmetic overflowed or exceeded `fb.size`.
    SizeMismatch,
    /// Physical address range overflowed 64-bit or host pointer address space.
    AddressOverflow,
    /// The framebuffer physical range was not exclusively reserved as `OwnershipKind::Framebuffer`.
    NotExclusivelyReserved,
}

impl fmt::Display for FramebufferError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotPresent => f.write_str("not present"),
            Self::UnsupportedFormat => f.write_str("unsupported pixel format"),
            Self::InvalidBaseAddress => f.write_str("invalid base address"),
            Self::InvalidGeometry => f.write_str("invalid width/height/stride"),
            Self::SizeMismatch => f.write_str("reported size smaller than pixel buffer"),
            Self::AddressOverflow => f.write_str("physical range overflows address space"),
            Self::NotExclusivelyReserved => {
                f.write_str("physical range not exclusively reserved as framebuffer")
            }
        }
    }
}

/// A validated, bounds-checked linear framebuffer descriptor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ValidatedFramebuffer {
    base_phys: u64,
    size: u64,
    width: u32,
    height: u32,
    stride_px: u32,
    format: PixelFormat,
}

impl ValidatedFramebuffer {
    /// Returns the validated physical base address.
    #[must_use]
    pub const fn base_phys(self) -> u64 {
        self.base_phys
    }

    /// Returns the validated backing buffer size in bytes.
    #[must_use]
    pub const fn size(self) -> u64 {
        self.size
    }

    /// Returns the visible width in pixels.
    #[must_use]
    pub const fn width(self) -> u32 {
        self.width
    }

    /// Returns the visible height in pixels.
    #[must_use]
    pub const fn height(self) -> u32 {
        self.height
    }

    /// Returns pixels per scanline.
    #[must_use]
    pub const fn stride_px(self) -> u32 {
        self.stride_px
    }

    /// Returns the validated 32-bit pixel format.
    #[must_use]
    pub const fn format(self) -> PixelFormat {
        self.format
    }

    /// Validates framebuffer geometry and bounds from [`BootInfo`] without checking reservation.
    pub fn validate_geometry(info: &BootInfo) -> Result<Self, FramebufferError> {
        if info.framebuffer_present == 0 {
            return Err(FramebufferError::NotPresent);
        }
        Self::validate_raw(&info.framebuffer)
    }

    /// Validates raw [`Framebuffer`] geometry, alignment, and byte-size bounds.
    pub fn validate_raw(fb: &Framebuffer) -> Result<Self, FramebufferError> {
        match fb.format {
            PixelFormat::Bgrx8888 | PixelFormat::Rgbx8888 => {}
            PixelFormat::None => return Err(FramebufferError::UnsupportedFormat),
        }
        if fb.base_phys == 0 || !fb.base_phys.is_multiple_of(4) {
            return Err(FramebufferError::InvalidBaseAddress);
        }
        if fb.width == 0 || fb.height == 0 || fb.stride_px < fb.width {
            return Err(FramebufferError::InvalidGeometry);
        }

        let stride_bytes = u64::from(fb.stride_px)
            .checked_mul(4)
            .ok_or(FramebufferError::SizeMismatch)?;
        let required_bytes = stride_bytes
            .checked_mul(u64::from(fb.height))
            .ok_or(FramebufferError::SizeMismatch)?;
        if required_bytes == 0 || fb.size < required_bytes {
            return Err(FramebufferError::SizeMismatch);
        }

        let end_phys = fb
            .base_phys
            .checked_add(fb.size)
            .ok_or(FramebufferError::AddressOverflow)?;
        if usize::try_from(end_phys).is_err() {
            return Err(FramebufferError::AddressOverflow);
        }

        Ok(Self {
            base_phys: fb.base_phys,
            size: fb.size,
            width: fb.width,
            height: fb.height,
            stride_px: fb.stride_px,
            format: fb.format,
        })
    }

    /// Validates both geometry and exclusive M1A [`OwnershipKind::Framebuffer`] reservation.
    pub fn validate_reserved(
        info: &BootInfo,
        canonical: &[CanonicalRegion],
    ) -> Result<Self, FramebufferError> {
        let validated = Self::validate_geometry(info)?;
        if !is_exclusively_reserved(validated.base_phys, validated.size, canonical) {
            return Err(FramebufferError::NotExclusivelyReserved);
        }
        Ok(validated)
    }

    /// Encodes a `0x00RRGGBB` RGB color into the native 32-bit little-endian pixel word.
    #[must_use]
    pub const fn encode_rgb(self, rgb: u32) -> u32 {
        let r = (rgb >> 16) & 0xFF;
        let g = (rgb >> 8) & 0xFF;
        let b = rgb & 0xFF;
        match self.format {
            PixelFormat::Bgrx8888 => (r << 16) | (g << 8) | b,
            PixelFormat::Rgbx8888 => (b << 16) | (g << 8) | r,
            PixelFormat::None => 0,
        }
    }

    /// Computes the pixel word index for `(x, y)` if inside `[0..width) x [0..height)`.
    #[must_use]
    pub const fn pixel_index(self, x: u32, y: u32) -> Option<usize> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let Some(row_px) = (y as u64).checked_mul(self.stride_px as u64) else {
            return None;
        };
        let Some(offset_px) = row_px.checked_add(x as u64) else {
            return None;
        };
        let Some(byte_offset) = offset_px.checked_mul(4) else {
            return None;
        };
        let Some(byte_end) = byte_offset.checked_add(4) else {
            return None;
        };
        if byte_end > self.size || offset_px > usize::MAX as u64 {
            return None;
        }
        Some(offset_px as usize)
    }
}

/// Checks that every 4 KiB frame covered by `[base_phys, base_phys + size)` is owned solely
/// by [`OwnershipKind::Framebuffer`] in the sorted, non-overlapping canonical region map.
#[must_use]
pub fn is_exclusively_reserved(base_phys: u64, size: u64, canonical: &[CanonicalRegion]) -> bool {
    if size == 0 {
        return false;
    }
    let Some(end_phys) = base_phys.checked_add(size) else {
        return false;
    };
    let Some(start_aligned) = PhysicalAddress::new(base_phys).align_down(PAGE_SIZE) else {
        return false;
    };
    let Some(end_aligned) = PhysicalAddress::new(end_phys).checked_align_up(PAGE_SIZE) else {
        return false;
    };
    let Some(start_frame) = PhysicalFrame::from_address(start_aligned) else {
        return false;
    };
    let Some(end_frame) = PhysicalFrame::from_address(end_aligned) else {
        return false;
    };
    if start_frame.number() >= end_frame.number() {
        return false;
    }

    let mut cursor = start_frame.number();
    for region in canonical {
        if region.frames.end.number() <= cursor {
            continue;
        }
        if region.frames.start.number() > cursor {
            return false;
        }
        if region.kind != OwnershipKind::Framebuffer {
            return false;
        }
        if region.frames.end.number() >= end_frame.number() {
            return true;
        }
        cursor = region.frames.end.number();
    }
    false
}

/// Sink abstraction for writing encoded 32-bit pixels, testable with host slice buffers.
pub trait PixelSink {
    /// Writes an encoded 32-bit pixel value at pixel index `pixel_index`.
    fn write_pixel(&mut self, pixel_index: usize, encoded_pixel: u32);
}

/// Safe host-memory pixel sink backed by a mutable `u32` slice.
pub struct SlicePixelSink<'a> {
    pixels: &'a mut [u32],
}

impl<'a> SlicePixelSink<'a> {
    /// Wraps a mutable pixel buffer for host testing.
    pub fn new(pixels: &'a mut [u32]) -> Self {
        Self { pixels }
    }
}

impl PixelSink for SlicePixelSink<'_> {
    fn write_pixel(&mut self, pixel_index: usize, encoded_pixel: u32) {
        if let Some(slot) = self.pixels.get_mut(pixel_index) {
            *slot = encoded_pixel;
        }
    }
}

/// Bare-metal volatile MMIO sink for an exclusively reserved identity-mapped framebuffer.
pub struct MmioPixelSink {
    fb: ValidatedFramebuffer,
}

impl MmioPixelSink {
    /// Creates an MMIO pixel sink for a validated, reserved framebuffer.
    ///
    /// # Safety
    ///
    /// The caller must guarantee that `fb.base_phys()` is 4-byte aligned, that
    /// `fb.base_phys() + fb.size()` does not overflow, and that `[fb.base_phys(), fb.base_phys() + fb.size())`
    /// is identity-mapped for writing and exclusively reserved so no Rust references alias it.
    #[must_use]
    pub const unsafe fn new(fb: ValidatedFramebuffer) -> Self {
        Self { fb }
    }
}

impl PixelSink for MmioPixelSink {
    fn write_pixel(&mut self, pixel_index: usize, encoded_pixel: u32) {
        if !self.fb.base_phys.is_multiple_of(4) {
            return;
        }
        let Some(byte_offset) = (pixel_index as u64).checked_mul(4) else {
            return;
        };
        if byte_offset
            .checked_add(4)
            .is_none_or(|end| end > self.fb.size)
        {
            return;
        }
        let Some(phys_addr) = self.fb.base_phys.checked_add(byte_offset) else {
            return;
        };
        let Ok(addr_usize) = usize::try_from(phys_addr) else {
            return;
        };
        let addr = addr_usize as *mut u32;
        // SAFETY: `MmioPixelSink::new` requires `[fb.base_phys, fb.base_phys + fb.size)` to be
        // mapped and exclusively owned framebuffer MMIO; bounds, non-overflow, and 4-byte
        // alignment are checked immediately above.
        unsafe {
            core::ptr::write_volatile(addr, encoded_pixel);
        }
    }
}

/// Summary fields rendered on the early boot diagnostic screen.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DiagnosticSnapshot<'a> {
    /// Kernel version string.
    pub version: &'a str,
    /// Boot stage identifier (e.g., `"M1A (PHYSICAL MEMORY)"`).
    pub stage: &'a str,
    /// Number of physical frames represented by the M1A map.
    pub represented_frames: u64,
    /// Number of allocatable frames.
    pub allocatable_frames: u64,
    /// Number of reserved frames.
    pub reserved_frames: u64,
    /// Number of free frames after self-check.
    pub free_frames: u64,
    /// Physical address of the ACPI 2.0+ RSDP, or `0` if absent.
    pub acpi_rsdp_phys: u64,
}

/// Fixed-size stack line buffer implementing [`core::fmt::Write`] without heap allocation.
struct LineBuf<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> LineBuf<N> {
    const fn new() -> Self {
        Self {
            bytes: [0; N],
            len: 0,
        }
    }

    fn as_str(&self) -> &str {
        self.bytes
            .get(..self.len)
            .and_then(|bytes| core::str::from_utf8(bytes).ok())
            .unwrap_or("")
    }
}

impl<const N: usize> Write for LineBuf<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for ch in s.chars() {
            let mut tmp = [0u8; 4];
            let encoded = ch.encode_utf8(&mut tmp).as_bytes();
            if self.len + encoded.len() > N {
                break;
            }
            self.bytes[self.len..self.len + encoded.len()].copy_from_slice(encoded);
            self.len += encoded.len();
        }
        Ok(())
    }
}

/// Visual styling parameters for early bitmap text rendering.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TextStyle {
    /// Integer scaling factor (`>= 1`).
    pub scale: u32,
    /// Foreground `0x00RRGGBB` color.
    pub fg_rgb: u32,
    /// Background `0x00RRGGBB` color.
    pub bg_rgb: u32,
}

/// Renders the early boot diagnostic grid onto any [`PixelSink`].
pub fn render_boot_diagnostics<S: PixelSink>(
    fb: ValidatedFramebuffer,
    sink: &mut S,
    snapshot: &DiagnosticSnapshot<'_>,
) {
    const BG: u32 = 0x101820;
    const HEADER_BG: u32 = 0x1E3A5F;
    const PANEL_BG: u32 = 0x16222E;
    const BORDER: u32 = 0x2F4F6F;
    const TEXT: u32 = 0xE6EDF3;
    const MUTED: u32 = 0x9FB3C8;
    const OK_GREEN: u32 = 0x3FB950;

    let scale = if fb.width >= 1024 && fb.height >= 600 {
        2u32
    } else {
        1u32
    };
    let cell_h = GLYPH_HEIGHT * scale + 6 * scale;
    let margin = 16 * scale;

    fill_rect(fb, sink, 0, 0, fb.width, fb.height, BG);
    let header_h = (GLYPH_HEIGHT + 12) * scale;
    fill_rect(fb, sink, 0, 0, fb.width, header_h, HEADER_BG);
    draw_text(
        fb,
        sink,
        margin,
        6 * scale,
        TextStyle {
            scale,
            fg_rgb: TEXT,
            bg_rgb: HEADER_BG,
        },
        "MALRYNTH EARLY DIAGNOSTICS",
    );

    let panel_x = margin;
    let panel_y = header_h + margin;
    let panel_w = fb.width.saturating_sub(margin * 2);
    let panel_h = (cell_h * 7 + 16 * scale).min(fb.height.saturating_sub(panel_y + margin));
    if panel_w > 4 && panel_h > 4 {
        fill_rect(fb, sink, panel_x, panel_y, panel_w, panel_h, BORDER);
        fill_rect(
            fb,
            sink,
            panel_x + 2,
            panel_y + 2,
            panel_w - 4,
            panel_h - 4,
            PANEL_BG,
        );
    }

    let text_x = panel_x + 10 * scale;
    let mut y = panel_y + 10 * scale;
    let text_style = TextStyle {
        scale,
        fg_rgb: TEXT,
        bg_rgb: PANEL_BG,
    };
    let muted_style = TextStyle {
        scale,
        fg_rgb: MUTED,
        bg_rgb: PANEL_BG,
    };
    let ok_style = TextStyle {
        scale,
        fg_rgb: OK_GREEN,
        bg_rgb: PANEL_BG,
    };

    let mut line = LineBuf::<96>::new();
    let _ = write!(line, "STAGE:   {}", snapshot.stage);
    draw_text(fb, sink, text_x, y, text_style, line.as_str());
    y += cell_h;

    let mut line = LineBuf::<96>::new();
    let _ = write!(
        line,
        "KERNEL:  {}  ARCH: x86_64  BOOT: UEFI",
        snapshot.version
    );
    draw_text(fb, sink, text_x, y, muted_style, line.as_str());
    y += cell_h;

    let fmt_name = match fb.format {
        PixelFormat::Bgrx8888 => "BGRX8888",
        PixelFormat::Rgbx8888 => "RGBX8888",
        PixelFormat::None => "NONE",
    };
    let mut line = LineBuf::<96>::new();
    let _ = write!(
        line,
        "GOP FB:  {}x{} STRIDE {} {} @ {:#018x}",
        fb.width, fb.height, fb.stride_px, fmt_name, fb.base_phys
    );
    draw_text(fb, sink, text_x, y, muted_style, line.as_str());
    y += cell_h;

    let mut line = LineBuf::<96>::new();
    let _ = write!(
        line,
        "FRAMES:  REPR={} ALLOC={} RESV={} FREE={}",
        snapshot.represented_frames,
        snapshot.allocatable_frames,
        snapshot.reserved_frames,
        snapshot.free_frames
    );
    draw_text(fb, sink, text_x, y, text_style, line.as_str());
    y += cell_h;

    let mut line = LineBuf::<96>::new();
    if snapshot.acpi_rsdp_phys != 0 {
        let _ = write!(line, "RSDP:    {:#018x}", snapshot.acpi_rsdp_phys);
    } else {
        let _ = write!(line, "RSDP:    NOT FOUND");
    }
    draw_text(fb, sink, text_x, y, muted_style, line.as_str());
    y += cell_h;

    draw_text(
        fb,
        sink,
        text_x,
        y,
        ok_style,
        "STATUS:  OK (M0 + M1A PHYSICAL OWNERSHIP)",
    );
}

/// Renders a high-contrast panic banner onto the framebuffer without allocating.
pub fn render_panic_banner<S: PixelSink>(
    fb: ValidatedFramebuffer,
    sink: &mut S,
    location: Option<(&str, u32, u32)>,
) {
    const PANIC_BG: u32 = 0x7A1111;
    const TEXT: u32 = 0xFFFFFF;
    const SUBTEXT: u32 = 0xFFD6D6;

    let scale = if fb.width >= 1024 && fb.height >= 600 {
        2u32
    } else {
        1u32
    };
    let margin = 16 * scale;
    let banner_h = ((GLYPH_HEIGHT * 3 + 28) * scale).min(fb.height);
    fill_rect(fb, sink, 0, 0, fb.width, banner_h, PANIC_BG);
    draw_text(
        fb,
        sink,
        margin,
        6 * scale,
        TextStyle {
            scale,
            fg_rgb: TEXT,
            bg_rgb: PANIC_BG,
        },
        "KERNEL PANIC - SEE SERIAL CONSOLE",
    );

    if let Some((file, line_no, col_no)) = location {
        let mut buf = LineBuf::<96>::new();
        let _ = write!(buf, "AT {file}:{line_no}:{col_no}");
        draw_text(
            fb,
            sink,
            margin,
            (GLYPH_HEIGHT + 12) * scale,
            TextStyle {
                scale,
                fg_rgb: SUBTEXT,
                bg_rgb: PANIC_BG,
            },
            buf.as_str(),
        );
    }
}

/// Fills a clipped rectangle in the framebuffer.
pub fn fill_rect<S: PixelSink>(
    fb: ValidatedFramebuffer,
    sink: &mut S,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    rgb: u32,
) {
    let x_end = x.saturating_add(width).min(fb.width);
    let y_end = y.saturating_add(height).min(fb.height);
    if x >= x_end || y >= y_end {
        return;
    }
    let encoded = fb.encode_rgb(rgb);
    for py in y..y_end {
        for px in x..x_end {
            if let Some(index) = fb.pixel_index(px, py) {
                sink.write_pixel(index, encoded);
            }
        }
    }
}

/// Draws ASCII text using the embedded 8x8 bitmap font with clipping.
pub fn draw_text<S: PixelSink>(
    fb: ValidatedFramebuffer,
    sink: &mut S,
    start_x: u32,
    start_y: u32,
    style: TextStyle,
    text: &str,
) {
    let scale = style.scale.max(1);
    let fg = fb.encode_rgb(style.fg_rgb);
    let bg = fb.encode_rgb(style.bg_rgb);
    let step_x = GLYPH_WIDTH.saturating_mul(scale);

    let mut cursor_x = start_x;
    for byte in text.bytes() {
        if cursor_x >= fb.width {
            break;
        }
        let glyph = glyph_8x8(byte);
        for (row_idx, row_bits) in glyph.iter().enumerate() {
            let base_y = start_y.saturating_add((row_idx as u32).saturating_mul(scale));
            if base_y >= fb.height {
                break;
            }
            for col_idx in 0..8u32 {
                let on = (row_bits & (0x80 >> col_idx)) != 0;
                let color = if on { fg } else { bg };
                let base_x = cursor_x.saturating_add(col_idx.saturating_mul(scale));
                if base_x >= fb.width {
                    break;
                }
                for sy in 0..scale {
                    let py = base_y.saturating_add(sy);
                    if py >= fb.height {
                        break;
                    }
                    for sx in 0..scale {
                        let px = base_x.saturating_add(sx);
                        if px >= fb.width {
                            break;
                        }
                        if let Some(index) = fb.pixel_index(px, py) {
                            sink.write_pixel(index, color);
                        }
                    }
                }
            }
        }
        cursor_x = cursor_x.saturating_add(step_x);
    }
}

/// Returns an 8x8 monochrome glyph bitmap (MSB leftmost) for an ASCII byte.
#[must_use]
pub const fn glyph_8x8(ch: u8) -> [u8; 8] {
    let upper = if ch >= b'a' && ch <= b'z' {
        ch - 32
    } else {
        ch
    };
    match upper {
        b' ' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
        b'!' => [0x18, 0x18, 0x18, 0x18, 0x18, 0x00, 0x18, 0x00],
        b'"' => [0x6C, 0x6C, 0x24, 0x00, 0x00, 0x00, 0x00, 0x00],
        b'#' => [0x24, 0x7E, 0x24, 0x24, 0x7E, 0x24, 0x00, 0x00],
        b'%' => [0x62, 0x64, 0x08, 0x10, 0x26, 0x46, 0x00, 0x00],
        b'&' => [0x30, 0x48, 0x30, 0x52, 0x4C, 0x32, 0x00, 0x00],
        b'\'' => [0x18, 0x18, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00],
        b'(' => [0x0C, 0x18, 0x30, 0x30, 0x30, 0x18, 0x0C, 0x00],
        b')' => [0x30, 0x18, 0x0C, 0x0C, 0x0C, 0x18, 0x30, 0x00],
        b'*' => [0x00, 0x44, 0x28, 0x7C, 0x28, 0x44, 0x00, 0x00],
        b'+' => [0x00, 0x10, 0x10, 0x7C, 0x10, 0x10, 0x00, 0x00],
        b',' => [0x00, 0x00, 0x00, 0x00, 0x18, 0x18, 0x30, 0x00],
        b'-' => [0x00, 0x00, 0x00, 0x7E, 0x00, 0x00, 0x00, 0x00],
        b'.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x18, 0x18, 0x00],
        b'/' => [0x04, 0x08, 0x10, 0x20, 0x40, 0x00, 0x00, 0x00],
        b'0' => [0x3C, 0x66, 0x6E, 0x76, 0x66, 0x66, 0x3C, 0x00],
        b'1' => [0x18, 0x38, 0x18, 0x18, 0x18, 0x18, 0x7E, 0x00],
        b'2' => [0x3C, 0x66, 0x06, 0x1C, 0x30, 0x60, 0x7E, 0x00],
        b'3' => [0x3C, 0x66, 0x06, 0x1C, 0x06, 0x66, 0x3C, 0x00],
        b'4' => [0x0C, 0x1C, 0x3C, 0x6C, 0x7E, 0x0C, 0x0C, 0x00],
        b'5' => [0x7E, 0x60, 0x7C, 0x06, 0x06, 0x66, 0x3C, 0x00],
        b'6' => [0x3C, 0x60, 0x7C, 0x66, 0x66, 0x66, 0x3C, 0x00],
        b'7' => [0x7E, 0x06, 0x0C, 0x18, 0x30, 0x30, 0x30, 0x00],
        b'8' => [0x3C, 0x66, 0x66, 0x3C, 0x66, 0x66, 0x3C, 0x00],
        b'9' => [0x3C, 0x66, 0x66, 0x3E, 0x06, 0x0C, 0x38, 0x00],
        b':' => [0x00, 0x18, 0x18, 0x00, 0x18, 0x18, 0x00, 0x00],
        b';' => [0x00, 0x18, 0x18, 0x00, 0x18, 0x18, 0x30, 0x00],
        b'<' => [0x0C, 0x18, 0x30, 0x60, 0x30, 0x18, 0x0C, 0x00],
        b'=' => [0x00, 0x00, 0x7E, 0x00, 0x7E, 0x00, 0x00, 0x00],
        b'>' => [0x30, 0x18, 0x0C, 0x06, 0x0C, 0x18, 0x30, 0x00],
        b'?' => [0x3C, 0x66, 0x06, 0x1C, 0x18, 0x00, 0x18, 0x00],
        b'@' => [0x3C, 0x66, 0x6E, 0x6E, 0x60, 0x62, 0x3C, 0x00],
        b'A' => [0x18, 0x3C, 0x66, 0x66, 0x7E, 0x66, 0x66, 0x00],
        b'B' => [0x7C, 0x66, 0x66, 0x7C, 0x66, 0x66, 0x7C, 0x00],
        b'C' => [0x3C, 0x66, 0x60, 0x60, 0x60, 0x66, 0x3C, 0x00],
        b'D' => [0x78, 0x6C, 0x66, 0x66, 0x66, 0x6C, 0x78, 0x00],
        b'E' => [0x7E, 0x60, 0x60, 0x78, 0x60, 0x60, 0x7E, 0x00],
        b'F' => [0x7E, 0x60, 0x60, 0x78, 0x60, 0x60, 0x60, 0x00],
        b'G' => [0x3C, 0x66, 0x60, 0x6E, 0x66, 0x66, 0x3E, 0x00],
        b'H' => [0x66, 0x66, 0x66, 0x7E, 0x66, 0x66, 0x66, 0x00],
        b'I' => [0x3C, 0x18, 0x18, 0x18, 0x18, 0x18, 0x3C, 0x00],
        b'J' => [0x1E, 0x0C, 0x0C, 0x0C, 0x6C, 0x6C, 0x38, 0x00],
        b'K' => [0x66, 0x6C, 0x78, 0x70, 0x78, 0x6C, 0x66, 0x00],
        b'L' => [0x60, 0x60, 0x60, 0x60, 0x60, 0x60, 0x7E, 0x00],
        b'M' => [0x63, 0x77, 0x7F, 0x6B, 0x63, 0x63, 0x63, 0x00],
        b'N' => [0x66, 0x76, 0x7E, 0x7E, 0x6E, 0x66, 0x66, 0x00],
        b'O' => [0x3C, 0x66, 0x66, 0x66, 0x66, 0x66, 0x3C, 0x00],
        b'P' => [0x7C, 0x66, 0x66, 0x7C, 0x60, 0x60, 0x60, 0x00],
        b'Q' => [0x3C, 0x66, 0x66, 0x66, 0x6A, 0x6C, 0x36, 0x00],
        b'R' => [0x7C, 0x66, 0x66, 0x7C, 0x6C, 0x66, 0x66, 0x00],
        b'S' => [0x3C, 0x66, 0x60, 0x3C, 0x06, 0x66, 0x3C, 0x00],
        b'T' => [0x7E, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x00],
        b'U' => [0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x3C, 0x00],
        b'V' => [0x66, 0x66, 0x66, 0x66, 0x66, 0x3C, 0x18, 0x00],
        b'W' => [0x63, 0x63, 0x63, 0x6B, 0x7F, 0x77, 0x63, 0x00],
        b'X' => [0x66, 0x66, 0x3C, 0x18, 0x3C, 0x66, 0x66, 0x00],
        b'Y' => [0x66, 0x66, 0x66, 0x3C, 0x18, 0x18, 0x18, 0x00],
        b'Z' => [0x7E, 0x06, 0x0C, 0x18, 0x30, 0x60, 0x7E, 0x00],
        b'[' => [0x3C, 0x30, 0x30, 0x30, 0x30, 0x30, 0x3C, 0x00],
        b'\\' => [0x40, 0x20, 0x10, 0x08, 0x04, 0x00, 0x00, 0x00],
        b']' => [0x3C, 0x0C, 0x0C, 0x0C, 0x0C, 0x0C, 0x3C, 0x00],
        b'_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x7E, 0x00],
        _ => [0x7E, 0x42, 0x5A, 0x5A, 0x42, 0x7E, 0x00, 0x00],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::FrameRange;
    use malrynth_abi::{BOOT_ABI_VERSION, BOOT_MAGIC, KERNEL_PHYS_BASE};

    fn sample_boot_info(fb: Framebuffer, present: u32) -> BootInfo {
        BootInfo {
            magic: BOOT_MAGIC,
            abi_version: BOOT_ABI_VERSION,
            struct_size: core::mem::size_of::<BootInfo>() as u32,
            regions_phys: 0,
            regions_len: 0,
            usable_bytes: 0,
            framebuffer_present: present,
            _pad0: 0,
            framebuffer: fb,
            kernel_phys_base: KERNEL_PHYS_BASE,
            kernel_size: 0x4000,
            uefi_system_table_phys: 0,
            acpi_rsdp_phys: 0,
        }
    }

    #[test]
    fn rejects_invalid_framebuffer_inputs() {
        let valid_fb = Framebuffer {
            base_phys: 0x8000_0000,
            size: 64 * 32 * 4,
            width: 64,
            height: 32,
            stride_px: 64,
            format: PixelFormat::Bgrx8888,
        };
        assert_eq!(
            ValidatedFramebuffer::validate_geometry(&sample_boot_info(valid_fb, 0)),
            Err(FramebufferError::NotPresent)
        );
        assert_eq!(
            ValidatedFramebuffer::validate_raw(&Framebuffer {
                format: PixelFormat::None,
                ..valid_fb
            }),
            Err(FramebufferError::UnsupportedFormat)
        );
        assert_eq!(
            ValidatedFramebuffer::validate_raw(&Framebuffer {
                base_phys: 0x8000_0002,
                ..valid_fb
            }),
            Err(FramebufferError::InvalidBaseAddress)
        );
        assert_eq!(
            ValidatedFramebuffer::validate_raw(&Framebuffer {
                stride_px: 32,
                ..valid_fb
            }),
            Err(FramebufferError::InvalidGeometry)
        );
        assert_eq!(
            ValidatedFramebuffer::validate_raw(&Framebuffer {
                size: valid_fb.size - 4,
                ..valid_fb
            }),
            Err(FramebufferError::SizeMismatch)
        );
        assert_eq!(
            ValidatedFramebuffer::validate_raw(&Framebuffer {
                base_phys: u64::MAX - 4095,
                size: 8192,
                ..valid_fb
            }),
            Err(FramebufferError::AddressOverflow)
        );
    }

    #[test]
    fn reservation_check_requires_exclusive_framebuffer_ownership() {
        let fb = Framebuffer {
            base_phys: 0x8000_0000,
            size: 8192,
            width: 32,
            height: 32,
            stride_px: 32,
            format: PixelFormat::Rgbx8888,
        };
        let info = sample_boot_info(fb, 1);

        let full = [CanonicalRegion {
            frames: FrameRange::new(
                PhysicalFrame::from_number(0x0008_0000),
                PhysicalFrame::from_number(0x0008_0002),
            )
            .unwrap(),
            kind: OwnershipKind::Framebuffer,
        }];
        assert!(ValidatedFramebuffer::validate_reserved(&info, &full).is_ok());

        let overlapped = [
            CanonicalRegion {
                frames: FrameRange::new(
                    PhysicalFrame::from_number(0x0008_0000),
                    PhysicalFrame::from_number(0x0008_0001),
                )
                .unwrap(),
                kind: OwnershipKind::Framebuffer,
            },
            CanonicalRegion {
                frames: FrameRange::new(
                    PhysicalFrame::from_number(0x0008_0001),
                    PhysicalFrame::from_number(0x0008_0002),
                )
                .unwrap(),
                kind: OwnershipKind::KernelImage,
            },
        ];
        assert_eq!(
            ValidatedFramebuffer::validate_reserved(&info, &overlapped),
            Err(FramebufferError::NotExclusivelyReserved)
        );
    }

    #[test]
    fn pixel_encoding_and_diagnostics_render_into_host_buffer() {
        let fb_raw = Framebuffer {
            base_phys: 0x8000_0000,
            size: 320 * 200 * 4,
            width: 320,
            height: 200,
            stride_px: 320,
            format: PixelFormat::Rgbx8888,
        };
        let fb = ValidatedFramebuffer::validate_raw(&fb_raw).unwrap();
        // RGBX8888 little-endian places R in low byte, B in byte 2.
        assert_eq!(fb.encode_rgb(0x12_34_56), 0x00_56_34_12);

        let bgr = ValidatedFramebuffer::validate_raw(&Framebuffer {
            format: PixelFormat::Bgrx8888,
            ..fb_raw
        })
        .unwrap();
        assert_eq!(bgr.encode_rgb(0x12_34_56), 0x00_12_34_56);

        let mut buffer = [0u32; 320 * 200];
        let snapshot = DiagnosticSnapshot {
            version: "0.0.1-dev",
            stage: "M1A (PHYSICAL MEMORY)",
            represented_frames: 262_144,
            allocatable_frames: 250_000,
            reserved_frames: 12_144,
            free_frames: 250_000,
            acpi_rsdp_phys: 0x0000_0000_3FFE_0000,
        };
        {
            let mut sink = SlicePixelSink::new(&mut buffer);
            render_boot_diagnostics(fb, &mut sink, &snapshot);
        }

        // Header bar pixel (0, 0) must equal HEADER_BG encoded for RGBX8888.
        assert_eq!(buffer[0], fb.encode_rgb(0x1E3A5F));
        // Background pixel near bottom-right must equal BG.
        assert_eq!(buffer[320 * 199 + 319], fb.encode_rgb(0x101820));

        {
            let mut sink = SlicePixelSink::new(&mut buffer);
            render_panic_banner(fb, &mut sink, Some(("core/kernel/src/main.rs", 144, 9)));
        }
        assert_eq!(buffer[0], fb.encode_rgb(0x7A1111));
    }
}
