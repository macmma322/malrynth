//! A deliberately minimal ELF64 program-header loader.
//!
//! This parses only what is required to load a static, non-relocatable `ET_EXEC` x86-64
//! image: the header, and the `PT_LOAD` program headers, including physical load addresses
//! (`p_paddr`) and segment permissions (`p_flags`) for M1B W^X enforcement.

/// Errors that can arise while parsing or loading an ELF image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElfError {
    /// The file is shorter than the structure being read.
    Truncated,
    /// The `\x7fELF` magic is absent.
    BadMagic,
    /// Not a 64-bit little-endian ELF.
    NotElf64Le,
    /// Not `ET_EXEC`; Malrynth's kernel is a static non-relocatable executable.
    NotExecutable,
    /// Not `EM_X86_64`.
    WrongArchitecture,
    /// A required ELF version or header size is not supported.
    InvalidHeader,
    /// The program-header entry size is not the ELF64 size.
    InvalidProgramHeaderSize,
    /// A segment contains flags outside the ELF R/W/X permission bits.
    InvalidFlags,
    /// A `PT_LOAD` segment declares `p_filesz > p_memsz` or overflows address arithmetic.
    BadSegmentSize,
    /// The image contains no loadable segments.
    NoLoadableSegments,
    /// A `PT_LOAD` segment requested simultaneous write and execute permissions (W^X violation).
    WritableExecutableSegment,
    /// Virtual and physical addresses do not share the same 4 KiB intra-page offset.
    MisalignedSegmentOffset,
    /// A loadable segment has an invalid `p_align` value or address congruence.
    InvalidAlignment,
    /// Two segments share a 4 KiB physical or virtual page with incompatible permissions.
    ConflictingSegmentPage,
    /// Two loadable segments overlap in physical or virtual byte ranges.
    OverlappingSegments,
    /// The ELF entry virtual address is not covered by any `PT_LOAD` segment.
    EntryNotMapped,
}

const EI_NIDENT: usize = 16;
const ELF_MAGIC: [u8; 4] = [0x7F, b'E', b'L', b'F'];
const ELFCLASS64: u8 = 2;
const ELFDATA2LSB: u8 = 1;
const ET_EXEC: u16 = 2;
const EM_X86_64: u16 = 62;
const PT_LOAD: u32 = 1;
const PF_X: u32 = 1;
const PF_W: u32 = 2;
const PF_R: u32 = 4;
const ELF64_HEADER_SIZE: u16 = 64;
const ELF64_PROGRAM_HEADER_SIZE: u16 = 56;
/// Upper bound on the file read before parsing begins.
pub const MAX_KERNEL_FILE_SIZE: usize = 16 * 1024 * 1024;

/// One loadable segment, already resolved into a copy plan.
#[derive(Debug, Clone, Copy)]
pub struct LoadSegment {
    /// Virtual address (`p_vaddr`).
    pub vaddr: u64,
    /// Physical placement address (`p_paddr`).
    pub paddr: u64,
    /// Offset of the segment's bytes within the file.
    pub file_offset: u64,
    /// Number of bytes present in the file.
    pub file_size: u64,
    /// Size of the segment in memory; bytes beyond `file_size` must be zeroed.
    pub mem_size: u64,
    /// ELF `p_flags` (`PF_R`, `PF_W`, `PF_X`).
    pub flags: u32,
}

/// A parsed ELF64 image.
pub struct ElfImage<'a> {
    data: &'a [u8],
    /// The image entry point virtual address.
    pub entry: u64,
    phoff: u64,
    phentsize: u16,
    phnum: u16,
}

