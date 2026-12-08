//! Bounded, read-only ACPI RSDP, RSDT/XSDT, and MADT (`"APIC"`) parser foundation for M1E.
//!
//! Security and scope rules (per `docs/roadmap/M1.md` and `docs/security/UNSAFE-RUST-POLICY.md`):
//! - Contains **zero `unsafe`**: all firmware bytes are read via [`AcpiPhysicalReader`] into
//!   bounded buffers and decoded with explicit little-endian byte extraction.
//! - Treats firmware tables as **untrusted structured input**: validates signatures, byte lengths,
//!   whole-table mod-256 checksums, `MAXPHYADDR` bounds, non-Usable ownership (`AcpiReclaimable`
//!   or `Reserved`), TLV record lengths (`>= 2` so `record_len == 0` can never loop infinitely),
//!   and duplicate/conflicting topology entries.
//! - Deliberately excludes AML, ACPI namespace, FADT/PM, PCIe MCFG, and SMP startup.

use crate::memory::{
    ARCH_MAX_PHYS_BITS, CanonicalRegion, OwnershipKind, PAGE_SIZE, PhysicalAddress, PhysicalFrame,
};

/// Upper bound on any single ACPI SDT read by the M1E parser (`4 KiB`, sufficient for RSDP,
/// RSDT/XSDT, and MADT on bounded desktop/workstation systems without dynamic allocation).
pub const MAX_ACPI_TABLE_BYTES: usize = 4096;

/// Standard ACPI System Description Table header byte size.
pub const ACPI_SDT_HEADER_LEN: usize = 36;
/// Minimum valid MADT byte length (`36`-byte SDT header + `4`-byte LAPIC addr + `4`-byte flags).
pub const MADT_MIN_LEN: usize = 44;

/// Maximum processor Local APIC / x2APIC entries recorded in [`MadtTopology`].
pub const MAX_MADT_LOCAL_APICS: usize = 64;
/// Maximum I/O APIC entries recorded in [`MadtTopology`].
pub const MAX_MADT_IO_APICS: usize = 8;
/// Maximum Interrupt Source Override (`ISO`) entries recorded in [`MadtTopology`].
pub const MAX_MADT_SOURCE_OVERRIDES: usize = 32;
/// Maximum Local APIC NMI entries recorded in [`MadtTopology`].
pub const MAX_MADT_LOCAL_NMIS: usize = 16;

/// Abstract read-only accessor for firmware physical memory (`AcpiReclaimable` / mapped window).
pub trait AcpiPhysicalReader {
    /// Copies `dst.len()` bytes starting at `phys_addr` into `dst`, failing closed if unmapped or
    /// outside firmware-table bounds.
    fn read_physical(&self, phys_addr: u64, dst: &mut [u8]) -> Result<(), AcpiError>;
}

/// Errors returned while validating untrusted ACPI RSDP, RSDT/XSDT, or MADT structures.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AcpiError {
    /// Physical address is zero, overflows `u64`, or exceeds `1 << max_phys_bits`.
    InvalidPhysicalAddress,
    /// Table physical span overlaps allocatable `Usable` RAM or unreserved space.
    NotFirmwareReservedMemory,
    /// Underlying [`AcpiPhysicalReader`] refused the physical read.
    PhysicalReadFailed,
    /// RSDP `"RSD PTR "` or SDT 4-byte signature mismatch.
    BadSignature,
    /// Byte-sum modulo 256 checksum failed.
    BadChecksum,
    /// Header `length` is smaller than architectural minimum or exceeds [`MAX_ACPI_TABLE_BYTES`].
    InvalidTableLength,
    /// RSDT/XSDT entry payload size is not an exact multiple of 4 or 8 bytes, or has zero entries.
    MalformedRootDirectory,
    /// No `"APIC"` (MADT) table was found in XSDT/RSDT.
    MadtNotFound,
    /// MADT variable-length TLV record had `record_len < 2`, truncated past table end, or
    /// disagreed with the architectural size of a known entry type.
    MalformedMadtRecord,
    /// Invalid Local APIC or I/O APIC MMIO physical base (`0`, misaligned, or `>= 1 << max_phys_bits`).
    InvalidApicAddress,
    /// Invalid `MPS INTI` polarity or trigger-mode bit encoding (`0b10` is reserved by ACPI spec).
    InvalidInterruptFlags,
    /// Duplicate APIC ID, duplicate I/O APIC ID / GSI base, or conflicting Interrupt Source Override.
    DuplicateOrConflictingEntry,
    /// Valid entries exceeded fixed M1E bounded array capacity.
    CapacityExceeded,
}

/// Validated ACPI Root System Description Pointer (`RSDP`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ValidatedRsdp {
    /// ACPI revision (`0` = ACPI 1.0, `>= 2` = ACPI 2.0+).
    pub revision: u8,
    /// 6-byte ASCII OEM ID.
    pub oem_id: [u8; 6],
    /// 32-bit physical address of `RSDT` (may be `0` on pure 64-bit XSDT systems).
    pub rsdt_phys: u32,
    /// 64-bit physical address of `XSDT` (`Some` when `revision >= 2` and non-zero).
    pub xsdt_phys: Option<u64>,
}

/// Validated 36-byte ACPI System Description Table header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AcpiSdtHeader {
    /// 4-byte ASCII signature (`*b"RSDT"`, `*b"XSDT"`, `*b"APIC"`, etc.).
    pub signature: [u8; 4],
    /// Total byte length of the table including this 36-byte header.
    pub length: u32,
    /// Table revision.
    pub revision: u8,
    /// 6-byte OEM identifier.
    pub oem_id: [u8; 6],
}

/// Processor Local APIC or Local x2APIC entry from MADT Type `0` or Type `9`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MadtLocalApic {
    /// ACPI Processor UID.
    pub acpi_processor_uid: u32,
    /// Hardware APIC ID (8-bit for Type 0; 32-bit for Type 9 x2APIC).
    pub apic_id: u32,
    /// Firmware marks this logical processor enabled at boot (MADT processor flag bit 0).
    pub enabled: bool,
    /// A disabled processor can be enabled later by the OS (flag bit 1, ACPI 6.3+).
    pub online_capable: bool,
    /// Whether this record originated from a Type 9 x2APIC structure.
    pub is_x2apic: bool,
}

impl MadtLocalApic {
    const EMPTY: Self = Self {
        acpi_processor_uid: 0,
        apic_id: 0,
        enabled: false,
        online_capable: false,
        is_x2apic: false,
    };
}

