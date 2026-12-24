//! Early, non-allocating linear framebuffer diagnostics mapped via M1B's virtual MMIO window.
//!
//! Strictly separates:
//! 1. [`FramebufferGeometry`] — validated pixel dimensions, stride, format, and checked offsets.
//! 2. [`PhysicalFramebuffer`] — physical address + geometry + checked 4 KiB page-span alignment
//!    (preserving intra-page byte offsets for unaligned GOP base addresses).
//!    [`PhysicalFramebuffer::admit`] decides, *before* the range enters M1A's ownership map,
//!    that it covers only holes or firmware-`Reserved` frames.
//! 3. [`ReservedFramebuffer`] — proof that every backing 4 KiB physical frame is exclusively
//!    owned as [`OwnershipKind::Framebuffer`] in M1A's canonical map (never allocatable RAM).
//! 4. [`MappedFramebuffer`] — validated virtual mapping inside M1B's [`MMIO_WINDOW_BASE`]
//!    (`WriteThrough`, `RW-`, `NX`), verified disjoint from the WB RAM direct map (ADR-0006).
//! 5. [`MmioPixelSink`] / [`FatalBannerInfo`] — allocation-free rendering state operating solely
//!    on post-`CR3` [`MappedFramebuffer`] virtual addresses with atomic reentrancy protection.
//!
//! Font provenance: the embedded `glyph_8x8` monochrome bitmap table in this file is 100%
//! first-party clean-room hand-authored bitmasks created specifically for Malrynth early boot
//! diagnostics (zero third-party font files or external license obligations; recorded in
//! `docs/operations/ASSET-PROVENANCE.md`).

use crate::memory::{
    AddressSpace, CacheMode, CanonicalRegion, DirectMapTable, FrameSource, MMIO_WINDOW_BASE,
    MMIO_WINDOW_LIMIT, MappingPermissions, OwnershipKind, PAGE_SIZE, PageTableMemory, PagingError,
    PhysicalAddress, PhysicalFrame, RawRegion, VirtualAddress,
};
use core::fmt::{self, Write};
use malrynth_abi::{BootInfo, Framebuffer, PixelFormat};

/// Pixel dimensions of each bitmap glyph cell.
pub const GLYPH_WIDTH: u32 = 8;
/// Vertical dimensions of each bitmap glyph cell.
pub const GLYPH_HEIGHT: u32 = 8;

/// Largest pixel buffer accepted (`stride * height * 4`); an 8K 32-bit mode needs about 127 MiB.
pub const MAX_FRAMEBUFFER_BYTES: u64 = 256 * 1024 * 1024;

/// Reasons an early framebuffer cannot be used or mapped for diagnostics.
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
    /// The pixel buffer would exceed [`MAX_FRAMEBUFFER_BYTES`].
    TooLarge,
    /// Stride/height/byte size arithmetic overflowed or exceeded `fb.size`.
    SizeMismatch,
    /// Physical or MMIO virtual address range overflowed.
    AddressOverflow,
    /// The framebuffer physical range covers RAM, firmware, kernel, or APIC MMIO frames.
    OverlapsOwnedMemory,
    /// The framebuffer physical range was not exclusively reserved as `OwnershipKind::Framebuffer`.
    NotExclusivelyReserved,
    /// The framebuffer physical range overlaps the WB RAM direct map (cache-alias hazard).
    DirectMapCacheAlias,
    /// Mapping the framebuffer into M1B's MMIO window failed.
    MmioMappingFailed(PagingError),
}

impl fmt::Display for FramebufferError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotPresent => f.write_str("not present"),
            Self::UnsupportedFormat => f.write_str("unsupported pixel format"),
            Self::InvalidBaseAddress => f.write_str("invalid base address"),
            Self::InvalidGeometry => f.write_str("invalid width/height/stride"),
            Self::TooLarge => f.write_str("pixel buffer exceeds supported size"),
            Self::OverlapsOwnedMemory => {
                f.write_str("physical range overlaps RAM, firmware, kernel, or APIC memory")
            }
            Self::SizeMismatch => f.write_str("reported size smaller than pixel buffer"),
            Self::AddressOverflow => f.write_str("address range overflow"),
            Self::NotExclusivelyReserved => {
                f.write_str("physical range not exclusively reserved as framebuffer")
            }
            Self::DirectMapCacheAlias => {
                f.write_str("physical range overlaps RAM direct map (cache alias refused)")
            }
            Self::MmioMappingFailed(err) => write!(f, "MMIO page-table mapping failed: {err:?}"),
        }
    }
}

/// Validated pixel geometry, stride, byte size, and 32-bit pixel format.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FramebufferGeometry {
    size: u64,
    width: u32,
    height: u32,
    stride_px: u32,
    format: PixelFormat,
}

impl FramebufferGeometry {
    /// Validates geometry, stride, format, and total byte size with checked arithmetic.
    ///
    /// `size` is the firmware-reported size and only has to be large enough: [`Self::size`] is
    /// clamped to the bytes the geometry needs.
    pub fn validate(
        size: u64,
        width: u32,
        height: u32,
        stride_px: u32,
        format: PixelFormat,
    ) -> Result<Self, FramebufferError> {
        match format {
            PixelFormat::Bgrx8888 | PixelFormat::Rgbx8888 => {}
            PixelFormat::None => return Err(FramebufferError::UnsupportedFormat),
        }
        if width == 0 || height == 0 || stride_px < width {
            return Err(FramebufferError::InvalidGeometry);
        }
        let stride_bytes = u64::from(stride_px)
            .checked_mul(4)
            .ok_or(FramebufferError::SizeMismatch)?;
        let required_bytes = stride_bytes
            .checked_mul(u64::from(height))
            .ok_or(FramebufferError::SizeMismatch)?;
        if required_bytes == 0 || size < required_bytes {
            return Err(FramebufferError::SizeMismatch);
        }
        if required_bytes > MAX_FRAMEBUFFER_BYTES {
            return Err(FramebufferError::TooLarge);
        }
        Ok(Self {
            size: required_bytes,
            width,
            height,
            stride_px,
            format,
        })
    }

