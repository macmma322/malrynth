//! Malrynth boot handoff ABI.
//!
//! This crate defines the **only** contract between the Malrynth loader (`malboot`,
//! running under UEFI) and the Malrynth kernel (running on bare metal after
//! `ExitBootServices`). It is deliberately tiny, `#[repr(C)]`, and free of pointers to
//! firmware-owned memory that does not survive the handoff.
//!
//! # Stability
//!
//! Status: **EXPERIMENTAL**. This ABI is versioned by [`BOOT_ABI_VERSION`] and will change
//! freely until M3. The kernel *must* reject a [`BootInfo`] whose magic or version does not
//! match, because a silent mismatch here produces a corrupt kernel with no diagnostic.
//!
//! # Design rules
//!
//! * `#[repr(C)]` everywhere; no `Option<T>`, no enums without an explicit `repr`, no
//!   niche-optimised layouts. Presence is expressed with explicit count/flag fields.
//! * Fixed-width integers only. `usize` is banned in the handoff structs so the layout
//!   does not silently change if a 32-bit loader is ever added.
//! * Physical vs. virtual addresses are named `*_phys` / `*_virt` explicitly.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_op_in_unsafe_fn)]
#![deny(missing_docs)]

/// Magic value identifying a Malrynth boot handoff block: ASCII `"MALRYNTH"`, big-endian.
pub const BOOT_MAGIC: u64 = 0x4D_41_4C_52_59_4E_54_48;

/// Version of the handoff ABI. Bumped on **any** layout or wire-representation change until the ABI is LOCKED.
///
/// Version 3 stores semantic enum values as integer codes so malformed wire bytes cannot
/// become invalid Rust enum values before validation.
pub const BOOT_ABI_VERSION: u32 = 3;

/// Physical base address at which `malboot` places the kernel's physical image span.
pub const KERNEL_PHYS_BASE: u64 = 0x0000_0000_1000_0000;

/// Exclusive physical-address ceiling (`4 GiB`) covered by the kernel `.text.boot`
/// bootstrap identity map before Malrynth-owned 4-level page tables take over.
///
/// Pre-`CR3` handoff contract:
/// 1. The loaded kernel physical span `[kernel_phys_base, kernel_phys_base + kernel_size)`
///    must lie strictly below [`BOOTSTRAP_IDENTITY_LIMIT`].
/// 2. `BootInfo` and its `MemoryRegion` array must lie strictly below [`BOOTSTRAP_IDENTITY_LIMIT`].
/// 3. The CPU must enter in 64-bit 4-level paging (`CR4.LA57 == 0`) with `CPUID.80000001H:EDX.NX`
///    supported; `.text.boot` installs its own dedicated bootstrap stack below 4 GiB so firmware
///    stack placement above 4 GiB on high-RAM machines never faults.
pub const BOOTSTRAP_IDENTITY_LIMIT: u64 = 0x0000_0001_0000_0000;

/// Maximum virtual span (`2 MiB`) mapped by the `.text.boot` higher-half bootstrap table.
pub const KERNEL_BOOTSTRAP_MAX_SPAN: u64 = 2 * 1024 * 1024;

/// Canonical higher-half virtual base address of the Malrynth kernel (ADR-0007).
pub const KERNEL_VIRT_BASE: u64 = 0xFFFF_FFFF_8000_0000;

/// Upper bound on `PT_LOAD` segment descriptors recorded in [`BootInfo`].
pub const MAX_KERNEL_SEGMENTS: usize = 16;

/// Upper bound on normalised firmware memory regions passed in [`BootInfo::regions_phys`].
///
/// Sized at 512 entries (`12 KiB`) so desktop/workstation UEFI firmware maps with 250–450
/// descriptors fit without truncation while preserving pre-`ExitBootServices` churn headroom.
pub const MAX_FIRMWARE_MEMORY_REGIONS: usize = 512;