/// I/O APIC controller entry from MADT Type `1`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MadtIoApic {
    /// I/O APIC identifier.
    pub io_apic_id: u8,
    /// 4 KiB-aligned MMIO physical base address.
    pub mmio_phys: u64,
    /// First Global System Interrupt (`GSI`) handled by this I/O APIC.
    pub gsi_base: u32,
}

impl MadtIoApic {
    const EMPTY: Self = Self {
        io_apic_id: 0,
        mmio_phys: 0,
        gsi_base: 0,
    };
}

/// ACPI `MPS INTI` pin polarity (`bits[1:0]`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Polarity {
    /// Conforms to bus specifications (`00b`).
    BusDefault,
    /// Active high (`01b`).
    ActiveHigh,
    /// Active low (`11b`).
    ActiveLow,
}

/// ACPI `MPS INTI` trigger mode (`bits[3:2]`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TriggerMode {
    /// Conforms to bus specifications (`00b`).
    BusDefault,
    /// Edge-triggered (`01b`).
    Edge,
    /// Level-triggered (`11b`).
    Level,
}

/// Interrupt Source Override (`ISO`) entry from MADT Type `2` (e.g. ISA IRQ0 -> GSI 2).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MadtInterruptSourceOverride {
    /// Source bus (`0` = ISA).
    pub bus: u8,
    /// Bus-relative source IRQ (`0..15` on ISA).
    pub source_irq: u8,
    /// Target Global System Interrupt (`GSI`).
    pub gsi: u32,
    /// Decoded pin polarity.
    pub polarity: Polarity,
    /// Decoded trigger mode.
    pub trigger_mode: TriggerMode,
}

impl MadtInterruptSourceOverride {
    const EMPTY: Self = Self {
        bus: 0,
        source_irq: 0,
        gsi: 0,
        polarity: Polarity::BusDefault,
        trigger_mode: TriggerMode::BusDefault,
    };
}

/// Local APIC Non-Maskable Interrupt (`NMI`) pin connection from MADT Type `4`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MadtLocalApicNmi {
    /// Target ACPI Processor UID (`0xFF` = all processors).
    pub acpi_processor_uid: u8,
    /// Local APIC `LINT#` pin (`0` = `LINT0`, `1` = `LINT1`).
    pub lint_pin: u8,
    /// Decoded pin polarity.
    pub polarity: Polarity,
    /// Decoded trigger mode.
    pub trigger_mode: TriggerMode,
}

impl MadtLocalApicNmi {
    const EMPTY: Self = Self {
        acpi_processor_uid: 0,
        lint_pin: 0,
        polarity: Polarity::BusDefault,
        trigger_mode: TriggerMode::BusDefault,
    };
}

/// Bounded, validated MADT interrupt and CPU topology ready for M1E / M1D I/O APIC routing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MadtTopology {
    /// Effective Local APIC physical base address (incorporating any Type `5` 64-bit override).
    pub local_apic_phys: u64,
    /// Whether legacy dual-8259A PIC hardware is present (`PCAT_COMPAT`, MADT flags bit 0).
    pub has_legacy_8259_pic: bool,
    local_apics: [MadtLocalApic; MAX_MADT_LOCAL_APICS],
    local_apic_count: usize,
    io_apics: [MadtIoApic; MAX_MADT_IO_APICS],
    io_apic_count: usize,
    source_overrides: [MadtInterruptSourceOverride; MAX_MADT_SOURCE_OVERRIDES],
    source_override_count: usize,
    local_nmis: [MadtLocalApicNmi; MAX_MADT_LOCAL_NMIS],
    local_nmi_count: usize,
    /// Count of forward-compatible unknown TLV record types safely skipped.
    pub skipped_unknown_records: usize,
}

impl MadtTopology {
    /// Validated processor Local APIC / x2APIC descriptors.
    #[must_use]
    pub fn local_apics(&self) -> &[MadtLocalApic] {
        &self.local_apics[..self.local_apic_count]
    }

    /// Validated I/O APIC descriptors.
    #[must_use]
    pub fn io_apics(&self) -> &[MadtIoApic] {
        &self.io_apics[..self.io_apic_count]
    }

    /// Validated Interrupt Source Override (`ISO`) descriptors.
    #[must_use]
    pub fn source_overrides(&self) -> &[MadtInterruptSourceOverride] {
        &self.source_overrides[..self.source_override_count]
    }

    /// Validated Local APIC NMI descriptors.
    #[must_use]
    pub fn local_nmis(&self) -> &[MadtLocalApicNmi] {
        &self.local_nmis[..self.local_nmi_count]
    }
}

/// Verifies that every 4 KiB page covering `[phys_start, phys_start + byte_len)` is classified as
/// [`OwnershipKind::AcpiReclaimable`] or [`OwnershipKind::Reserved`] in M1A's canonical map,
/// refusing pointers into allocatable `Usable` RAM or unmapped holes.
pub fn validate_firmware_table_ownership(
    phys_start: u64,
    byte_len: u64,
    canonical: &[CanonicalRegion],
) -> Result<(), AcpiError> {
    if phys_start == 0 || byte_len == 0 {
        return Err(AcpiError::InvalidPhysicalAddress);
    }
    let phys_end = phys_start
        .checked_add(byte_len)
        .ok_or(AcpiError::InvalidPhysicalAddress)?;
    let start_aligned = PhysicalAddress::new(phys_start)
        .align_down(PAGE_SIZE)
        .ok_or(AcpiError::InvalidPhysicalAddress)?;
    let end_aligned = PhysicalAddress::new(phys_end)
        .checked_align_up(PAGE_SIZE)
        .ok_or(AcpiError::InvalidPhysicalAddress)?;
    let start_frame =
        PhysicalFrame::from_address(start_aligned).ok_or(AcpiError::InvalidPhysicalAddress)?;
    let end_frame =
        PhysicalFrame::from_address(end_aligned).ok_or(AcpiError::InvalidPhysicalAddress)?;

    let mut cursor = start_frame.number();
    for region in canonical {
        if region.frames.end.number() <= cursor {
            continue;
        }
        let allowed = matches!(
            region.kind,
            OwnershipKind::AcpiReclaimable | OwnershipKind::Reserved
        );
        if region.frames.start.number() > cursor || !allowed {
            return Err(AcpiError::NotFirmwareReservedMemory);
        }
        if region.frames.end.number() >= end_frame.number() {
            return Ok(());
        }
        cursor = region.frames.end.number();
    }
    Err(AcpiError::NotFirmwareReservedMemory)
}