impl<'a> ElfImage<'a> {
    /// Parses and validates the ELF header of `data`.
    pub fn parse(data: &'a [u8]) -> Result<Self, ElfError> {
        if data.len() > MAX_KERNEL_FILE_SIZE {
            return Err(ElfError::InvalidHeader);
        }
        if data.len() < ELF64_HEADER_SIZE as usize {
            return Err(ElfError::Truncated);
        }
        if data[0..4] != ELF_MAGIC {
            return Err(ElfError::BadMagic);
        }
        if data[4] != ELFCLASS64 || data[5] != ELFDATA2LSB || data[6] != 1 {
            return Err(ElfError::NotElf64Le);
        }
        if read_u16(data, 52)? != ELF64_HEADER_SIZE || read_u32(data, 20)? != 1 {
            return Err(ElfError::InvalidHeader);
        }
        if read_u16(data, EI_NIDENT)? != ET_EXEC {
            return Err(ElfError::NotExecutable);
        }
        if read_u16(data, EI_NIDENT + 2)? != EM_X86_64 {
            return Err(ElfError::WrongArchitecture);
        }

        let phentsize = read_u16(data, 54)?;
        if phentsize != ELF64_PROGRAM_HEADER_SIZE {
            return Err(ElfError::InvalidProgramHeaderSize);
        }
        let phnum = read_u16(data, 56)?;
        if phnum == u16::MAX {
            return Err(ElfError::InvalidHeader);
        }
        let phoff = read_u64(data, 32)?;
        let ph_bytes = u64::from(phentsize)
            .checked_mul(u64::from(phnum))
            .ok_or(ElfError::Truncated)?;
        let ph_end = phoff.checked_add(ph_bytes).ok_or(ElfError::Truncated)?;
        if ph_end > data.len() as u64 {
            return Err(ElfError::Truncated);
        }

        Ok(Self {
            data,
            entry: read_u64(data, 24)?,
            phoff,
            phentsize,
            phnum,
        })
    }

    /// Returns the loadable segments, in file order, enforcing W^X on every `PT_LOAD`.
    pub fn load_segments(&self, out: &mut [LoadSegment]) -> Result<usize, ElfError> {
        let mut count = 0usize;

        for index in 0..u64::from(self.phnum) {
            let offset = index
                .checked_mul(u64::from(self.phentsize))
                .ok_or(ElfError::Truncated)?;
            let base_u64 = self.phoff.checked_add(offset).ok_or(ElfError::Truncated)?;
            let base = usize::try_from(base_u64).map_err(|_| ElfError::Truncated)?;
            base.checked_add(ELF64_PROGRAM_HEADER_SIZE as usize)
                .ok_or(ElfError::Truncated)?;

            if read_u32(self.data, base)? != PT_LOAD {
                continue;
            }

            let flags = read_u32(self.data, base + 4)?;
            let file_offset = read_u64(self.data, base + 8)?;
            let vaddr = read_u64(self.data, base + 16)?;
            let paddr = read_u64(self.data, base + 24)?;
            let file_size = read_u64(self.data, base + 32)?;
            let mem_size = read_u64(self.data, base + 40)?;
            let alignment = read_u64(self.data, base + 48)?;

            if (flags & !(PF_R | PF_W | PF_X)) != 0 {
                return Err(ElfError::InvalidFlags);
            }
            if (flags & PF_W) != 0 && (flags & PF_X) != 0 {
                return Err(ElfError::WritableExecutableSegment);
            }
            if mem_size == 0 {
                return Err(ElfError::BadSegmentSize);
            }
            if (vaddr & 0xFFF) != (paddr & 0xFFF) {
                return Err(ElfError::MisalignedSegmentOffset);
            }
            if file_size > mem_size {
                return Err(ElfError::BadSegmentSize);
            }
            if alignment != 0
                && (!alignment.is_power_of_two() || (vaddr ^ paddr) & (alignment - 1) != 0)
            {
                return Err(ElfError::InvalidAlignment);
            }
            if vaddr.checked_add(mem_size).is_none() || paddr.checked_add(mem_size).is_none() {
                return Err(ElfError::BadSegmentSize);
            }
            let end = file_offset
                .checked_add(file_size)
                .ok_or(ElfError::BadSegmentSize)?;
            if end > self.data.len() as u64 {
                return Err(ElfError::Truncated);
            }
            if count >= out.len() {
                return Err(ElfError::BadSegmentSize);
            }

            let perm_key = flags & (PF_R | PF_W | PF_X);
            if mem_size > 0 {
                let p_first = paddr & !0xFFF;
                let p_last = (paddr + mem_size - 1) & !0xFFF;
                let v_first = vaddr & !0xFFF;
                let v_last = (vaddr + mem_size - 1) & !0xFFF;
                for prev in &out[..count] {
                    if prev.mem_size == 0 {
                        continue;
                    }
                    let prev_perm = prev.flags & (PF_R | PF_W | PF_X);
                    let prev_p_first = prev.paddr & !0xFFF;
                    let prev_p_last = (prev.paddr + prev.mem_size - 1) & !0xFFF;
                    let prev_p_end = prev
                        .paddr
                        .checked_add(prev.mem_size)
                        .ok_or(ElfError::BadSegmentSize)?;
                    let prev_v_end = prev
                        .vaddr
                        .checked_add(prev.mem_size)
                        .ok_or(ElfError::BadSegmentSize)?;
                    let p_end = paddr
                        .checked_add(mem_size)
                        .ok_or(ElfError::BadSegmentSize)?;
                    let v_end = vaddr
                        .checked_add(mem_size)
                        .ok_or(ElfError::BadSegmentSize)?;
                    if paddr < prev_p_end && prev.paddr < p_end {
                        return Err(ElfError::OverlappingSegments);
                    }
                    if vaddr < prev_v_end && prev.vaddr < v_end {
                        return Err(ElfError::OverlappingSegments);
                    }
                    if p_first <= prev_p_last && prev_p_first <= p_last && perm_key != prev_perm {
                        return Err(ElfError::ConflictingSegmentPage);
                    }
                    let prev_v_first = prev.vaddr & !0xFFF;
                    let prev_v_last = (prev.vaddr + prev.mem_size - 1) & !0xFFF;
                    if v_first <= prev_v_last && prev_v_first <= v_last && perm_key != prev_perm {
                        return Err(ElfError::ConflictingSegmentPage);
                    }
                }
            }

            out[count] = LoadSegment {
                vaddr,
                paddr,
                file_offset,
                file_size,
                mem_size,
                flags,
            };
            count += 1;
        }

        if count == 0 {
            return Err(ElfError::NoLoadableSegments);
        }
        Ok(count)
    }