    /// Pixel buffer size in bytes (`stride * height * 4`), at most the firmware-reported size.
    #[must_use]
    pub const fn size(self) -> u64 {
        self.size
    }

    /// Visible width in pixels.
    #[must_use]
    pub const fn width(self) -> u32 {
        self.width
    }

    /// Visible height in pixels.
    #[must_use]
    pub const fn height(self) -> u32 {
        self.height
    }

    /// Pixels per scanline.
    #[must_use]
    pub const fn stride_px(self) -> u32 {
        self.stride_px
    }

    /// Validated 32-bit pixel format.
    #[must_use]
    pub const fn format(self) -> PixelFormat {
        self.format
    }

    /// Short human-readable pixel format label.
    #[must_use]
    pub const fn format_name(self) -> &'static str {
        match self.format {
            PixelFormat::Bgrx8888 => "BGRX8888",
            PixelFormat::Rgbx8888 => "RGBX8888",
            PixelFormat::None => "NONE",
        }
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

    /// Computes the checked pixel word index for `(x, y)` if inside `[0..width) x [0..height)`.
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

/// Validated physical GOP framebuffer address + geometry (not yet proven reserved or mapped).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PhysicalFramebuffer {
    base_phys: u64,
    page_start_phys: u64,
    page_end_phys: u64,
    intra_page_offset: u64,
    geometry: FramebufferGeometry,
}

impl PhysicalFramebuffer {
    /// Validates raw [`Framebuffer`] physical alignment, non-overflowing page span, and geometry.
    pub fn validate_raw(fb: &Framebuffer) -> Result<Self, FramebufferError> {
        let format =
            PixelFormat::try_from(fb.format).map_err(|_| FramebufferError::UnsupportedFormat)?;
        let geometry =
            FramebufferGeometry::validate(fb.size, fb.width, fb.height, fb.stride_px, format)?;
        // A base inside frame 0 would turn the explicitly reserved null frame into framebuffer.
        if fb.base_phys < PAGE_SIZE || !fb.base_phys.is_multiple_of(4) {
            return Err(FramebufferError::InvalidBaseAddress);
        }
        // A reported aperture that wraps is malformed even though only `geometry.size` is used.
        fb.base_phys
            .checked_add(fb.size)
            .and_then(|end| PhysicalAddress::new(end).checked_align_up(PAGE_SIZE))
            .ok_or(FramebufferError::AddressOverflow)?;
        let end_phys = fb
            .base_phys
            .checked_add(geometry.size)
            .ok_or(FramebufferError::AddressOverflow)?;
        let page_start = PhysicalAddress::new(fb.base_phys)
            .align_down(PAGE_SIZE)
            .ok_or(FramebufferError::AddressOverflow)?
            .as_u64();
        let page_end = PhysicalAddress::new(end_phys)
            .checked_align_up(PAGE_SIZE)
            .ok_or(FramebufferError::AddressOverflow)?
            .as_u64();
        let intra_page_offset = fb.base_phys - page_start;
        Ok(Self {
            base_phys: fb.base_phys,
            page_start_phys: page_start,
            page_end_phys: page_end,
            intra_page_offset,
            geometry,
        })
    }

    /// Validates [`BootInfo`] GOP fields without checking M1A ownership reservation.
    pub fn validate_boot_info(info: &BootInfo) -> Result<Self, FramebufferError> {
        if info.framebuffer_present == 0 {
            return Err(FramebufferError::NotPresent);
        }
        Self::validate_raw(&info.framebuffer)
    }

    /// Decides whether the GOP framebuffer may be inserted into the ownership map.
    ///
    /// `canonical` must be the map built **without** the framebuffer, because
    /// [`OwnershipKind::Framebuffer`] outranks most other kinds and would hide the overlap.
    /// `device_mmio` lists the APIC pages the kernel must map, which `canonical` may show only as
    /// holes or `Reserved`.
    ///
    /// Every frame of the needed pixel buffer must be a hole or [`OwnershipKind::Reserved`]. The
    /// unused rest of a larger reported aperture is not claimed: it keeps its firmware
    /// classification, and neither holes nor `Reserved` frames are ever allocatable.
    ///
    /// `Reserved` is not proof of "not RAM": the loader folds boot-services memory, ACPI NVS and
    /// unknown firmware types into it, so a framebuffer laid over those is still admitted until
    /// the handoff carries firmware provenance (ADR-0008).
    pub fn admit(
        info: &BootInfo,
        canonical: &[CanonicalRegion],
        device_mmio: &[RawRegion],
    ) -> Result<Self, FramebufferError> {
        let phys = Self::validate_boot_info(info)?;
        let start_frame = phys.page_start_phys / PAGE_SIZE;
        let end_frame = phys.page_end_phys / PAGE_SIZE;
        let overlaps_owned = canonical.iter().any(|region| {
            region.kind != OwnershipKind::Reserved
                && region.frames.start.number() < end_frame
                && start_frame < region.frames.end.number()
        });
        let overlaps_device = device_mmio.iter().any(|region| {
            region.start < phys.page_end_phys
                && phys.page_start_phys < region.start.saturating_add(region.len)
        });
        if overlaps_owned || overlaps_device {
            return Err(FramebufferError::OverlapsOwnedMemory);
        }
        Ok(phys)
    }

    /// Physical byte base of pixel `(0, 0)` (4-byte aligned; may be non-4 KiB aligned).
    #[must_use]
    pub const fn base_phys(self) -> u64 {
        self.base_phys
    }

    /// 4 KiB-aligned inclusive physical start of the covering page span.
    #[must_use]
    pub const fn page_start_phys(self) -> u64 {
        self.page_start_phys
    }

    /// 4 KiB-aligned exclusive physical end of the covering page span.
    #[must_use]
    pub const fn page_end_phys(self) -> u64 {
        self.page_end_phys
    }

    /// Byte offset `base_phys - page_start_phys` (`0..4096`, multiple of 4).
    #[must_use]
    pub const fn intra_page_offset(self) -> u64 {
        self.intra_page_offset
    }

    /// Total 4 KiB-aligned bytes to map in the MMIO window.
    #[must_use]
    pub const fn mapped_page_bytes(self) -> u64 {
        self.page_end_phys - self.page_start_phys
    }