/// Verifies that a 4 KiB-aligned hardware MMIO aperture (`Local APIC` or `I/O APIC`) does not
/// overlap any RAM, handoff, kernel, runtime, or framebuffer region in M1A's canonical map.
///
/// Legitimate x86-64 APIC/IOAPIC apertures either lie in an unmapped firmware hole outside the
/// memory map or inside an `OwnershipKind::Reserved` descriptor (`EFI_MEMORY_MAPPED_IO` /
/// `EFI_RESERVED_MEMORY_TYPE`). Rejecting RAM-backed kinds prevents malformed MADT tables from
/// silently reclassifying RAM as uncached MMIO and corrupting memory via register writes.
pub fn validate_mmio_aperture_non_ram(
    phys_page: u64,
    max_phys_bits: u8,
    canonical: &[CanonicalRegion],
) -> Result<(), AcpiError> {
    if !(32..=ARCH_MAX_PHYS_BITS).contains(&max_phys_bits)
        || phys_page == 0
        || !phys_page.is_multiple_of(PAGE_SIZE)
    {
        return Err(AcpiError::InvalidApicAddress);
    }
    let phys_limit = 1u64 << max_phys_bits;
    if phys_page
        .checked_add(PAGE_SIZE)
        .is_none_or(|end| end > phys_limit)
    {
        return Err(AcpiError::InvalidApicAddress);
    }
    let frame = PhysicalFrame::from_address(PhysicalAddress::new(phys_page))
        .ok_or(AcpiError::InvalidApicAddress)?;
    for region in canonical {
        if region.frames.contains(frame) && region.kind != OwnershipKind::Reserved {
            return Err(AcpiError::InvalidApicAddress);
        }
    }
    Ok(())
}

/// Validates and parses an ACPI 1.0 or 2.0+ `RSDP` structure at `rsdp_phys`.
pub fn parse_rsdp<R: AcpiPhysicalReader>(
    rsdp_phys: u64,
    max_phys_bits: u8,
    reader: &R,
) -> Result<ValidatedRsdp, AcpiError> {
    check_phys_span(rsdp_phys, 20, max_phys_bits)?;
    let mut v1 = [0u8; 20];
    reader.read_physical(rsdp_phys, &mut v1)?;
    if v1[0..8] != *b"RSD PTR " {
        return Err(AcpiError::BadSignature);
    }
    if !checksum_valid(&v1) {
        return Err(AcpiError::BadChecksum);
    }

    let mut oem_id = [0u8; 6];
    oem_id.copy_from_slice(&v1[9..15]);
    let revision = v1[15];
    let rsdt_phys = read_u32_le(&v1, 16)?;

    if revision == 0 {
        if rsdt_phys == 0 {
            return Err(AcpiError::InvalidPhysicalAddress);
        }
        return Ok(ValidatedRsdp {
            revision,
            oem_id,
            rsdt_phys,
            xsdt_phys: None,
        });
    }

    // ACPI 2.0+ extended RSDP (`length` at offset 20..24, minimum 36 bytes).
    check_phys_span(rsdp_phys, 36, max_phys_bits)?;
    let mut hdr36 = [0u8; 36];
    reader.read_physical(rsdp_phys, &mut hdr36)?;
    let ext_len = read_u32_le(&hdr36, 20)? as usize;
    if !(36..=256).contains(&ext_len) {
        return Err(AcpiError::InvalidTableLength);
    }
    check_phys_span(rsdp_phys, ext_len as u64, max_phys_bits)?;
    let mut full = [0u8; 256];
    reader.read_physical(rsdp_phys, &mut full[..ext_len])?;
    if !checksum_valid(&full[..ext_len]) {
        return Err(AcpiError::BadChecksum);
    }

    let xsdt_raw = read_u64_le(&full[..ext_len], 24)?;
    let xsdt_phys = if xsdt_raw != 0 {
        check_phys_span(xsdt_raw, ACPI_SDT_HEADER_LEN as u64, max_phys_bits)?;
        Some(xsdt_raw)
    } else {
        None
    };
    if xsdt_phys.is_none() && rsdt_phys == 0 {
        return Err(AcpiError::InvalidPhysicalAddress);
    }

    Ok(ValidatedRsdp {
        revision,
        oem_id,
        rsdt_phys,
        xsdt_phys,
    })
}

/// Reads and checksum-validates a complete ACPI SDT into `scratch`, returning `(header, len)`.
pub fn read_validated_sdt<'a, R: AcpiPhysicalReader>(
    table_phys: u64,
    max_phys_bits: u8,
    reader: &R,
    scratch: &'a mut [u8; MAX_ACPI_TABLE_BYTES],
) -> Result<(AcpiSdtHeader, &'a [u8]), AcpiError> {
    check_phys_span(table_phys, ACPI_SDT_HEADER_LEN as u64, max_phys_bits)?;
    reader.read_physical(table_phys, &mut scratch[..ACPI_SDT_HEADER_LEN])?;

    let mut signature = [0u8; 4];
    signature.copy_from_slice(&scratch[0..4]);
    let length = read_u32_le(&scratch[..ACPI_SDT_HEADER_LEN], 4)?;
    let len_usize = length as usize;
    if !(ACPI_SDT_HEADER_LEN..=MAX_ACPI_TABLE_BYTES).contains(&len_usize) {
        return Err(AcpiError::InvalidTableLength);
    }
    check_phys_span(table_phys, length as u64, max_phys_bits)?;
    reader.read_physical(table_phys, &mut scratch[..len_usize])?;
    if !checksum_valid(&scratch[..len_usize]) {
        return Err(AcpiError::BadChecksum);
    }

    let revision = scratch[8];
    let mut oem_id = [0u8; 6];
    oem_id.copy_from_slice(&scratch[10..16]);

    Ok((
        AcpiSdtHeader {
            signature,
            length,
            revision,
            oem_id,
        },
        &scratch[..len_usize],
    ))
}

/// Traverses `XSDT` (preferred when present) or `RSDT` to locate the physical address of `"APIC"`
/// (`MADT`), validating the root table checksum and rejecting contradictory duplicate `"APIC"`
/// entries.
pub fn discover_madt_phys<R: AcpiPhysicalReader>(
    rsdp: &ValidatedRsdp,
    max_phys_bits: u8,
    reader: &R,
) -> Result<u64, AcpiError> {
    let mut scratch = [0u8; MAX_ACPI_TABLE_BYTES];
    discover_madt_phys_with_scratch(rsdp, max_phys_bits, reader, &mut scratch)
}