    /// Returns the bytes of a segment as they appear in the file.
    pub fn segment_bytes(&self, segment: &LoadSegment) -> Result<&'a [u8], ElfError> {
        let start = segment.file_offset as usize;
        let size = usize::try_from(segment.file_size).map_err(|_| ElfError::Truncated)?;
        let end = start.checked_add(size).ok_or(ElfError::Truncated)?;
        self.data.get(start..end).ok_or(ElfError::Truncated)
    }
}

/// Computes the inclusive physical address span covered by `segments` (`p_paddr`).
#[must_use = "the physical image extent must be checked before placement"]
pub fn image_phys_extent(segments: &[LoadSegment]) -> Result<(u64, u64), ElfError> {
    let mut low = u64::MAX;
    let mut high = 0u64;
    for segment in segments {
        low = low.min(segment.paddr);
        high = high.max(
            segment
                .paddr
                .checked_add(segment.mem_size)
                .ok_or(ElfError::BadSegmentSize)?,
        );
    }
    if low == u64::MAX || high <= low {
        return Err(ElfError::BadSegmentSize);
    }
    Ok((low, high))
}

/// Translates the ELF virtual entry point into its placed physical address inside an
/// executable (`PF_X`) `PT_LOAD` segment.
pub fn entry_phys_address(segments: &[LoadSegment], entry_vaddr: u64) -> Result<u64, ElfError> {
    for segment in segments {
        if (segment.flags & PF_X) != 0
            && entry_vaddr >= segment.vaddr
            && segment
                .vaddr
                .checked_add(segment.file_size)
                .is_some_and(|end| entry_vaddr < end)
        {
            return segment
                .paddr
                .checked_add(entry_vaddr - segment.vaddr)
                .ok_or(ElfError::BadSegmentSize);
        }
    }
    Err(ElfError::EntryNotMapped)
}

