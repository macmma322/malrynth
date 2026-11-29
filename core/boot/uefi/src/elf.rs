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
    /// A `PT_LOAD` segment declares `p_filesz > p_memsz` or overflows address arithmetic.
    BadSegmentSize,
    /// The image contains no loadable segments.
    NoLoadableSegments,
    /// A `PT_LOAD` segment requested simultaneous write and execute permissions (W^X violation).
    WritableExecutableSegment,
    /// Virtual and physical addresses do not share the same 4 KiB intra-page offset.
    MisalignedSegmentOffset,
    /// Two segments share a 4 KiB physical or virtual page with incompatible permissions.
    ConflictingSegmentPage,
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
        if data.len() < 64 {
            return Err(ElfError::Truncated);
        }
        if data[0..4] != ELF_MAGIC {
            return Err(ElfError::BadMagic);
        }
        if data[4] != ELFCLASS64 || data[5] != ELFDATA2LSB {
            return Err(ElfError::NotElf64Le);
        }
        if read_u16(data, EI_NIDENT)? != ET_EXEC {
            return Err(ElfError::NotExecutable);
        }
        if read_u16(data, EI_NIDENT + 2)? != EM_X86_64 {
            return Err(ElfError::WrongArchitecture);
        }

        Ok(Self {
            data,
            entry: read_u64(data, 24)?,
            phoff: read_u64(data, 32)?,
            phentsize: read_u16(data, 54)?,
            phnum: read_u16(data, 56)?,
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
            base.checked_add(48).ok_or(ElfError::Truncated)?;

            if read_u32(self.data, base)? != PT_LOAD {
                continue;
            }

            let flags = read_u32(self.data, base + 4)?;
            let file_offset = read_u64(self.data, base + 8)?;
            let vaddr = read_u64(self.data, base + 16)?;
            let paddr = read_u64(self.data, base + 24)?;
            let file_size = read_u64(self.data, base + 32)?;
            let mem_size = read_u64(self.data, base + 40)?;

            if (flags & PF_W) != 0 && (flags & PF_X) != 0 {
                return Err(ElfError::WritableExecutableSegment);
            }
            if mem_size > 0 && (vaddr & 0xFFF) != (paddr & 0xFFF) {
                return Err(ElfError::MisalignedSegmentOffset);
            }
            if file_size > mem_size {
                return Err(ElfError::BadSegmentSize);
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

            let perm_key = flags & (PF_W | PF_X);
            if mem_size > 0 {
                let p_first = paddr & !0xFFF;
                let p_last = (paddr + mem_size - 1) & !0xFFF;
                let v_first = vaddr & !0xFFF;
                let v_last = (vaddr + mem_size - 1) & !0xFFF;
                for prev in &out[..count] {
                    if prev.mem_size == 0 {
                        continue;
                    }
                    let prev_perm = prev.flags & (PF_W | PF_X);
                    let prev_p_first = prev.paddr & !0xFFF;
                    let prev_p_last = (prev.paddr + prev.mem_size - 1) & !0xFFF;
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
    pub fn segment_bytes(&self, segment: &LoadSegment) -> &'a [u8] {
        let start = segment.file_offset as usize;
        let end = start + segment.file_size as usize;
        &self.data[start..end]
    }
}

/// Computes the inclusive physical address span covered by `segments` (`p_paddr`).
#[must_use]
pub fn image_phys_extent(segments: &[LoadSegment]) -> (u64, u64) {
    let mut low = u64::MAX;
    let mut high = 0u64;
    for segment in segments {
        low = low.min(segment.paddr);
        high = high.max(segment.paddr + segment.mem_size);
    }
    (low, high)
}

/// Translates the ELF virtual entry point into its placed physical address inside an
/// executable (`PF_X`) `PT_LOAD` segment.
pub fn entry_phys_address(segments: &[LoadSegment], entry_vaddr: u64) -> Result<u64, ElfError> {
    for segment in segments {
        if (segment.flags & PF_X) != 0
            && entry_vaddr >= segment.vaddr
            && segment
                .vaddr
                .checked_add(segment.mem_size)
                .is_some_and(|end| entry_vaddr < end)
        {
            return Ok(segment.paddr + (entry_vaddr - segment.vaddr));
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