/// Traverses `XSDT` or `RSDT` using caller-supplied `scratch` storage so early boot only allocates
/// a single 4 KiB SDT buffer on the kernel stack.
pub fn discover_madt_phys_with_scratch<R: AcpiPhysicalReader>(
    rsdp: &ValidatedRsdp,
    max_phys_bits: u8,
    reader: &R,
    scratch: &mut [u8; MAX_ACPI_TABLE_BYTES],
) -> Result<u64, AcpiError> {
    if let Some(xsdt_phys) = rsdp.xsdt_phys {
        let (hdr, bytes) = read_validated_sdt(xsdt_phys, max_phys_bits, reader, scratch)?;
        if hdr.signature != *b"XSDT" {
            return Err(AcpiError::BadSignature);
        }
        let payload = &bytes[ACPI_SDT_HEADER_LEN..];
        if payload.is_empty() || !payload.len().is_multiple_of(8) {
            return Err(AcpiError::MalformedRootDirectory);
        }
        let mut found: Option<u64> = None;
        for offset in (0..payload.len()).step_by(8) {
            let entry_phys = read_u64_le(payload, offset)?;
            if entry_phys == 0 {
                continue;
            }
            check_phys_span(entry_phys, ACPI_SDT_HEADER_LEN as u64, max_phys_bits)?;
            let mut sig = [0u8; 4];
            reader.read_physical(entry_phys, &mut sig)?;
            if sig == *b"APIC" {
                match found {
                    None => found = Some(entry_phys),
                    Some(prev) if prev == entry_phys => {}
                    Some(_) => return Err(AcpiError::DuplicateOrConflictingEntry),
                }
            }
        }
        return found.ok_or(AcpiError::MadtNotFound);
    }

    let rsdt_phys = u64::from(rsdp.rsdt_phys);
    let (hdr, bytes) = read_validated_sdt(rsdt_phys, max_phys_bits, reader, scratch)?;
    if hdr.signature != *b"RSDT" {
        return Err(AcpiError::BadSignature);
    }
    let payload = &bytes[ACPI_SDT_HEADER_LEN..];
    if payload.is_empty() || !payload.len().is_multiple_of(4) {
        return Err(AcpiError::MalformedRootDirectory);
    }
    let mut found: Option<u64> = None;
    for offset in (0..payload.len()).step_by(4) {
        let entry_phys = u64::from(read_u32_le(payload, offset)?);
        if entry_phys == 0 {
            continue;
        }
        check_phys_span(entry_phys, ACPI_SDT_HEADER_LEN as u64, max_phys_bits)?;
        let mut sig = [0u8; 4];
        reader.read_physical(entry_phys, &mut sig)?;
        if sig == *b"APIC" {
            match found {
                None => found = Some(entry_phys),
                Some(prev) if prev == entry_phys => {}
                Some(_) => return Err(AcpiError::DuplicateOrConflictingEntry),
            }
        }
    }
    found.ok_or(AcpiError::MadtNotFound)
}