/// ELF `PF_X` permission flag: segment is executable.
pub const SEG_FLAG_EXEC: u32 = 1 << 0;
/// ELF `PF_W` permission flag: segment is writable.
pub const SEG_FLAG_WRITE: u32 = 1 << 1;
/// ELF `PF_R` permission flag: segment is readable.
pub const SEG_FLAG_READ: u32 = 1 << 2;

/// Description of one loaded kernel `PT_LOAD` segment for M1B page-table W^X mapping.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KernelSegment {
    /// Virtual address of the segment (`p_vaddr`).
    pub virt_addr: u64,
    /// Physical address where `malboot` placed the segment (`p_paddr`).
    pub phys_addr: u64,
    /// Size in memory (`p_memsz`), including `.bss` zero-fill.
    pub mem_size: u64,
    /// ELF `p_flags` (`SEG_FLAG_READ | SEG_FLAG_WRITE | SEG_FLAG_EXEC`).
    pub flags: u32,
    /// Explicit padding so the struct is 32 bytes with no implicit tail padding.
    pub _reserved: u32,
}

impl KernelSegment {
    /// Zeroed empty descriptor.
    pub const EMPTY: Self = Self {
        virt_addr: 0,
        phys_addr: 0,
        mem_size: 0,
        flags: 0,
        _reserved: 0,
    };
}

/// Classification of a physical memory region, normalised from the UEFI memory map.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryKind {
    /// Free for the kernel's physical allocator to claim.
    Usable = 0,
    /// Firmware-, hardware- or ACPI-reserved. Never allocate from this.
    Reserved = 1,
    /// Holds the loaded kernel image. Reserved until the kernel accounts for itself.
    KernelImage = 2,
    /// Holds the boot information block and the memory-region array.
    BootInfo = 3,
    /// UEFI runtime services code/data. Must be preserved if runtime services are kept.
    UefiRuntime = 4,
    /// ACPI tables that may be reclaimed after the kernel has parsed them.
    AcpiReclaimable = 5,
}

impl TryFrom<u32> for MemoryKind {
    type Error = ();

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Usable),
            1 => Ok(Self::Reserved),
            2 => Ok(Self::KernelImage),
            3 => Ok(Self::BootInfo),
            4 => Ok(Self::UefiRuntime),
            5 => Ok(Self::AcpiReclaimable),
            _ => Err(()),
        }
    }
}

impl From<MemoryKind> for u32 {
    fn from(value: MemoryKind) -> Self {
        value as u32
    }
}

/// A single contiguous physical memory region.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MemoryRegion {
    /// Physical start address, page-aligned.
    pub start_phys: u64,
    /// Length in bytes, a multiple of 4096.
    pub len: u64,
    /// What this region is.
    pub kind: u32,
    /// Explicit padding so the struct is 24 bytes with no implicit tail padding.
    pub _reserved: u32,
}

impl MemoryRegion {
    /// Physical address one past the end of this region.
    #[must_use]
    pub const fn end_phys(&self) -> Option<u64> {
        self.start_phys.checked_add(self.len)
    }
}

/// Pixel encoding of the linear framebuffer, normalised from the UEFI GOP pixel format.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    /// No framebuffer was available; all other framebuffer fields are zero.
    None = 0,
    /// 32-bit little-endian, byte order B, G, R, reserved.
    Bgrx8888 = 1,
    /// 32-bit little-endian, byte order R, G, B, reserved.
    Rgbx8888 = 2,
}

impl TryFrom<u32> for PixelFormat {
    type Error = ();

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::None),
            1 => Ok(Self::Bgrx8888),
            2 => Ok(Self::Rgbx8888),
            _ => Err(()),
        }
    }
}

impl From<PixelFormat> for u32 {
    fn from(value: PixelFormat) -> Self {
        value as u32
    }
}

/// A linear framebuffer discovered via the UEFI Graphics Output Protocol.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Framebuffer {
    /// Physical base address of the framebuffer.
    pub base_phys: u64,
    /// Total size in bytes.
    pub size: u64,
    /// Visible width in pixels.
    pub width: u32,
    /// Visible height in pixels.
    pub height: u32,
    /// Pixels per scanline, which may exceed `width` due to padding.
    pub stride_px: u32,
    /// Pixel encoding.
    pub format: u32,
}