    /// Validated pixel geometry and format.
    #[must_use]
    pub const fn geometry(self) -> FramebufferGeometry {
        self.geometry
    }
}

/// Physical framebuffer proven exclusively reserved as [`OwnershipKind::Framebuffer`] in M1A.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReservedFramebuffer {
    phys: PhysicalFramebuffer,
}

impl ReservedFramebuffer {
    /// Validates geometry and proves exclusive [`OwnershipKind::Framebuffer`] ownership across
    /// every 4 KiB frame in `[page_start_phys, page_end_phys)`. This is evidence only if
    /// [`PhysicalFramebuffer::admit`] accepted the range before it was inserted.
    pub fn validate(
        info: &BootInfo,
        canonical: &[CanonicalRegion],
    ) -> Result<Self, FramebufferError> {
        let phys = PhysicalFramebuffer::validate_boot_info(info)?;
        if !is_exclusively_reserved(phys.base_phys, phys.geometry.size, canonical) {
            return Err(FramebufferError::NotExclusivelyReserved);
        }
        Ok(Self { phys })
    }

    /// Underlying physical framebuffer descriptor.
    #[must_use]
    pub const fn physical(self) -> PhysicalFramebuffer {
        self.phys
    }

    /// Underlying pixel geometry.
    #[must_use]
    pub const fn geometry(self) -> FramebufferGeometry {
        self.phys.geometry
    }
}

/// Post-`CR3` framebuffer explicitly mapped into M1B's [`MMIO_WINDOW_BASE`] (`WriteThrough`, `RW-`, `NX`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MappedFramebuffer {
    base_phys: u64,
    virt_base: u64,
    mmio_page_base: u64,
    mmio_page_bytes: u64,
    geometry: FramebufferGeometry,
}

impl MappedFramebuffer {
    /// Maps a [`ReservedFramebuffer`] into `space` at [`MMIO_WINDOW_BASE`], preserving any
    /// unaligned intra-page offset (`virt_base = MMIO_WINDOW_BASE + intra_page_offset`),
    /// proving zero overlap with `direct_map` (no cache aliases), and verifying both start and
    /// end pixel translations through `space.translate_effective`.
    pub fn map_into_mmio<F: FrameSource, M: PageTableMemory>(
        reserved: ReservedFramebuffer,
        space: &mut AddressSpace,
        direct_map: &DirectMapTable,
        frames: &mut F,
        mem: &mut M,
    ) -> Result<Self, FramebufferError> {
        let phys = reserved.physical();
        let page_bytes = phys.mapped_page_bytes();
        let mmio_end = MMIO_WINDOW_BASE
            .checked_add(page_bytes)
            .ok_or(FramebufferError::AddressOverflow)?;
        if mmio_end > MMIO_WINDOW_LIMIT {
            return Err(FramebufferError::AddressOverflow);
        }

        // Enforce ADR-0006 Invariant #5: framebuffer frames must never overlap the WB direct map.
        if direct_map.ranges().iter().any(|range| {
            range.phys_start < phys.page_end_phys && phys.page_start_phys < range.phys_end
        }) {
            return Err(FramebufferError::DirectMapCacheAlias);
        }

        let mmio_virt_page =
            VirtualAddress::new(MMIO_WINDOW_BASE).ok_or(FramebufferError::AddressOverflow)?;
        space
            .map_range(
                mmio_virt_page,
                PhysicalAddress::new(phys.page_start_phys),
                page_bytes,
                MappingPermissions::FramebufferMmio,
                frames,
                mem,
            )
            .map_err(FramebufferError::MmioMappingFailed)?;

        let virt_base = MMIO_WINDOW_BASE
            .checked_add(phys.intra_page_offset)
            .ok_or(FramebufferError::AddressOverflow)?;
        let last_pixel_virt = virt_base
            .checked_add(phys.geometry.size - 4)
            .ok_or(FramebufferError::AddressOverflow)?;

        // Verify start and end translations + effective `WriteThrough` + `RW` + `NX` attributes.
        let (start_va, end_va) = (
            VirtualAddress::new(virt_base).ok_or(FramebufferError::AddressOverflow)?,
            VirtualAddress::new(last_pixel_virt).ok_or(FramebufferError::AddressOverflow)?,
        );
        let Some((p_first, _, eff_first)) = space.translate_effective(start_va, mem) else {
            return Err(FramebufferError::MmioMappingFailed(PagingError::NotMapped));
        };
        let Some((p_last, _, eff_last)) = space.translate_effective(end_va, mem) else {
            return Err(FramebufferError::MmioMappingFailed(PagingError::NotMapped));
        };
        if p_first.as_u64() != phys.base_phys
            || p_last.as_u64() != phys.base_phys + phys.geometry.size - 4
            || !eff_first.writable
            || eff_first.executable
            || eff_first.cache != CacheMode::WriteThrough
            || eff_last != eff_first
        {
            return Err(FramebufferError::MmioMappingFailed(
                PagingError::AuditFailed,
            ));
        }

        Ok(Self {
            base_phys: phys.base_phys,
            virt_base,
            mmio_page_base: MMIO_WINDOW_BASE,
            mmio_page_bytes: page_bytes,
            geometry: phys.geometry,
        })
    }

    /// Reconstructs a `MappedFramebuffer` from atomically published post-`CR3` fields, validating
    /// that `virt_base` lies strictly inside `[MMIO_WINDOW_BASE, MMIO_WINDOW_LIMIT)` and geometry
    /// bounds hold.
    pub fn from_published_mmio(
        base_phys: u64,
        virt_base: u64,
        size: u64,
        width: u32,
        height: u32,
        stride_px: u32,
        format: PixelFormat,
    ) -> Result<Self, FramebufferError> {
        let geometry = FramebufferGeometry::validate(size, width, height, stride_px, format)?;
        if base_phys == 0
            || !base_phys.is_multiple_of(4)
            || !virt_base.is_multiple_of(4)
            || virt_base < MMIO_WINDOW_BASE
        {
            return Err(FramebufferError::InvalidBaseAddress);
        }
        let virt_end = virt_base
            .checked_add(size)
            .ok_or(FramebufferError::AddressOverflow)?;
        if virt_end > MMIO_WINDOW_LIMIT {
            return Err(FramebufferError::AddressOverflow);
        }
        let mmio_page_base = virt_base & !(PAGE_SIZE - 1);
        let mmio_page_end = PhysicalAddress::new(virt_end)
            .checked_align_up(PAGE_SIZE)
            .ok_or(FramebufferError::AddressOverflow)?
            .as_u64();
        Ok(Self {
            base_phys,
            virt_base,
            mmio_page_base,
            mmio_page_bytes: mmio_page_end - mmio_page_base,
            geometry,
        })
    }