/// Parses and validates an in-memory `"APIC"` (`MADT`) table buffer.
pub fn parse_madt_bytes(data: &[u8], max_phys_bits: u8) -> Result<MadtTopology, AcpiError> {
    if !(32..=ARCH_MAX_PHYS_BITS).contains(&max_phys_bits) {
        return Err(AcpiError::InvalidPhysicalAddress);
    }
    if data.len() < MADT_MIN_LEN || data.len() > MAX_ACPI_TABLE_BYTES {
        return Err(AcpiError::InvalidTableLength);
    }
    if data[0..4] != *b"APIC" {
        return Err(AcpiError::BadSignature);
    }
    let declared_len = read_u32_le(data, 4)? as usize;
    if declared_len != data.len() {
        return Err(AcpiError::InvalidTableLength);
    }
    if !checksum_valid(data) {
        return Err(AcpiError::BadChecksum);
    }

    let phys_limit = 1u64 << max_phys_bits;
    let mut local_apic_phys = u64::from(read_u32_le(data, 36)?);
    let flags = read_u32_le(data, 40)?;

    let mut topo = MadtTopology {
        local_apic_phys,
        has_legacy_8259_pic: (flags & 1) != 0,
        local_apics: [MadtLocalApic::EMPTY; MAX_MADT_LOCAL_APICS],
        local_apic_count: 0,
        io_apics: [MadtIoApic::EMPTY; MAX_MADT_IO_APICS],
        io_apic_count: 0,
        source_overrides: [MadtInterruptSourceOverride::EMPTY; MAX_MADT_SOURCE_OVERRIDES],
        source_override_count: 0,
        local_nmis: [MadtLocalApicNmi::EMPTY; MAX_MADT_LOCAL_NMIS],
        local_nmi_count: 0,
        skipped_unknown_records: 0,
    };

    let mut saw_lapic_override: Option<u64> = None;
    let mut offset = MADT_MIN_LEN;
    while offset < data.len() {
        if data.len() - offset < 2 {
            return Err(AcpiError::MalformedMadtRecord);
        }
        let entry_type = data[offset];
        let record_len = data[offset + 1] as usize;
        if record_len < 2 || offset + record_len > data.len() {
            return Err(AcpiError::MalformedMadtRecord);
        }
        let rec = &data[offset..offset + record_len];

        match entry_type {
            // Type 0: Processor Local APIC (8 bytes)
            0 => {
                if record_len != 8 {
                    return Err(AcpiError::MalformedMadtRecord);
                }
                let uid = u32::from(rec[2]);
                let apic_id = u32::from(rec[3]);
                let lapic_flags = read_u32_le(rec, 4)?;
                let enabled = (lapic_flags & 1) != 0;
                // Online Capable is reserved when Enabled is set. Do not use it to route.
                let online_capable = !enabled && (lapic_flags & 2) != 0;
                if enabled || online_capable {
                    // 0xFF is the xAPIC physical broadcast ID and is invalid as an enabled Type 0
                    // unicast APIC ID (ACPI §5.2.12.2 / Intel SDM Vol. 3A §10.4.6).
                    if apic_id == 0xFF {
                        return Err(AcpiError::InvalidApicAddress);
                    }
                    if topo.local_apics[..topo.local_apic_count]
                        .iter()
                        .any(|existing| {
                            existing.apic_id == apic_id || existing.acpi_processor_uid == uid
                        })
                    {
                        return Err(AcpiError::DuplicateOrConflictingEntry);
                    }
                    if topo.local_apic_count >= MAX_MADT_LOCAL_APICS {
                        return Err(AcpiError::CapacityExceeded);
                    }
                    topo.local_apics[topo.local_apic_count] = MadtLocalApic {
                        acpi_processor_uid: uid,
                        apic_id,
                        enabled,
                        online_capable,
                        is_x2apic: false,
                    };
                    topo.local_apic_count += 1;
                }
            }
            // Type 1: I/O APIC (12 bytes)
            1 => {
                if record_len != 12 {
                    return Err(AcpiError::MalformedMadtRecord);
                }
                let io_apic_id = rec[2];
                let mmio_phys = u64::from(read_u32_le(rec, 4)?);
                let gsi_base = read_u32_le(rec, 8)?;
                if mmio_phys == 0
                    || !mmio_phys.is_multiple_of(PAGE_SIZE)
                    || mmio_phys
                        .checked_add(PAGE_SIZE)
                        .is_none_or(|e| e > phys_limit)
                {
                    return Err(AcpiError::InvalidApicAddress);
                }
                if topo.io_apics[..topo.io_apic_count].iter().any(|existing| {
                    existing.io_apic_id == io_apic_id
                        || existing.mmio_phys == mmio_phys
                        || existing.gsi_base == gsi_base
                }) {
                    return Err(AcpiError::DuplicateOrConflictingEntry);
                }
                if topo.io_apic_count >= MAX_MADT_IO_APICS {
                    return Err(AcpiError::CapacityExceeded);
                }
                topo.io_apics[topo.io_apic_count] = MadtIoApic {
                    io_apic_id,
                    mmio_phys,
                    gsi_base,
                };
                topo.io_apic_count += 1;
            }
            // Type 2: Interrupt Source Override (10 bytes; ACPI §5.2.12.5 defines only bus 0 = ISA 0..15)
            2 => {
                if record_len != 10 {
                    return Err(AcpiError::MalformedMadtRecord);
                }
                let bus = rec[2];
                let source_irq = rec[3];
                if bus != 0 || source_irq >= 16 {
                    return Err(AcpiError::MalformedMadtRecord);
                }
                let gsi = read_u32_le(rec, 4)?;
                let inti_flags = read_u16_le(rec, 8)?;
                let (polarity, trigger_mode) = decode_inti_flags(inti_flags)?;

                let candidate = MadtInterruptSourceOverride {
                    bus,
                    source_irq,
                    gsi,
                    polarity,
                    trigger_mode,
                };
                if let Some(existing) = topo.source_overrides[..topo.source_override_count]
                    .iter()
                    .find(|ex| ex.bus == bus && ex.source_irq == source_irq)
                {
                    // Identical duplicate from buggy firmware is deduplicated; conflicting
                    // override for the same `(bus, source_irq)` is rejected!
                    if *existing != candidate {
                        return Err(AcpiError::DuplicateOrConflictingEntry);
                    }
                } else {
                    if topo.source_override_count >= MAX_MADT_SOURCE_OVERRIDES {
                        return Err(AcpiError::CapacityExceeded);
                    }
                    topo.source_overrides[topo.source_override_count] = candidate;
                    topo.source_override_count += 1;
                }
            }
            // Type 4: Local APIC NMI (6 bytes)
            4 => {
                if record_len != 6 {
                    return Err(AcpiError::MalformedMadtRecord);
                }
                let uid = rec[2];
                let inti_flags = read_u16_le(rec, 3)?;
                let lint_pin = rec[5];
                if lint_pin > 1 {
                    return Err(AcpiError::MalformedMadtRecord);
                }
                let (polarity, trigger_mode) = decode_inti_flags(inti_flags)?;
                let candidate = MadtLocalApicNmi {
                    acpi_processor_uid: uid,
                    lint_pin,
                    polarity,
                    trigger_mode,
                };
                if let Some(existing) = topo.local_nmis[..topo.local_nmi_count]
                    .iter()
                    .find(|ex| ex.acpi_processor_uid == uid && ex.lint_pin == lint_pin)
                {
                    if *existing != candidate {
                        return Err(AcpiError::DuplicateOrConflictingEntry);
                    }
                } else {
                    if topo.local_nmi_count >= MAX_MADT_LOCAL_NMIS {
                        return Err(AcpiError::CapacityExceeded);
                    }
                    topo.local_nmis[topo.local_nmi_count] = candidate;
                    topo.local_nmi_count += 1;
                }
            }
            // Type 5: Local APIC Address Override (12 bytes)
            5 => {
                if record_len != 12 {
                    return Err(AcpiError::MalformedMadtRecord);
                }
                let override_phys = read_u64_le(rec, 4)?;
                match saw_lapic_override {
                    None => saw_lapic_override = Some(override_phys),
                    Some(prev) if prev == override_phys => {}
                    Some(_) => return Err(AcpiError::DuplicateOrConflictingEntry),
                }
                local_apic_phys = override_phys;
            }
            // Type 9: Processor Local x2APIC (16 bytes)
            9 => {
                if record_len != 16 {
                    return Err(AcpiError::MalformedMadtRecord);
                }
                let apic_id = read_u32_le(rec, 4)?;
                let lapic_flags = read_u32_le(rec, 8)?;
                let uid = read_u32_le(rec, 12)?;
                let enabled = (lapic_flags & 1) != 0;
                // Online Capable is reserved when Enabled is set. Do not use it to route.
                let online_capable = !enabled && (lapic_flags & 2) != 0;
                if enabled || online_capable {
                    if apic_id == u32::MAX {
                        return Err(AcpiError::InvalidApicAddress);
                    }
                    if topo.local_apics[..topo.local_apic_count]
                        .iter()
                        .any(|existing| {
                            existing.apic_id == apic_id || existing.acpi_processor_uid == uid
                        })
                    {
                        return Err(AcpiError::DuplicateOrConflictingEntry);
                    }
                    if topo.local_apic_count >= MAX_MADT_LOCAL_APICS {
                        return Err(AcpiError::CapacityExceeded);
                    }
                    topo.local_apics[topo.local_apic_count] = MadtLocalApic {
                        acpi_processor_uid: uid,
                        apic_id,
                        enabled,
                        online_capable,
                        is_x2apic: true,
                    };
                    topo.local_apic_count += 1;
                }
            }
            // Type 10: Local x2APIC NMI (12 bytes; ACPI §5.2.12.13)
            10 => {
                if record_len != 12 {
                    return Err(AcpiError::MalformedMadtRecord);
                }
                let inti_flags = read_u16_le(rec, 2)?;
                let lint_pin = rec[8];
                if lint_pin > 1 {
                    return Err(AcpiError::MalformedMadtRecord);
                }
                let _ = decode_inti_flags(inti_flags)?;
                topo.skipped_unknown_records += 1;
            }
            _ => {
                topo.skipped_unknown_records += 1;
            }
        }

        offset += record_len;
    }

    if local_apic_phys == 0
        || !local_apic_phys.is_multiple_of(PAGE_SIZE)
        || local_apic_phys
            .checked_add(PAGE_SIZE)
            .is_none_or(|end| end > phys_limit)
    {
        return Err(AcpiError::InvalidApicAddress);
    }
    if topo.io_apics[..topo.io_apic_count]
        .iter()
        .any(|io| io.mmio_phys == local_apic_phys)
    {
        return Err(AcpiError::DuplicateOrConflictingEntry);
    }
    topo.local_apic_phys = local_apic_phys;

    Ok(topo)
}