/// The boot information block handed from `malboot` to the Malrynth kernel.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct BootInfo {
    /// Must equal [`BOOT_MAGIC`].
    pub magic: u64,
    /// Must equal [`BOOT_ABI_VERSION`].
    pub abi_version: u32,
    /// `size_of::<BootInfo>()`, so a future kernel can detect a shorter/longer block.
    pub struct_size: u32,

    /// Physical address of an array of [`MemoryRegion`] of length [`Self::regions_len`].
    pub regions_phys: u64,
    /// Number of entries in the memory-region array.
    pub regions_len: u64,
    /// Sum of the lengths of all [`MemoryKind::Usable`] regions, in bytes.
    pub usable_bytes: u64,

    /// Non-zero if [`Self::framebuffer`] is valid.
    pub framebuffer_present: u32,
    /// Explicit padding to keep the following `u64` naturally aligned.
    pub _pad0: u32,
    /// Framebuffer description; meaningful only when [`Self::framebuffer_present`] is set.
    pub framebuffer: Framebuffer,

    /// Physical base address at which the kernel image span was placed.
    pub kernel_phys_base: u64,
    /// Total physical size in bytes of the loaded kernel span.
    pub kernel_size: u64,

    /// Physical address of the UEFI system table, or 0 if unavailable.
    pub uefi_system_table_phys: u64,
    /// Physical address of the ACPI 2.0+ RSDP, or 0 if it was not found.
    pub acpi_rsdp_phys: u64,

    /// Canonical higher-half virtual base address of the kernel image.
    pub kernel_virt_base: u64,
    /// Number of valid entries in [`Self::kernel_segments`].
    pub kernel_segment_count: u32,
    /// Explicit alignment padding.
    pub _pad1: u32,
    /// Loaded ELF `PT_LOAD` segments for W^X kernel mapping.
    pub kernel_segments: [KernelSegment; MAX_KERNEL_SEGMENTS],
}

impl BootInfo {
    /// Returns `true` if the magic, version and struct size all match this build.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.magic == BOOT_MAGIC
            && self.abi_version == BOOT_ABI_VERSION
            && self.struct_size as usize == core::mem::size_of::<Self>()
    }

    /// Validates the fixed-width integer header fields (`magic`, `abi_version`, `struct_size`)
    /// directly from a raw pointer using exact `offset_of!` offsets before constructing a
    /// `&BootInfo` reference.
    ///
    /// # Safety
    ///
    /// `raw_ptr` must be non-null and point to at least `size_of::<BootInfo>()` readable mapped
    /// bytes. Alignment is not required for the header check itself, though callers must verify
    /// `align_of::<BootInfo>()` before forming `&BootInfo`.
    pub unsafe fn validate_raw_header(raw_ptr: *const u8) -> Result<(), (u64, u32, u32)> {
        // SAFETY: caller guarantees `raw_ptr..raw_ptr + size_of::<BootInfo>()` is readable;
        // `read_unaligned` reads primitive integers at exact `#[repr(C)]` field offsets.
        let (magic, abi_version, struct_size) = unsafe {
            let magic = raw_ptr
                .add(core::mem::offset_of!(Self, magic))
                .cast::<u64>()
                .read_unaligned();
            let abi_version = raw_ptr
                .add(core::mem::offset_of!(Self, abi_version))
                .cast::<u32>()
                .read_unaligned();
            let struct_size = raw_ptr
                .add(core::mem::offset_of!(Self, struct_size))
                .cast::<u32>()
                .read_unaligned();
            (magic, abi_version, struct_size)
        };
        if magic == BOOT_MAGIC
            && abi_version == BOOT_ABI_VERSION
            && struct_size as usize == core::mem::size_of::<Self>()
        {
            Ok(())
        } else {
            Err((magic, abi_version, struct_size))
        }
    }
}