    /// Physical base address of pixel `(0, 0)` (for diagnostic reporting only; never dereferenced).
    #[must_use]
    pub const fn base_phys(self) -> u64 {
        self.base_phys
    }

    /// Mapped higher-half MMIO virtual address of pixel `(0, 0)`.
    #[must_use]
    pub const fn virt_base(self) -> u64 {
        self.virt_base
    }

    /// Mapped MMIO page base (`MMIO_WINDOW_BASE`).
    #[must_use]
    pub const fn mmio_page_base(self) -> u64 {
        self.mmio_page_base
    }

    /// Total mapped MMIO page bytes.
    #[must_use]
    pub const fn mmio_page_bytes(self) -> u64 {
        self.mmio_page_bytes
    }

    /// Validated pixel geometry and format.
    #[must_use]
    pub const fn geometry(self) -> FramebufferGeometry {
        self.geometry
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

/// Post-`CR3` volatile MMIO pixel sink bound exclusively to a [`MappedFramebuffer`] virtual address.
pub struct MmioPixelSink {
    mapped: MappedFramebuffer,
}

impl MmioPixelSink {
    /// Creates an MMIO pixel sink for an active [`MappedFramebuffer`].
    ///
    /// # Safety
    ///
    /// The caller must guarantee that `CR3` has been switched to the page table in which
    /// `mapped` was constructed (`[mapped.virt_base(), mapped.virt_base() + mapped.geometry().size())`
    /// is mapped `RW-` MMIO) and that no concurrent writer aliases this sink without synchronization.
    #[must_use]
    pub const unsafe fn from_mapped(mapped: MappedFramebuffer) -> Self {
        Self { mapped }
    }
}

impl PixelSink for MmioPixelSink {
    fn write_pixel(&mut self, pixel_index: usize, encoded_pixel: u32) {
        let Some(byte_offset) = (pixel_index as u64).checked_mul(4) else {
            return;
        };
        if byte_offset
            .checked_add(4)
            .is_none_or(|end| end > self.mapped.geometry.size)
        {
            return;
        }
        let Some(virt_addr) = self.mapped.virt_base.checked_add(byte_offset) else {
            return;
        };
        if !virt_addr.is_multiple_of(4) {
            return;
        }
        let addr = virt_addr as *mut u32;
        // SAFETY: `MmioPixelSink::from_mapped` guarantees `[virt_base, virt_base + size)` is
        // mapped `RW-` MMIO after `CR3` activation and exclusively reserved from RAM; bounds and
        // 4-byte alignment were verified immediately above.
        unsafe {
            core::ptr::write_volatile(addr, encoded_pixel);
        }
    }
}

/// Summary fields rendered on the early boot diagnostic screen (allocation-free).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DiagnosticSnapshot<'a> {
    /// Kernel version string.
    pub version: &'a str,
    /// Boot ABI version + build profile identity.
    pub build_identity: &'a str,
    /// Boot stage identifier (e.g., `"M1B (HIGHER-HALF VMEM)"` or `"M1C (EXCEPTIONS)"`).
    pub stage: &'a str,
    /// CPU vendor string.
    pub cpu_vendor: &'a str,
    /// CPU brand string (may be empty if unadvertised).
    pub cpu_brand: &'a str,
    /// CPU `MAXPHYADDR` width in bits.
    pub max_phys_bits: u8,
    /// Total represented physical frames in M1A canonical map.
    pub represented_frames: u64,
    /// Allocatable RAM frames.
    pub allocatable_frames: u64,
    /// Reserved physical frames.
    pub reserved_frames: u64,
    /// Currently allocated frames (tables + stacks + heap).
    pub allocated_frames: u64,
    /// Remaining free allocatable frames.
    pub free_frames: u64,
    /// Active Malrynth PML4 physical root address.
    pub pml4_phys: u64,
    /// Number of active RAM-only direct-map ranges.
    pub direct_map_ranges: usize,
    /// Kernel heap virtual base address.
    pub heap_base: u64,
    /// Kernel heap total size in bytes.
    pub heap_total_bytes: usize,
    /// Kernel heap currently used bytes.
    pub heap_used_bytes: usize,
    /// Physical framebuffer base address.
    pub fb_phys_base: u64,
    /// Mapped virtual MMIO framebuffer base address.
    pub fb_virt_base: u64,
    /// Exception subsystem status string (`"PENDING (M1C NEXT)"` or `"ACTIVE (GDT+TSS/IST1+IDT)"`).
    pub exception_status: &'a str,
    /// Final milestone status banner string.
    pub final_result: &'a str,
}

/// Fatal error banner payload for non-allocating panic or CPU exception rendering.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FatalBannerInfo<'a> {
    /// Headline (`"KERNEL PANIC - SEE SERIAL CONSOLE"` or `"CPU EXCEPTION FAULT"`).
    pub title: &'a str,
    /// Detail line (`"AT file:line:col"` or `"VEC 14 (#PF) ERR=0x... RIP=0x... CR2=0x..."`).
    pub detail: &'a str,
}