fn check_phys_span(phys: u64, len: u64, max_phys_bits: u8) -> Result<(), AcpiError> {
    if !(32..=ARCH_MAX_PHYS_BITS).contains(&max_phys_bits) || phys == 0 || len == 0 {
        return Err(AcpiError::InvalidPhysicalAddress);
    }
    let phys_limit = 1u64 << max_phys_bits;
    let end = phys
        .checked_add(len)
        .ok_or(AcpiError::InvalidPhysicalAddress)?;
    if end > phys_limit {
        return Err(AcpiError::InvalidPhysicalAddress);
    }
    Ok(())
}

fn checksum_valid(bytes: &[u8]) -> bool {
    let mut sum = 0u8;
    for &b in bytes {
        sum = sum.wrapping_add(b);
    }
    sum == 0
}

fn decode_inti_flags(flags: u16) -> Result<(Polarity, TriggerMode), AcpiError> {
    if (flags & !0x000F) != 0 {
        return Err(AcpiError::InvalidInterruptFlags);
    }
    let polarity = match flags & 0b11 {
        0b00 => Polarity::BusDefault,
        0b01 => Polarity::ActiveHigh,
        0b11 => Polarity::ActiveLow,
        _ => return Err(AcpiError::InvalidInterruptFlags), // `0b10` reserved in ACPI spec
    };
    let trigger = match (flags >> 2) & 0b11 {
        0b00 => TriggerMode::BusDefault,
        0b01 => TriggerMode::Edge,
        0b11 => TriggerMode::Level,
        _ => return Err(AcpiError::InvalidInterruptFlags), // `0b10` reserved in ACPI spec
    };
    Ok((polarity, trigger))
}