fn read_u16(data: &[u8], offset: usize) -> Result<u16, ElfError> {
    let end = offset.checked_add(2).ok_or(ElfError::Truncated)?;
    let bytes = data.get(offset..end).ok_or(ElfError::Truncated)?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn read_u32(data: &[u8], offset: usize) -> Result<u32, ElfError> {
    let end = offset.checked_add(4).ok_or(ElfError::Truncated)?;
    let b = data.get(offset..end).ok_or(ElfError::Truncated)?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_u64(data: &[u8], offset: usize) -> Result<u64, ElfError> {
    let end = offset.checked_add(8).ok_or(ElfError::Truncated)?;
    let b = data.get(offset..end).ok_or(ElfError::Truncated)?;
    Ok(u64::from_le_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put_u16(data: &mut [u8], offset: usize, value: u16) {
        data[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn put_u32(data: &mut [u8], offset: usize, value: u32) {
        data[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put_u64(data: &mut [u8], offset: usize, value: u64) {
        data[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn image() -> [u8; 192] {
        let mut data = [0u8; 192];
        data[0..4].copy_from_slice(&ELF_MAGIC);
        data[4] = ELFCLASS64;
        data[5] = ELFDATA2LSB;
        data[6] = 1;
        put_u16(&mut data, 16, ET_EXEC);
        put_u16(&mut data, 18, EM_X86_64);
        put_u32(&mut data, 20, 1);
        put_u64(&mut data, 24, 0x1000);
        put_u64(&mut data, 32, 64);
        put_u16(&mut data, 52, ELF64_HEADER_SIZE);
        put_u16(&mut data, 54, ELF64_PROGRAM_HEADER_SIZE);
        put_u16(&mut data, 56, 1);
        put_u32(&mut data, 64, PT_LOAD);
        put_u32(&mut data, 68, PF_R | PF_X);
        put_u64(&mut data, 72, 184);
        put_u64(&mut data, 80, 0x1000);
        put_u64(&mut data, 88, 0x1000);
        put_u64(&mut data, 96, 8);
        put_u64(&mut data, 104, 8);
        put_u64(&mut data, 112, 0x1000);
        data[184..192].copy_from_slice(b"MALRYNTH");
        data
    }

    #[test]
    fn rejects_wrong_program_header_size() {
        let mut data = image();
        put_u16(&mut data, 54, 55);
        assert!(matches!(
            ElfImage::parse(&data),
            Err(ElfError::InvalidProgramHeaderSize)
        ));
    }

    #[test]
    fn rejects_invalid_flags() {
        let mut data = image();
        put_u32(&mut data, 68, 8);
        let image = ElfImage::parse(&data).unwrap();
        let mut segments = [LoadSegment {
            vaddr: 0,
            paddr: 0,
            file_offset: 0,
            file_size: 0,
            mem_size: 0,
            flags: 0,
        }; 2];
        assert_eq!(
            image.load_segments(&mut segments),
            Err(ElfError::InvalidFlags)
        );
    }

    #[test]
    fn rejects_overlapping_segments_even_when_permissions_match() {
        let mut data = image();
        put_u16(&mut data, 56, 2);
        put_u32(&mut data, 120, PT_LOAD);
        put_u32(&mut data, 124, PF_R | PF_X);
        put_u64(&mut data, 128, 176);
        put_u64(&mut data, 136, 0x1004);
        put_u64(&mut data, 144, 0x1004);
        put_u64(&mut data, 152, 8);
        put_u64(&mut data, 160, 8);
        put_u64(&mut data, 168, 0x1000);
        let image = ElfImage::parse(&data).unwrap();
        let mut segments = [LoadSegment {
            vaddr: 0,
            paddr: 0,
            file_offset: 0,
            file_size: 0,
            mem_size: 0,
            flags: 0,
        }; 2];
        assert_eq!(
            image.load_segments(&mut segments),
            Err(ElfError::OverlappingSegments)
        );
    }

    #[test]
    fn entry_must_be_backed_by_file_bytes() {
        let mut data = image();
        put_u64(&mut data, 24, 0x1006);
        put_u64(&mut data, 96, 4);
        let image = ElfImage::parse(&data).unwrap();
        let mut segments = [LoadSegment {
            vaddr: 0,
            paddr: 0,
            file_offset: 0,
            file_size: 0,
            mem_size: 0,
            flags: 0,
        }; 1];
        let count = image.load_segments(&mut segments).unwrap();
        assert_eq!(
            entry_phys_address(&segments[..count], image.entry),
            Err(ElfError::EntryNotMapped)
        );
    }

    #[test]
    fn rejects_zero_sized_pt_load_segment() {
        let mut data = image();
        put_u64(&mut data, 96, 0);
        put_u64(&mut data, 104, 0);
        let image = ElfImage::parse(&data).unwrap();
        let mut segments = [LoadSegment {
            vaddr: 0,
            paddr: 0,
            file_offset: 0,
            file_size: 0,
            mem_size: 0,
            flags: 0,
        }; 1];
        assert_eq!(
            image.load_segments(&mut segments),
            Err(ElfError::BadSegmentSize)
        );
    }
}