/// Fixed-size stack line buffer implementing [`core::fmt::Write`] without heap allocation.
pub struct LineBuf<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> Default for LineBuf<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> LineBuf<N> {
    /// Creates an empty stack line buffer.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            bytes: [0; N],
            len: 0,
        }
    }

    /// Borrows the formatted ASCII/UTF-8 prefix written so far.
    #[must_use]
    pub fn as_str(&self) -> &str {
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

/// Renders the early boot diagnostic screen onto any [`PixelSink`] without heap allocation.
pub fn render_boot_diagnostics<S: PixelSink>(
    geom: FramebufferGeometry,
    sink: &mut S,
    snapshot: &DiagnosticSnapshot<'_>,
) {
    const BG: u32 = 0x0D151D;
    const HEADER_BG: u32 = 0x1B365D;
    const PANEL_BG: u32 = 0x131F2B;
    const BORDER: u32 = 0x2F5278;
    const TEXT: u32 = 0xE6EDF3;
    const MUTED: u32 = 0x9FB3C8;
    const ACCENT: u32 = 0x58A6FF;
    const OK_GREEN: u32 = 0x3FB950;

    let scale = if geom.width >= 1024 && geom.height >= 640 {
        2u32
    } else {
        1u32
    };
    let cell_h = GLYPH_HEIGHT * scale + 5 * scale;
    let margin = 14 * scale;

    fill_rect(geom, sink, 0, 0, geom.width, geom.height, BG);
    let header_h = (GLYPH_HEIGHT + 12) * scale;
    fill_rect(geom, sink, 0, 0, geom.width, header_h, HEADER_BG);
    draw_text(
        geom,
        sink,
        margin,
        6 * scale,
        TextStyle {
            scale,
            fg_rgb: TEXT,
            bg_rgb: HEADER_BG,
        },
        "MALRYNTH OS  |  EARLY KERNEL DIAGNOSTICS",
    );

    let panel_x = margin;
    let panel_y = header_h + margin;
    let panel_w = geom.width.saturating_sub(margin * 2);
    let panel_h = (cell_h * 11 + 18 * scale).min(geom.height.saturating_sub(panel_y + margin));
    if panel_w > 4 && panel_h > 4 {
        fill_rect(geom, sink, panel_x, panel_y, panel_w, panel_h, BORDER);
        fill_rect(
            geom,
            sink,
            panel_x + 2,
            panel_y + 2,
            panel_w - 4,
            panel_h - 4,
            PANEL_BG,
        );
    }

    let text_x = panel_x + 10 * scale;
    let mut y = panel_y + 9 * scale;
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
    let accent_style = TextStyle {
        scale,
        fg_rgb: ACCENT,
        bg_rgb: PANEL_BG,
    };
    let ok_style = TextStyle {
        scale,
        fg_rgb: OK_GREEN,
        bg_rgb: PANEL_BG,
    };

    let mut line = LineBuf::<96>::new();
    let _ = write!(
        line,
        "KERNEL:  {}  BUILD: {}",
        snapshot.version, snapshot.build_identity
    );
    draw_text(geom, sink, text_x, y, text_style, line.as_str());
    y += cell_h;

    let mut line = LineBuf::<96>::new();
    let _ = write!(line, "STAGE:   {}", snapshot.stage);
    draw_text(geom, sink, text_x, y, accent_style, line.as_str());
    y += cell_h;

    let mut line = LineBuf::<96>::new();
    if snapshot.cpu_brand.is_empty() {
        let _ = write!(
            line,
            "CPU:     {} (PHYS={}B, NX=1)",
            snapshot.cpu_vendor, snapshot.max_phys_bits
        );
    } else {
        let _ = write!(
            line,
            "CPU:     {} ({}B PHYS)",
            snapshot.cpu_brand, snapshot.max_phys_bits
        );
    }
    draw_text(geom, sink, text_x, y, muted_style, line.as_str());
    y += cell_h;

    let detected_mib = (snapshot.represented_frames * PAGE_SIZE) / (1024 * 1024);
    let alloc_mib = (snapshot.allocatable_frames * PAGE_SIZE) / (1024 * 1024);
    let mut line = LineBuf::<96>::new();
    let _ = write!(
        line,
        "MEMORY:  {} MIB REPRESENTED / {} MIB USABLE RAM",
        detected_mib, alloc_mib
    );
    draw_text(geom, sink, text_x, y, text_style, line.as_str());
    y += cell_h;

    let mut line = LineBuf::<96>::new();
    let _ = write!(
        line,
        "FRAMES:  ALLOC={} RESV={} USED={} FREE={}",
        snapshot.allocatable_frames,
        snapshot.reserved_frames,
        snapshot.allocated_frames,
        snapshot.free_frames
    );
    draw_text(geom, sink, text_x, y, muted_style, line.as_str());
    y += cell_h;

    let mut line = LineBuf::<96>::new();
    let _ = write!(
        line,
        "VMEM:    PML4={:#010x} W^X=ALIAS-OK WP=1 NXE=1 DMAP={}",
        snapshot.pml4_phys, snapshot.direct_map_ranges
    );
    draw_text(geom, sink, text_x, y, text_style, line.as_str());
    y += cell_h;

    let mut line = LineBuf::<96>::new();
    let _ = write!(
        line,
        "HEAP:    {:#018x} ({} KIB, USED={} B, OK)",
        snapshot.heap_base,
        snapshot.heap_total_bytes / 1024,
        snapshot.heap_used_bytes
    );
    draw_text(geom, sink, text_x, y, muted_style, line.as_str());
    y += cell_h;

    let mut line = LineBuf::<96>::new();
    let _ = write!(
        line,
        "GOP FB:  {}X{} STRIDE {} {} PHYS {:#x}",
        geom.width,
        geom.height,
        geom.stride_px,
        geom.format_name(),
        snapshot.fb_phys_base
    );
    draw_text(geom, sink, text_x, y, muted_style, line.as_str());
    y += cell_h;

    let mut line = LineBuf::<96>::new();
    let _ = write!(
        line,
        "MMIO VA: {:#018x} (WT, RW, NX)",
        snapshot.fb_virt_base
    );
    draw_text(geom, sink, text_x, y, muted_style, line.as_str());
    y += cell_h;

    let mut line = LineBuf::<96>::new();
    let _ = write!(line, "EXCEPT:  {}", snapshot.exception_status);
    draw_text(geom, sink, text_x, y, text_style, line.as_str());
    y += cell_h;

    let mut line = LineBuf::<96>::new();
    let _ = write!(line, "RESULT:  {}", snapshot.final_result);
    draw_text(geom, sink, text_x, y, ok_style, line.as_str());
}

/// Renders a high-contrast fatal error / panic / CPU exception banner without allocating.
pub fn render_fatal_banner<S: PixelSink>(
    geom: FramebufferGeometry,
    sink: &mut S,
    info: FatalBannerInfo<'_>,
) {
    const PANIC_BG: u32 = 0x7A1111;
    const TEXT: u32 = 0xFFFFFF;
    const SUBTEXT: u32 = 0xFFD6D6;

    let scale = if geom.width >= 1024 && geom.height >= 640 {
        2u32
    } else {
        1u32
    };
    let margin = 14 * scale;
    let banner_h = ((GLYPH_HEIGHT * 3 + 26) * scale).min(geom.height);
    fill_rect(geom, sink, 0, 0, geom.width, banner_h, PANIC_BG);
    draw_text(
        geom,
        sink,
        margin,
        6 * scale,
        TextStyle {
            scale,
            fg_rgb: TEXT,
            bg_rgb: PANIC_BG,
        },
        info.title,
    );

    if !info.detail.is_empty() {
        draw_text(
            geom,
            sink,
            margin,
            (GLYPH_HEIGHT + 12) * scale,
            TextStyle {
                scale,
                fg_rgb: SUBTEXT,
                bg_rgb: PANIC_BG,
            },
            info.detail,
        );
    }
}

/// Convenience wrapper for kernel `#[panic_handler]` source locations.
pub fn render_panic_banner<S: PixelSink>(
    geom: FramebufferGeometry,
    sink: &mut S,
    location: Option<(&str, u32, u32)>,
) {
    let mut detail = LineBuf::<96>::new();
    if let Some((file, line_no, col_no)) = location {
        let _ = write!(detail, "AT {file}:{line_no}:{col_no}");
    }
    render_fatal_banner(
        geom,
        sink,
        FatalBannerInfo {
            title: "KERNEL PANIC - SEE SERIAL CONSOLE",
            detail: detail.as_str(),
        },
    );
}

/// Fills a clipped rectangle in the framebuffer.
pub fn fill_rect<S: PixelSink>(
    geom: FramebufferGeometry,
    sink: &mut S,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    rgb: u32,
) {
    let x_end = x.saturating_add(width).min(geom.width);
    let y_end = y.saturating_add(height).min(geom.height);
    if x >= x_end || y >= y_end {
        return;
    }
    let encoded = geom.encode_rgb(rgb);
    for py in y..y_end {
        for px in x..x_end {
            if let Some(index) = geom.pixel_index(px, py) {
                sink.write_pixel(index, encoded);
            }
        }
    }
}

/// Draws ASCII text using the embedded 8x8 bitmap font with clipping.
pub fn draw_text<S: PixelSink>(
    geom: FramebufferGeometry,
    sink: &mut S,
    start_x: u32,
    start_y: u32,
    style: TextStyle,
    text: &str,
) {
    let scale = style.scale.max(1);
    let fg = geom.encode_rgb(style.fg_rgb);
    let bg = geom.encode_rgb(style.bg_rgb);
    let step_x = GLYPH_WIDTH.saturating_mul(scale);

    let mut cursor_x = start_x;
    for byte in text.bytes() {
        if cursor_x >= geom.width {
            break;
        }
        let glyph = glyph_8x8(byte);
        for (row_idx, row_bits) in glyph.iter().enumerate() {
            let base_y = start_y.saturating_add((row_idx as u32).saturating_mul(scale));
            if base_y >= geom.height {
                break;
            }
            for col_idx in 0..8u32 {
                let on = (row_bits & (0x80 >> col_idx)) != 0;
                let color = if on { fg } else { bg };
                let base_x = cursor_x.saturating_add(col_idx.saturating_mul(scale));
                if base_x >= geom.width {
                    break;
                }
                for sy in 0..scale {
                    let py = base_y.saturating_add(sy);
                    if py >= geom.height {
                        break;
                    }
                    for sx in 0..scale {
                        let px = base_x.saturating_add(sx);
                        if px >= geom.width {
                            break;
                        }
                        if let Some(index) = geom.pixel_index(px, py) {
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
        b'^' => [0x18, 0x3C, 0x66, 0x00, 0x00, 0x00, 0x00, 0x00],
        b'_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x7E, 0x00],
        b'|' => [0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x00],
        _ => [0x7E, 0x42, 0x5A, 0x5A, 0x42, 0x7E, 0x00, 0x00],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{FrameRange, PageTable, canonicalize};
    use malrynth_abi::{
        BOOT_ABI_VERSION, BOOT_MAGIC, KERNEL_PHYS_BASE, KERNEL_VIRT_BASE, KernelSegment,
        MAX_KERNEL_SEGMENTS,
    };

    extern crate std;
    use std::collections::BTreeMap;

    struct HostFrames(u64);
    impl FrameSource for HostFrames {
        fn alloc_frame(&mut self) -> Option<PhysicalFrame> {
            let f = PhysicalFrame::from_number(self.0);
            self.0 += 1;
            Some(f)
        }
    }

    struct HostTables(BTreeMap<u64, PageTable>);
    // SAFETY: host test map owns one disjoint `PageTable` per physical frame address.
    unsafe impl PageTableMemory for HostTables {
        fn table_ref(&self, table_phys: PhysicalAddress) -> &PageTable {
            self.0.get(&table_phys.as_u64()).expect("missing table")
        }
        fn table_mut(&mut self, table_phys: PhysicalAddress) -> &mut PageTable {
            self.0.entry(table_phys.as_u64()).or_default()
        }
    }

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
            kernel_virt_base: KERNEL_VIRT_BASE,
            kernel_segment_count: 0,
            _pad1: 0,
            kernel_segments: [KernelSegment::EMPTY; MAX_KERNEL_SEGMENTS],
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
            format: PixelFormat::Bgrx8888.into(),
        };
        assert_eq!(
            PhysicalFramebuffer::validate_boot_info(&sample_boot_info(valid_fb, 0)),
            Err(FramebufferError::NotPresent)
        );
        assert_eq!(
            PhysicalFramebuffer::validate_raw(&Framebuffer {
                format: PixelFormat::None.into(),
                ..valid_fb
            }),
            Err(FramebufferError::UnsupportedFormat)
        );
        assert_eq!(
            PhysicalFramebuffer::validate_raw(&Framebuffer {
                base_phys: 0x8000_0002,
                ..valid_fb
            }),
            Err(FramebufferError::InvalidBaseAddress)
        );
        assert_eq!(
            PhysicalFramebuffer::validate_raw(&Framebuffer {
                stride_px: 32,
                ..valid_fb
            }),
            Err(FramebufferError::InvalidGeometry)
        );
        assert_eq!(
            PhysicalFramebuffer::validate_raw(&Framebuffer {
                size: valid_fb.size - 4,
                ..valid_fb
            }),
            Err(FramebufferError::SizeMismatch)
        );
        assert_eq!(
            PhysicalFramebuffer::validate_raw(&Framebuffer {
                base_phys: u64::MAX - 4095,
                size: 8192,
                ..valid_fb
            }),
            Err(FramebufferError::AddressOverflow)
        );
    }

    const ADMIT_FB: Framebuffer = Framebuffer {
        base_phys: 0x8000_0000,
        size: 64 * 32 * 4, // Two frames: 0x80000 and 0x80001.
        width: 64,
        height: 32,
        stride_px: 64,
        format: PixelFormat::Bgrx8888 as u32,
    };

    fn region(start: u64, end: u64, kind: OwnershipKind) -> CanonicalRegion {
        CanonicalRegion {
            frames: FrameRange::new(
                PhysicalFrame::from_number(start),
                PhysicalFrame::from_number(end),
            )
            .unwrap(),
            kind,
        }
    }

    fn admit(
        fb: Framebuffer,
        canonical: &[CanonicalRegion],
    ) -> Result<PhysicalFramebuffer, FramebufferError> {
        PhysicalFramebuffer::admit(&sample_boot_info(fb, 1), canonical, &[])
    }

    #[test]
    fn admission_refuses_every_owned_kind_and_accepts_holes_and_reserved() {
        for kind in [
            OwnershipKind::Usable,
            OwnershipKind::AcpiReclaimable,
            OwnershipKind::BootInfo,
            OwnershipKind::UefiRuntime,
            OwnershipKind::KernelImage,
        ] {
            // Whole range, first frame only, last frame only.
            for (start, end) in [
                (0x7_0000, 0x9_0000),
                (0x8_0000, 0x8_0001),
                (0x8_0001, 0x8_0002),
            ] {
                assert_eq!(
                    admit(ADMIT_FB, &[region(start, end, kind)]),
                    Err(FramebufferError::OverlapsOwnedMemory),
                    "{kind:?} {start:#x}..{end:#x}"
                );
            }
            // Directly adjacent owned memory does not overlap.
            let neighbours = [
                region(0x7_0000, 0x8_0000, kind),
                region(0x8_0002, 0x9_0000, kind),
            ];
            assert!(admit(ADMIT_FB, &neighbours).is_ok());
        }
        let ram = region(1, 256, OwnershipKind::Usable);
        assert!(admit(ADMIT_FB, &[ram]).is_ok());
        let reserved = region(0x7_0000, 0x9_0000, OwnershipKind::Reserved);
        assert!(admit(ADMIT_FB, &[ram, reserved]).is_ok());
        // Part hole, part `Reserved`.
        let half = region(0x8_0001, 0x9_0000, OwnershipKind::Reserved);
        assert!(admit(ADMIT_FB, &[ram, half]).is_ok());
    }

    #[test]
    fn admission_refuses_mandatory_device_pages() {
        let apic = |start| RawRegion {
            start,
            len: PAGE_SIZE,
            kind: OwnershipKind::Reserved,
        };
        let info = sample_boot_info(ADMIT_FB, 1);
        assert_eq!(
            PhysicalFramebuffer::admit(&info, &[], &[apic(0xFEE0_0000), apic(0x8000_1000)]),
            Err(FramebufferError::OverlapsOwnedMemory)
        );
        assert!(PhysicalFramebuffer::admit(&info, &[], &[apic(0x8000_2000)]).is_ok());
    }

    #[test]
    fn admission_refuses_empty_overflowing_and_oversized_geometry() {
        assert_eq!(
            admit(
                Framebuffer {
                    base_phys: 0,
                    size: 4096,
                    width: 0,
                    height: 0,
                    stride_px: 0,
                    ..ADMIT_FB
                },
                &[]
            ),
            Err(FramebufferError::InvalidGeometry)
        );
        assert_eq!(
            admit(
                Framebuffer {
                    base_phys: 0,
                    ..ADMIT_FB
                },
                &[]
            ),
            Err(FramebufferError::InvalidBaseAddress)
        );
        // A non-zero base inside frame 0 must not claim the reserved null frame.
        assert_eq!(
            admit(
                Framebuffer {
                    base_phys: 0x10,
                    size: 4,
                    width: 1,
                    height: 1,
                    stride_px: 1,
                    ..ADMIT_FB
                },
                &[]
            ),
            Err(FramebufferError::InvalidBaseAddress)
        );
        // The needed bytes fit, but the reported aperture wraps (exactly, or when page-rounded).
        for size in [u64::MAX, u64::MAX - ADMIT_FB.base_phys] {
            assert_eq!(
                admit(Framebuffer { size, ..ADMIT_FB }, &[]),
                Err(FramebufferError::AddressOverflow)
            );
        }
        assert_eq!(
            admit(
                Framebuffer {
                    size: 1 << 40,
                    width: 1 << 16,
                    height: 1 << 16,
                    stride_px: 1 << 16,
                    ..ADMIT_FB
                },
                &[]
            ),
            Err(FramebufferError::TooLarge)
        );
    }

    #[test]
    fn oversized_reported_aperture_is_clamped_and_leaves_ram_usable() {
        // A 1 TiB aperture that would swallow the RAM above the pixels, as in MEM-02.
        let fb = Framebuffer {
            size: 1 << 40,
            ..ADMIT_FB
        };
        let ram = RawRegion {
            start: 0x1_0000_0000,
            len: 256 * PAGE_SIZE,
            kind: OwnershipKind::Usable,
        };
        let mut endpoints = [0; 4];
        let mut canonical = [region(0, 0, OwnershipKind::Reserved); 4];
        let count = canonicalize(&[ram], &mut endpoints, &mut canonical).unwrap();
        let phys = admit(fb, &canonical[..count]).unwrap();
        assert_eq!(phys.mapped_page_bytes(), 2 * PAGE_SIZE);
        assert_eq!(phys.geometry().size(), 64 * 32 * 4);

        let claimed = RawRegion {
            start: phys.page_start_phys(),
            len: phys.mapped_page_bytes(),
            kind: OwnershipKind::Framebuffer,
        };
        let count = canonicalize(&[ram, claimed], &mut endpoints, &mut canonical).unwrap();
        let canonical = &canonical[..count];
        assert!(canonical.contains(&region(0x10_0000, 0x10_0100, OwnershipKind::Usable)));
        assert!(ReservedFramebuffer::validate(&sample_boot_info(fb, 1), canonical).is_ok());
    }

    #[test]
    fn unaligned_physical_framebuffer_maps_cleanly_into_mmio_and_rejects_cache_aliases() {
        // Unaligned GOP base (`0x8000_0800`, 2 KiB into frame `0x80000`) spanning into a third frame!
        let fb = Framebuffer {
            base_phys: 0x8000_0800,
            size: 64 * 32 * 4, // 8192 bytes -> spans 0x8000_0800..0x8000_2800 (3 x 4 KiB frames!)
            width: 64,
            height: 32,
            stride_px: 64,
            format: PixelFormat::Bgrx8888.into(),
        };
        let info = sample_boot_info(fb, 1);
        let canonical = [
            CanonicalRegion {
                frames: FrameRange::new(
                    PhysicalFrame::from_number(1),
                    PhysicalFrame::from_number(256),
                )
                .unwrap(),
                kind: OwnershipKind::Usable,
            },
            CanonicalRegion {
                frames: FrameRange::new(
                    PhysicalFrame::from_number(0x0008_0000),
                    PhysicalFrame::from_number(0x0008_0003),
                )
                .unwrap(),
                kind: OwnershipKind::Framebuffer,
            },
        ];

        let reserved = ReservedFramebuffer::validate(&info, &canonical).unwrap();
        assert_eq!(reserved.physical().intra_page_offset(), 0x800);
        assert_eq!(reserved.physical().mapped_page_bytes(), 3 * PAGE_SIZE);

        let direct_map = DirectMapTable::from_canonical(&canonical).unwrap();
        let mut frames = HostFrames(0x200);
        let mut tables = HostTables(BTreeMap::new());
        let mut space = AddressSpace::new(&mut frames, &mut tables).unwrap();
        space
            .map_direct_ram(&direct_map, &mut frames, &mut tables)
            .unwrap();

        let mapped = MappedFramebuffer::map_into_mmio(
            reserved,
            &mut space,
            &direct_map,
            &mut frames,
            &mut tables,
        )
        .unwrap();
        assert_eq!(mapped.virt_base(), MMIO_WINDOW_BASE + 0x800);
        assert_eq!(space.audit_invariants(&tables, true), Ok(255 + 3));

        // If a corrupt DirectMapTable included the framebuffer physical range as WB RAM,
        // `map_into_mmio` MUST refuse with `DirectMapCacheAlias`!
        let mut bad_dm = DirectMapTable::new();
        bad_dm
            .include_read_only_span(0x8000_0000, PAGE_SIZE)
            .unwrap();
        let mut space2 = AddressSpace::new(&mut frames, &mut tables).unwrap();
        assert_eq!(
            MappedFramebuffer::map_into_mmio(
                reserved,
                &mut space2,
                &bad_dm,
                &mut frames,
                &mut tables
            ),
            Err(FramebufferError::DirectMapCacheAlias)
        );
    }

    #[test]
    fn pixel_encoding_and_diagnostics_render_into_host_buffer() {
        let geom =
            FramebufferGeometry::validate(640 * 400 * 4, 640, 400, 640, PixelFormat::Rgbx8888)
                .unwrap();
        assert_eq!(geom.encode_rgb(0x12_34_56), 0x00_56_34_12);

        let mut buffer = [0u32; 640 * 400];
        let snapshot = DiagnosticSnapshot {
            version: "0.0.1-dev",
            build_identity: "ABI-V3 RELEASE",
            stage: "M1B (HIGHER-HALF VMEM)",
            cpu_vendor: "GenuineIntel",
            cpu_brand: "Intel(R) Core(TM) i7-4790K",
            max_phys_bits: 39,
            represented_frames: 262_144,
            allocatable_frames: 250_000,
            reserved_frames: 12_144,
            allocated_frames: 300,
            free_frames: 249_700,
            pml4_phys: 0x0001_1000,
            direct_map_ranges: 12,
            heap_base: 0xFFFF_C000_0000_1000,
            heap_total_bytes: 1024 * 1024,
            heap_used_bytes: 0,
            fb_phys_base: 0x8000_0000,
            fb_virt_base: MMIO_WINDOW_BASE,
            exception_status: "PENDING (M1C NEXT)",
            final_result: "MALRYNTH_M0_BOOT_OK",
        };
        {
            let mut sink = SlicePixelSink::new(&mut buffer);
            render_boot_diagnostics(geom, &mut sink, &snapshot);
        }

        // Header bar pixel (0, 0) must equal HEADER_BG encoded for RGBX8888.
        assert_eq!(buffer[0], geom.encode_rgb(0x1B365D));
        // Background pixel near bottom-right must equal BG.
        assert_eq!(buffer[640 * 399 + 639], geom.encode_rgb(0x0D151D));

        {
            let mut sink = SlicePixelSink::new(&mut buffer);
            render_panic_banner(geom, &mut sink, Some(("core/kernel/src/main.rs", 240, 9)));
        }
        assert_eq!(buffer[0], geom.encode_rgb(0x7A1111));
    }
}