fn read_u16_le(data: &[u8], offset: usize) -> Result<u16, AcpiError> {
    let end = offset.checked_add(2).ok_or(AcpiError::InvalidTableLength)?;
    let b = data.get(offset..end).ok_or(AcpiError::InvalidTableLength)?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

fn read_u32_le(data: &[u8], offset: usize) -> Result<u32, AcpiError> {
    let end = offset.checked_add(4).ok_or(AcpiError::InvalidTableLength)?;
    let b = data.get(offset..end).ok_or(AcpiError::InvalidTableLength)?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_u64_le(data: &[u8], offset: usize) -> Result<u64, AcpiError> {
    let end = offset.checked_add(8).ok_or(AcpiError::InvalidTableLength)?;
    let b = data.get(offset..end).ok_or(AcpiError::InvalidTableLength)?;
    Ok(u64::from_le_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::FrameRange;

    extern crate std;
    use std::collections::BTreeMap;
    use std::vec::Vec;

    struct MockFirmwareMem {
        bytes: BTreeMap<u64, u8>,
    }

    impl MockFirmwareMem {
        fn new() -> Self {
            Self {
                bytes: BTreeMap::new(),
            }
        }

        fn write(&mut self, phys: u64, slice: &[u8]) {
            for (idx, &b) in slice.iter().enumerate() {
                self.bytes.insert(phys + idx as u64, b);
            }
        }
    }

    impl AcpiPhysicalReader for MockFirmwareMem {
        fn read_physical(&self, phys_addr: u64, dst: &mut [u8]) -> Result<(), AcpiError> {
            for (idx, slot) in dst.iter_mut().enumerate() {
                *slot = *self
                    .bytes
                    .get(&(phys_addr + idx as u64))
                    .ok_or(AcpiError::PhysicalReadFailed)?;
            }
            Ok(())
        }
    }

    fn seal_sdt_checksum(buf: &mut [u8]) {
        let len = buf.len() as u32;
        buf[4..8].copy_from_slice(&len.to_le_bytes());
        buf[9] = 0;
        let sum: u8 = buf.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
        buf[9] = 0u8.wrapping_sub(sum);
    }

    fn build_rsdp_v2(rsdt: u32, xsdt: u64) -> [u8; 36] {
        let mut r = [0u8; 36];
        r[0..8].copy_from_slice(b"RSD PTR ");
        r[9..15].copy_from_slice(b"MALRYN");
        r[15] = 2;
        r[16..20].copy_from_slice(&rsdt.to_le_bytes());
        let s1: u8 = r[0..20].iter().fold(0u8, |a, &b| a.wrapping_add(b));
        r[8] = 0u8.wrapping_sub(s1);
        r[20..24].copy_from_slice(&36u32.to_le_bytes());
        r[24..32].copy_from_slice(&xsdt.to_le_bytes());
        let s2: u8 = r.iter().fold(0u8, |a, &b| a.wrapping_add(b));
        r[32] = 0u8.wrapping_sub(s2);
        r
    }

    fn build_valid_madt() -> Vec<u8> {
        let mut m = Vec::from([0u8; 44]);
        m[0..4].copy_from_slice(b"APIC");
        m[8] = 4;
        m[10..16].copy_from_slice(b"MALRYN");
        m[36..40].copy_from_slice(&0xFEE0_0000u32.to_le_bytes());
        m[40..44].copy_from_slice(&1u32.to_le_bytes()); // PCAT_COMPAT

        // Type 0: CPU 0 enabled (8 bytes)
        m.extend_from_slice(&[0, 8, 0, 0, 1, 0, 0, 0]);
        // Type 0: CPU 1 enabled (8 bytes)
        m.extend_from_slice(&[0, 8, 1, 2, 1, 0, 0, 0]);
        // Type 0: disabled CPU slot (ignored for usable list)
        m.extend_from_slice(&[0, 8, 3, 255, 0, 0, 0, 0]);
        // Type 1: I/O APIC id=0 @ 0xFEC0_0000, GSI base 0 (12 bytes)
        let mut io = [0u8; 12];
        io[0] = 1;
        io[1] = 12;
        io[2] = 0;
        io[4..8].copy_from_slice(&0xFEC0_0000u32.to_le_bytes());
        io[8..12].copy_from_slice(&0u32.to_le_bytes());
        m.extend_from_slice(&io);
        // Type 2: ISA IRQ 0 -> GSI 2 (active high, edge: 0b0101 = 5) (10 bytes)
        let mut iso = [0u8; 10];
        iso[0] = 2;
        iso[1] = 10;
        iso[2] = 0;
        iso[3] = 0;
        iso[4..8].copy_from_slice(&2u32.to_le_bytes());
        iso[8..10].copy_from_slice(&0x0005u16.to_le_bytes());
        m.extend_from_slice(&iso);
        // Type 4: Local APIC NMI on LINT1 (all CPUs = 0xFF, active high + edge = 0x0005)
        m.extend_from_slice(&[4, 6, 0xFF, 0x05, 0x00, 1]);

        seal_sdt_checksum(&mut m);
        m
    }

    #[test]
    fn end_to_end_rsdp_xsdt_and_madt_discovery_succeeds() {
        let mut mem = MockFirmwareMem::new();
        let madt = build_valid_madt();
        let madt_phys = 0x7FF0_2000u64;
        mem.write(madt_phys, &madt);

        let mut xsdt = Vec::from([0u8; 36 + 8]);
        xsdt[0..4].copy_from_slice(b"XSDT");
        xsdt[8] = 1;
        xsdt[36..44].copy_from_slice(&madt_phys.to_le_bytes());
        seal_sdt_checksum(&mut xsdt);
        let xsdt_phys = 0x7FF0_1000u64;
        mem.write(xsdt_phys, &xsdt);

        let rsdp_bytes = build_rsdp_v2(0, xsdt_phys);
        let rsdp_phys = 0x7FF0_0000u64;
        mem.write(rsdp_phys, &rsdp_bytes);

        let rsdp = parse_rsdp(rsdp_phys, 39, &mem).unwrap();
        assert_eq!(rsdp.xsdt_phys, Some(xsdt_phys));
        let found_madt = discover_madt_phys(&rsdp, 39, &mem).unwrap();
        assert_eq!(found_madt, madt_phys);

        let mut scratch = [0u8; MAX_ACPI_TABLE_BYTES];
        let (_, madt_slice) = read_validated_sdt(found_madt, 39, &mem, &mut scratch).unwrap();
        let topo = parse_madt_bytes(madt_slice, 39).unwrap();

        assert_eq!(topo.local_apic_phys, 0xFEE0_0000);
        assert!(topo.has_legacy_8259_pic);
        assert_eq!(topo.local_apics().len(), 2);
        assert_eq!(topo.local_apics()[0].apic_id, 0);
        assert_eq!(topo.local_apics()[1].apic_id, 2);
        assert_eq!(topo.io_apics().len(), 1);
        assert_eq!(topo.io_apics()[0].mmio_phys, 0xFEC0_0000);
        assert_eq!(topo.source_overrides().len(), 1);
        assert_eq!(topo.source_overrides()[0].source_irq, 0);
        assert_eq!(topo.source_overrides()[0].gsi, 2);
        assert_eq!(topo.local_nmis().len(), 1);
        assert_eq!(topo.local_nmis()[0].lint_pin, 1);
    }

    #[test]
    fn rejects_bad_checksums_zero_length_tlv_duplicates_and_usable_ram_tables() {
        let mut bad_crc = build_valid_madt();
        bad_crc[10] ^= 0xFF;
        assert_eq!(parse_madt_bytes(&bad_crc, 39), Err(AcpiError::BadChecksum));

        // Zero-length TLV record (`record_len == 0`) must fail immediately, never infinite-loop.
        let mut zero_tlv = build_valid_madt();
        zero_tlv.extend_from_slice(&[0, 0]);
        seal_sdt_checksum(&mut zero_tlv);
        assert_eq!(
            parse_madt_bytes(&zero_tlv, 39),
            Err(AcpiError::MalformedMadtRecord)
        );

        // Duplicate enabled APIC ID (`0`) is rejected.
        let mut dup_cpu = build_valid_madt();
        dup_cpu.extend_from_slice(&[0, 8, 9, 0, 1, 0, 0, 0]);
        seal_sdt_checksum(&mut dup_cpu);
        assert_eq!(
            parse_madt_bytes(&dup_cpu, 39),
            Err(AcpiError::DuplicateOrConflictingEntry)
        );

        // Conflicting Interrupt Source Override on `(bus=0, irq=0)` -> `GSI 9` is rejected.
        let mut conflict_iso = build_valid_madt();
        conflict_iso.extend_from_slice(&[2, 10, 0, 0, 9, 0, 0, 0, 5, 0]);
        seal_sdt_checksum(&mut conflict_iso);
        assert_eq!(
            parse_madt_bytes(&conflict_iso, 39),
            Err(AcpiError::DuplicateOrConflictingEntry)
        );

        // Ownership gate accepts AcpiReclaimable/Reserved and rejects Usable RAM.
        let canonical = [
            CanonicalRegion {
                frames: FrameRange::new(
                    PhysicalFrame::from_number(0x10),
                    PhysicalFrame::from_number(0x20),
                )
                .unwrap(),
                kind: OwnershipKind::Usable,
            },
            CanonicalRegion {
                frames: FrameRange::new(
                    PhysicalFrame::from_number(0x7FF00),
                    PhysicalFrame::from_number(0x7FF10),
                )
                .unwrap(),
                kind: OwnershipKind::AcpiReclaimable,
            },
        ];
        assert_eq!(
            validate_firmware_table_ownership(0x7FF0_0000, 36, &canonical),
            Ok(())
        );
        assert_eq!(
            validate_firmware_table_ownership(0x0001_0000, 36, &canonical),
            Err(AcpiError::NotFirmwareReservedMemory)
        );
    }

    #[test]
    fn supports_64bit_local_apic_address_override_and_rsdt_fallback() {
        let mut madt = build_valid_madt();
        let mut ovr = [0u8; 12];
        ovr[0] = 5;
        ovr[1] = 12;
        ovr[4..12].copy_from_slice(&0x0000_0010_FEE0_0000u64.to_le_bytes());
        madt.extend_from_slice(&ovr);
        seal_sdt_checksum(&mut madt);

        // Rejected on 36-bit MAXPHYADDR (`0x10_FEE0_0000 >= 64 GiB`), accepted on 40-bit!
        assert_eq!(
            parse_madt_bytes(&madt, 36),
            Err(AcpiError::InvalidApicAddress)
        );
        let topo = parse_madt_bytes(&madt, 40).unwrap();
        assert_eq!(topo.local_apic_phys, 0x0000_0010_FEE0_0000);

        // ACPI 1.0 RSDP -> 32-bit RSDT fallback
        let mut mem = MockFirmwareMem::new();
        mem.write(0x7FE0_2000, &madt);
        let mut rsdt = Vec::from([0u8; 36 + 4]);
        rsdt[0..4].copy_from_slice(b"RSDT");
        rsdt[36..40].copy_from_slice(&0x7FE0_2000u32.to_le_bytes());
        seal_sdt_checksum(&mut rsdt);
        mem.write(0x7FE0_1000, &rsdt);

        let mut rsdp_v1 = [0u8; 20];
        rsdp_v1[0..8].copy_from_slice(b"RSD PTR ");
        rsdp_v1[15] = 0;
        rsdp_v1[16..20].copy_from_slice(&0x7FE0_1000u32.to_le_bytes());
        let s: u8 = rsdp_v1.iter().fold(0u8, |a, &b| a.wrapping_add(b));
        rsdp_v1[8] = 0u8.wrapping_sub(s);
        mem.write(0x7FE0_0000, &rsdp_v1);

        let rsdp = parse_rsdp(0x7FE0_0000, 40, &mem).unwrap();
        assert_eq!(rsdp.xsdt_phys, None);
        assert_eq!(discover_madt_phys(&rsdp, 40, &mem), Ok(0x7FE0_2000));
    }

    #[test]
    fn rejects_broadcast_apic_ids_conflicting_overrides_invalid_iso_and_ram_mmio() {
        // Enabled Type 0 CPU with xAPIC broadcast ID 0xFF must fail closed.
        let mut bcast_cpu = build_valid_madt();
        bcast_cpu.extend_from_slice(&[0, 8, 9, 0xFF, 1, 0, 0, 0]);
        seal_sdt_checksum(&mut bcast_cpu);
        assert_eq!(
            parse_madt_bytes(&bcast_cpu, 40),
            Err(AcpiError::InvalidApicAddress)
        );

        // Enabled Type 9 x2APIC with 0xFFFF_FFFF ID must fail closed.
        let mut x2_invalid = build_valid_madt();
        let mut t9 = [0u8; 16];
        t9[0] = 9;
        t9[1] = 16;
        t9[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        t9[8..12].copy_from_slice(&1u32.to_le_bytes());
        t9[12..16].copy_from_slice(&99u32.to_le_bytes());
        x2_invalid.extend_from_slice(&t9);
        seal_sdt_checksum(&mut x2_invalid);
        assert_eq!(
            parse_madt_bytes(&x2_invalid, 40),
            Err(AcpiError::InvalidApicAddress)
        );

        // Duplicate processor UID across distinct APIC IDs must fail closed.
        let mut dup_uid = build_valid_madt();
        dup_uid.extend_from_slice(&[0, 8, 0, 7, 1, 0, 0, 0]);
        seal_sdt_checksum(&mut dup_uid);
        assert_eq!(
            parse_madt_bytes(&dup_uid, 40),
            Err(AcpiError::DuplicateOrConflictingEntry)
        );

        // Contradictory Type 5 Local APIC Address Override entries must fail closed.
        let mut conflict_t5 = build_valid_madt();
        let mut ovr1 = [0u8; 12];
        ovr1[0] = 5;
        ovr1[1] = 12;
        ovr1[4..12].copy_from_slice(&0xFEE0_0000u64.to_le_bytes());
        let mut ovr2 = ovr1;
        ovr2[4..12].copy_from_slice(&0xFED0_0000u64.to_le_bytes());
        conflict_t5.extend_from_slice(&ovr1);
        conflict_t5.extend_from_slice(&ovr2);
        seal_sdt_checksum(&mut conflict_t5);
        assert_eq!(
            parse_madt_bytes(&conflict_t5, 40),
            Err(AcpiError::DuplicateOrConflictingEntry)
        );

        // Type 2 ISO with non-ISA bus or ISA source_irq >= 16 must fail closed.
        let mut bad_bus_iso = build_valid_madt();
        bad_bus_iso.extend_from_slice(&[2, 10, 1, 5, 5, 0, 0, 0, 5, 0]);
        seal_sdt_checksum(&mut bad_bus_iso);
        assert_eq!(
            parse_madt_bytes(&bad_bus_iso, 40),
            Err(AcpiError::MalformedMadtRecord)
        );

        let mut bad_irq_iso = build_valid_madt();
        bad_irq_iso.extend_from_slice(&[2, 10, 0, 16, 16, 0, 0, 0, 5, 0]);
        seal_sdt_checksum(&mut bad_irq_iso);
        assert_eq!(
            parse_madt_bytes(&bad_irq_iso, 40),
            Err(AcpiError::MalformedMadtRecord)
        );

        // Conflicting Type 4 NMI on same `(uid, lint_pin)` must fail closed.
        let mut conflict_nmi = build_valid_madt();
        conflict_nmi.extend_from_slice(&[4, 6, 0xFF, 0x0F, 0x00, 1]);
        seal_sdt_checksum(&mut conflict_nmi);
        assert_eq!(
            parse_madt_bytes(&conflict_nmi, 40),
            Err(AcpiError::DuplicateOrConflictingEntry)
        );

        // I/O APIC MMIO colliding with Local APIC MMIO page must fail closed.
        let mut lapic_collision = Vec::from([0u8; 44]);
        lapic_collision[0..4].copy_from_slice(b"APIC");
        lapic_collision[36..40].copy_from_slice(&0xFEE0_0000u32.to_le_bytes());
        let mut io = [0u8; 12];
        io[0] = 1;
        io[1] = 12;
        io[4..8].copy_from_slice(&0xFEE0_0000u32.to_le_bytes());
        lapic_collision.extend_from_slice(&io);
        seal_sdt_checksum(&mut lapic_collision);
        assert_eq!(
            parse_madt_bytes(&lapic_collision, 40),
            Err(AcpiError::DuplicateOrConflictingEntry)
        );

        // MMIO aperture validation rejects Usable/AcpiReclaimable/KernelImage RAM and accepts
        // Reserved or unmapped MMIO holes.
        let canonical = [
            CanonicalRegion {
                frames: FrameRange::new(
                    PhysicalFrame::from_number(0x100),
                    PhysicalFrame::from_number(0x200),
                )
                .unwrap(),
                kind: OwnershipKind::Usable,
            },
            CanonicalRegion {
                frames: FrameRange::new(
                    PhysicalFrame::from_number(0xFEC00),
                    PhysicalFrame::from_number(0xFEC01),
                )
                .unwrap(),
                kind: OwnershipKind::Reserved,
            },
        ];
        assert_eq!(
            validate_mmio_aperture_non_ram(0x0010_0000, 40, &canonical),
            Err(AcpiError::InvalidApicAddress)
        );
        assert_eq!(
            validate_mmio_aperture_non_ram(0xFEC0_0000, 40, &canonical),
            Ok(())
        );
        assert_eq!(
            validate_mmio_aperture_non_ram(0xFEE0_0000, 40, &canonical),
            Ok(())
        );
    }
}