/// The signature of the Malrynth kernel entry point.
///
/// `extern "sysv64"` is stated explicitly rather than relying on the target default, so the
/// calling convention is part of the contract and cannot drift with a target change.
///
/// # Safety
///
/// Called once by `malboot` with the physical address of a valid `BootInfo` block, on a
/// single CPU, with interrupts disabled. It never returns.
pub type KernelEntry = unsafe extern "sysv64" fn(boot_info_phys: u64) -> !;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magic_is_ascii_malrynth() {
        assert_eq!(&BOOT_MAGIC.to_be_bytes(), b"MALRYNTH");
    }

    #[test]
    fn layout_is_stable() {
        assert_eq!(core::mem::size_of::<MemoryRegion>(), 24);
        assert_eq!(core::mem::align_of::<MemoryRegion>(), 8);
        assert_eq!(core::mem::size_of::<Framebuffer>(), 32);
        assert_eq!(core::mem::size_of::<KernelSegment>(), 32);
        assert_eq!(core::mem::align_of::<KernelSegment>(), 8);
        assert_eq!(core::mem::size_of::<BootInfo>(), 640);
        assert_eq!(core::mem::align_of::<BootInfo>(), 8);
    }

    #[test]
    fn validity_check_rejects_wrong_magic() {
        let mut bi = zeroed_boot_info();
        assert!(bi.is_valid());
        bi.magic = 0;
        assert!(!bi.is_valid());
    }

    #[test]
    fn validity_check_rejects_wrong_version() {
        let mut bi = zeroed_boot_info();
        bi.abi_version = BOOT_ABI_VERSION + 1;
        assert!(!bi.is_valid());
        // SAFETY: `&bi` points to a complete initialized `BootInfo` on the host stack.
        assert_eq!(
            unsafe { BootInfo::validate_raw_header((&raw const bi).cast::<u8>()) },
            Err((
                BOOT_MAGIC,
                BOOT_ABI_VERSION + 1,
                core::mem::size_of::<BootInfo>() as u32
            ))
        );
        bi.abi_version = BOOT_ABI_VERSION;
        // SAFETY: `&bi` points to a complete initialized `BootInfo` on the host stack.
        assert_eq!(
            unsafe { BootInfo::validate_raw_header((&raw const bi).cast::<u8>()) },
            Ok(())
        );
    }

    #[test]
    fn wire_enum_codes_reject_unknown_values() {
        assert!(MemoryKind::try_from(u32::MAX).is_err());
        assert!(PixelFormat::try_from(u32::MAX).is_err());
        assert_eq!(u32::from(MemoryKind::Usable), 0);
        assert_eq!(u32::from(PixelFormat::Bgrx8888), 1);
    }

    #[test]
    fn region_end_is_start_plus_len() {
        let r = MemoryRegion {
            start_phys: 0x1000,
            len: 0x2000,
            kind: MemoryKind::Usable.into(),
            _reserved: 0,
        };
        assert_eq!(r.end_phys(), Some(0x3000));
    }

    fn zeroed_boot_info() -> BootInfo {
        BootInfo {
            magic: BOOT_MAGIC,
            abi_version: BOOT_ABI_VERSION,
            struct_size: core::mem::size_of::<BootInfo>() as u32,
            regions_phys: 0,
            regions_len: 0,
            usable_bytes: 0,
            framebuffer_present: 0,
            _pad0: 0,
            framebuffer: Framebuffer {
                base_phys: 0,
                size: 0,
                width: 0,
                height: 0,
                stride_px: 0,
                format: PixelFormat::None.into(),
            },
            kernel_phys_base: KERNEL_PHYS_BASE,
            kernel_size: 0,
            uefi_system_table_phys: 0,
            acpi_rsdp_phys: 0,
            kernel_virt_base: KERNEL_VIRT_BASE,
            kernel_segment_count: 0,
            _pad1: 0,
            kernel_segments: [KernelSegment::EMPTY; MAX_KERNEL_SEGMENTS],
        }
    }
}
