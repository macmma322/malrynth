//! Isolated host-side fuzzing harness and deterministic mutation engine for `malboot::elf`.
//!
//! This crate exercises `malboot::elf::ElfImage::parse`, `ElfImage::load_segments`,
//! `ElfImage::segment_bytes`, `image_phys_extent`, `entry_phys_address`, and loader memory-map
//! splitting (`malboot::normalise_memory_regions`) entirely inside safe host Rust.
//!
//! Security boundary invariants enforced on every fuzz input:
//! - `#![forbid(unsafe_code)]`: fuzz-supplied `p_paddr` and `p_vaddr` values are **never** cast to
//!   or dereferenced as host pointers; segment payload copies target a bounded `64 KiB` host mock
//!   buffer.
//! - Whenever `malboot::elf` accepts an input (`FuzzOutcome::AcceptedLoadPlan`), every loader and
//!   M1B W^X invariant is independently re-verified via assertions so any logic regression traps
//!   immediately.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::cell::RefCell;
use std::fs;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use malboot::elf::{
    ElfError, ElfImage, LoadSegment, MAX_KERNEL_FILE_SIZE, entry_phys_address, image_phys_extent,
};
use malboot::{RawMemoryRegion, normalise_memory_regions};
use malrynth_abi::{
    KERNEL_PHYS_BASE, KERNEL_VIRT_BASE, MAX_KERNEL_SEGMENTS, MemoryKind, MemoryRegion,
    SEG_FLAG_EXEC, SEG_FLAG_READ, SEG_FLAG_WRITE,
};

/// Size of the bounded host RAM buffer (`64 KiB`) used to simulate segment loading and `.bss`
/// zeroing without ever trusting fuzz-controlled physical addresses.
pub const MOCK_RAM_BYTES: usize = 64 * 1024;

/// Default deterministic 64-bit campaign seed (`"MALRYNTH"` in big-endian ASCII).
pub const DEFAULT_SEED: u64 = 0x4D41_4C52_594E_5448;

const ELF_MAGIC: [u8; 4] = [0x7F, b'E', b'L', b'F'];
const ELFCLASS64: u8 = 2;
const ELFDATA2LSB: u8 = 1;
const ET_EXEC: u16 = 2;
const ET_DYN: u16 = 3;
const EM_X86_64: u16 = 62;
const EM_AARCH64: u16 = 183;
const PT_NULL: u32 = 0;
const PT_LOAD: u32 = 1;
const PT_NOTE: u32 = 4;
const ELF64_EHDR_SIZE: u16 = 64;
const ELF64_PHDR_SIZE: u16 = 56;
const PAGE_MASK: u64 = 0xFFF;

const INTERESTING_U16: [u16; 12] = [
    0,
    1,
    2,
    3,
    55,
    56,
    57,
    62,
    63,
    64,
    MAX_KERNEL_SEGMENTS as u16,
    u16::MAX,
];

const INTERESTING_U32: [u32; 12] = [
    0,
    1,
    2,
    3,
    4,
    5,
    6,
    7,
    8,
    0x8000_0000,
    0xFFFF_FFF8,
    u32::MAX,
];

const INTERESTING_U64: [u64; 18] = [
    0,
    1,
    2,
    3,
    7,
    8,
    63,
    64,
    4095,
    4096,
    4097,
    0x10_000,
    KERNEL_PHYS_BASE,
    0xFFFF_FFFF,
    0x1_0000_0000,
    KERNEL_VIRT_BASE,
    u64::MAX - 4095,
    u64::MAX,
];

thread_local! {
    static THREAD_MOCK_RAM: RefCell<Vec<u8>> = RefCell::new(vec![0u8; MOCK_RAM_BYTES]);
}

/// Exhaustive classification of one ELF64 fuzz evaluation across header parsing, segment plan
/// validation, extent calculation, entry-point resolution, and mock segment loading.
#[repr(usize)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FuzzOutcome {
    /// Missing `\x7fELF` magic.
    BadMagic = 0,
    /// Not 64-bit little-endian ELF v1.
    NotElf64Le = 1,
    /// Not `ET_EXEC`.
    NotExecutable = 2,
    /// Not `EM_X86_64`.
    WrongArchitecture = 3,
    /// Unsupported header version/size, `phnum == 0xFFFF`, or oversized image.
    InvalidHeader = 4,
    /// `e_phentsize != 56`.
    InvalidProgramHeaderSize = 5,
    /// File shorter than header, program-header table, or segment payload.
    Truncated = 6,
    /// Segment `p_flags` contains bits outside `PF_R | PF_W | PF_X`.
    InvalidFlags = 7,
    /// Segment violates W^X (`PF_W | PF_X`).
    WritableExecutableSegment = 8,
    /// `(p_vaddr & 0xFFF) != (p_paddr & 0xFFF)`.
    MisalignedSegmentOffset = 9,
    /// Non-power-of-two `p_align` or misaligned `(vaddr ^ paddr) & (p_align - 1)`.
    InvalidAlignment = 10,
    /// Zero `p_memsz`, `p_filesz > p_memsz`, arithmetic overflow, or `> MAX_KERNEL_SEGMENTS`.
    BadSegmentSize = 11,
    /// Physical or virtual byte-range overlap between `PT_LOAD` segments.
    OverlappingSegments = 12,
    /// Shared 4 KiB physical or virtual page with incompatible permissions.
    ConflictingSegmentPage = 13,
    /// Zero `PT_LOAD` segments present.
    NoLoadableSegments = 14,
    /// Entry point outside file-backed bytes of any executable `PT_LOAD` segment.
    EntryNotMapped = 15,
    /// Validated ELF64 load plan satisfying every postcondition.
    AcceptedLoadPlan = 16,
}

impl FuzzOutcome {
    /// Total number of distinct outcomes tracked by [`CampaignStats`].
    pub const COUNT: usize = 17;

    /// Ordered list of all outcomes for deterministic reporting.
    pub const ALL: [Self; Self::COUNT] = [
        Self::BadMagic,
        Self::NotElf64Le,
        Self::NotExecutable,
        Self::WrongArchitecture,
        Self::InvalidHeader,
        Self::InvalidProgramHeaderSize,
        Self::Truncated,
        Self::InvalidFlags,
        Self::WritableExecutableSegment,
        Self::MisalignedSegmentOffset,
        Self::InvalidAlignment,
        Self::BadSegmentSize,
        Self::OverlappingSegments,
        Self::ConflictingSegmentPage,
        Self::NoLoadableSegments,
        Self::EntryNotMapped,
        Self::AcceptedLoadPlan,
    ];

    /// Stable identifier used in CLI reports and JSON summaries.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::BadMagic => "BadMagic",
            Self::NotElf64Le => "NotElf64Le",
            Self::NotExecutable => "NotExecutable",
            Self::WrongArchitecture => "WrongArchitecture",
            Self::InvalidHeader => "InvalidHeader",
            Self::InvalidProgramHeaderSize => "InvalidProgramHeaderSize",
            Self::Truncated => "Truncated",
            Self::InvalidFlags => "InvalidFlags",
            Self::WritableExecutableSegment => "WritableExecutableSegment",
            Self::MisalignedSegmentOffset => "MisalignedSegmentOffset",
            Self::InvalidAlignment => "InvalidAlignment",
            Self::BadSegmentSize => "BadSegmentSize",
            Self::OverlappingSegments => "OverlappingSegments",
            Self::ConflictingSegmentPage => "ConflictingSegmentPage",
            Self::NoLoadableSegments => "NoLoadableSegments",
            Self::EntryNotMapped => "EntryNotMapped",
            Self::AcceptedLoadPlan => "AcceptedLoadPlan",
        }
    }
}

impl From<ElfError> for FuzzOutcome {
    fn from(error: ElfError) -> Self {
        match error {
            ElfError::BadMagic => Self::BadMagic,
            ElfError::NotElf64Le => Self::NotElf64Le,
            ElfError::NotExecutable => Self::NotExecutable,
            ElfError::WrongArchitecture => Self::WrongArchitecture,
            ElfError::InvalidHeader => Self::InvalidHeader,
            ElfError::InvalidProgramHeaderSize => Self::InvalidProgramHeaderSize,
            ElfError::Truncated => Self::Truncated,
            ElfError::InvalidFlags => Self::InvalidFlags,
            ElfError::WritableExecutableSegment => Self::WritableExecutableSegment,
            ElfError::MisalignedSegmentOffset => Self::MisalignedSegmentOffset,
            ElfError::InvalidAlignment => Self::InvalidAlignment,
            ElfError::BadSegmentSize => Self::BadSegmentSize,
            ElfError::OverlappingSegments => Self::OverlappingSegments,
            ElfError::ConflictingSegmentPage => Self::ConflictingSegmentPage,
            ElfError::NoLoadableSegments => Self::NoLoadableSegments,
            ElfError::EntryNotMapped => Self::EntryNotMapped,
        }
    }
}

/// Named structured seed input for corpus generation and regression testing.
#[derive(Debug, Clone)]
pub struct SeedCase {
    /// Deterministic filename stem (`<nn>_<slug>.elf`).
    pub name: &'static str,
    /// Expected outcome when evaluated without mutation.
    pub expected: FuzzOutcome,
    /// Raw ELF64 seed bytes (`< 512` bytes).
    pub bytes: Vec<u8>,
}

/// Aggregated execution statistics from a deterministic fuzzing campaign.
#[derive(Debug, Clone)]
pub struct CampaignStats {
    /// Starting PRNG seed.
    pub seed: u64,
    /// Total inputs evaluated.
    pub iterations: u64,
    /// Number of initial corpus inputs loaded/built.
    pub seed_corpus_count: usize,
    /// Wall-clock duration of the campaign.
    pub elapsed: Duration,
    /// Exact per-outcome hit counts indexed by `FuzzOutcome as usize`.
    pub counts: [u64; FuzzOutcome::COUNT],
    /// Highest `PT_LOAD` segment count accepted during the run.
    pub max_accepted_segments: usize,
    /// Number of oversized (`> MAX_KERNEL_FILE_SIZE`) boundary probes executed.
    pub oversized_probes: u64,
    /// Accepted plans whose entire `[low_phys, high_phys)` span fit inside the 64 KiB mock RAM.
    pub full_span_mock_loads: u64,
    /// Accepted plans whose physical span exceeded 64 KiB and used bounded window copies.
    pub windowed_mock_loads: u64,
}

impl CampaignStats {
    /// Creates an empty statistics accumulator for `seed`.
    #[must_use]
    pub const fn new(seed: u64, seed_corpus_count: usize) -> Self {
        Self {
            seed,
            iterations: 0,
            seed_corpus_count,
            elapsed: Duration::ZERO,
            counts: [0; FuzzOutcome::COUNT],
            max_accepted_segments: 0,
            oversized_probes: 0,
            full_span_mock_loads: 0,
            windowed_mock_loads: 0,
        }
    }

    /// Returns the hit count for `outcome`.
    #[must_use]
    pub const fn count(&self, outcome: FuzzOutcome) -> u64 {
        self.counts[outcome as usize]
    }

    /// Returns `true` if every [`FuzzOutcome`] variant was hit at least once.
    #[must_use]
    pub fn all_outcomes_covered(&self) -> bool {
        self.counts.iter().all(|&c| c > 0)
    }
}

/// `libFuzzer`-compatible single-input entrypoint (`fn(&[u8])`).
///
/// Ready to plug directly into `libfuzzer_sys::fuzz_target!(|data: &[u8]| { ... })` whenever
/// nightly `rustc` and `clang` are admitted via `manifests/capabilities.toml`.
pub fn fuzz_target_one_input(data: &[u8]) {
    THREAD_MOCK_RAM.with(|cell| {
        let mut mock_ram = cell.borrow_mut();
        let _ = evaluate_elf_input(data, &mut mock_ram);
    });
}

/// Evaluates `data` against `malboot::elf`, simulates bounded host loading into `mock_ram`, and
/// asserts every security postcondition whenever `Ok(...)` is returned.
pub fn evaluate_elf_input(data: &[u8], mock_ram: &mut [u8]) -> FuzzOutcome {
    let mut span_fit = false;
    let mut seg_count = 0usize;
    evaluate_elf_input_detailed(data, mock_ram, &mut seg_count, &mut span_fit)
}

fn evaluate_elf_input_detailed(
    data: &[u8],
    mock_ram: &mut [u8],
    accepted_seg_count: &mut usize,
    full_span_fit: &mut bool,
) -> FuzzOutcome {
    let image = match ElfImage::parse(data) {
        Ok(img) => img,
        Err(err) => return FuzzOutcome::from(err),
    };

    assert!(
        data.len() >= usize::from(ELF64_EHDR_SIZE) && data.len() <= MAX_KERNEL_FILE_SIZE,
        "ElfImage::parse accepted out-of-bounds buffer length {}",
        data.len()
    );
    assert_eq!(&data[0..4], &ELF_MAGIC, "accepted ELF missing magic");

    let empty_seg = LoadSegment {
        vaddr: 0,
        paddr: 0,
        file_offset: 0,
        file_size: 0,
        mem_size: 0,
        flags: 0,
    };
    let mut segments = [empty_seg; MAX_KERNEL_SEGMENTS];
    let count = match image.load_segments(&mut segments) {
        Ok(n) => n,
        Err(err) => return FuzzOutcome::from(err),
    };

    assert!(
        (1..=MAX_KERNEL_SEGMENTS).contains(&count),
        "load_segments returned invalid segment count {count}"
    );

    let active = &segments[..count];
    verify_segment_postconditions(&image, data, active);

    let (low_phys, high_phys) = image_phys_extent(active)
        .expect("non-empty validated segments must always yield a valid physical extent");
    assert!(
        low_phys < high_phys,
        "invalid physical extent [{low_phys:#x}, {high_phys:#x})"
    );
    for seg in active {
        let seg_end = seg
            .paddr
            .checked_add(seg.mem_size)
            .expect("validated segment paddr + mem_size overflowed");
        assert!(seg.paddr >= low_phys && seg_end <= high_phys);
    }

    let entry_phys = match entry_phys_address(active, image.entry) {
        Ok(addr) => addr,
        Err(err) => return FuzzOutcome::from(err),
    };

    verify_entry_postconditions(active, image.entry, entry_phys, low_phys, high_phys);
    *full_span_fit =
        simulate_bounded_host_load(&image, active, low_phys, high_phys, entry_phys, mock_ram);
    exercise_memory_region_normaliser(low_phys, high_phys);

    *accepted_seg_count = count;
    FuzzOutcome::AcceptedLoadPlan
}

fn verify_segment_postconditions(image: &ElfImage<'_>, data: &[u8], active: &[LoadSegment]) {
    let allowed_flags = SEG_FLAG_READ | SEG_FLAG_WRITE | SEG_FLAG_EXEC;
    for (idx, seg) in active.iter().enumerate() {
        assert_eq!(
            seg.flags & !allowed_flags,
            0,
            "segment {idx} carries unknown ELF flags {:#x}",
            seg.flags
        );
        assert!(
            !((seg.flags & SEG_FLAG_WRITE != 0) && (seg.flags & SEG_FLAG_EXEC != 0)),
            "segment {idx} violates W^X with flags {:#x}",
            seg.flags
        );
        assert!(seg.mem_size > 0, "segment {idx} has zero mem_size");
        assert!(
            seg.file_size <= seg.mem_size,
            "segment {idx} has file_size ({}) > mem_size ({})",
            seg.file_size,
            seg.mem_size
        );
        assert_eq!(
            seg.vaddr & PAGE_MASK,
            seg.paddr & PAGE_MASK,
            "segment {idx} violates 4 KiB intra-page congruence"
        );

        let v_end = seg
            .vaddr
            .checked_add(seg.mem_size)
            .expect("segment vaddr + mem_size overflowed");
        let p_end = seg
            .paddr
            .checked_add(seg.mem_size)
            .expect("segment paddr + mem_size overflowed");
        let f_end = seg
            .file_offset
            .checked_add(seg.file_size)
            .expect("segment file_offset + file_size overflowed");
        assert!(
            f_end <= data.len() as u64,
            "segment {idx} file range {f_end} exceeds ELF slice length {}",
            data.len()
        );

        let payload = image
            .segment_bytes(seg)
            .expect("validated LoadSegment must produce in-bounds segment_bytes");
        assert_eq!(payload.len() as u64, seg.file_size);

        let perm = seg.flags & allowed_flags;
        let p_first_page = seg.paddr & !PAGE_MASK;
        let p_last_page = (p_end - 1) & !PAGE_MASK;
        let v_first_page = seg.vaddr & !PAGE_MASK;
        let v_last_page = (v_end - 1) & !PAGE_MASK;

        for (prev_idx, prev) in active[..idx].iter().enumerate() {
            let prev_v_end = prev.vaddr + prev.mem_size;
            let prev_p_end = prev.paddr + prev.mem_size;
            assert!(
                !(seg.paddr < prev_p_end && prev.paddr < p_end),
                "segments {prev_idx} and {idx} overlap in physical address space"
            );
            assert!(
                !(seg.vaddr < prev_v_end && prev.vaddr < v_end),
                "segments {prev_idx} and {idx} overlap in virtual address space"
            );

            let prev_perm = prev.flags & allowed_flags;
            let prev_p_first = prev.paddr & !PAGE_MASK;
            let prev_p_last = (prev_p_end - 1) & !PAGE_MASK;
            if p_first_page <= prev_p_last && prev_p_first <= p_last_page {
                assert_eq!(
                    perm, prev_perm,
                    "segments {prev_idx} and {idx} share a physical 4 KiB page with conflicting permissions"
                );
            }

            let prev_v_first = prev.vaddr & !PAGE_MASK;
            let prev_v_last = (prev_v_end - 1) & !PAGE_MASK;
            if v_first_page <= prev_v_last && prev_v_first <= v_last_page {
                assert_eq!(
                    perm, prev_perm,
                    "segments {prev_idx} and {idx} share a virtual 4 KiB page with conflicting permissions"
                );
            }
        }
    }
}

fn verify_entry_postconditions(
    active: &[LoadSegment],
    entry_vaddr: u64,
    entry_phys: u64,
    low_phys: u64,
    high_phys: u64,
) {
    assert!(
        entry_phys >= low_phys && entry_phys < high_phys,
        "entry_phys {entry_phys:#x} outside image physical extent [{low_phys:#x}, {high_phys:#x})"
    );
    let mut matched = false;
    for seg in active {
        if (seg.flags & SEG_FLAG_EXEC) != 0
            && entry_vaddr >= seg.vaddr
            && seg
                .vaddr
                .checked_add(seg.file_size)
                .is_some_and(|file_end| entry_vaddr < file_end)
        {
            let expected_phys = seg
                .paddr
                .checked_add(entry_vaddr - seg.vaddr)
                .expect("entry_phys translation overflowed");
            assert_eq!(entry_phys, expected_phys);
            matched = true;
            break;
        }
    }
    assert!(
        matched,
        "entry_phys_address succeeded for {entry_vaddr:#x} without an executable file-backed segment"
    );
}

fn simulate_bounded_host_load(
    image: &ElfImage<'_>,
    active: &[LoadSegment],
    low_phys: u64,
    high_phys: u64,
    entry_phys: u64,
    mock_ram: &mut [u8],
) -> bool {
    if mock_ram.is_empty() {
        return false;
    }
    let span = high_phys - low_phys;
    if let Ok(span_usize) = usize::try_from(span)
        && span_usize <= mock_ram.len()
    {
        mock_ram[..span_usize].fill(0);
        for seg in active {
            let src = image
                .segment_bytes(seg)
                .expect("validated segment must have valid file slice");
            let rel_start = usize::try_from(seg.paddr - low_phys).expect("rel_start fits in usize");
            let file_len = src.len();
            let mem_len = usize::try_from(seg.mem_size).expect("mem_len fits in usize");
            mock_ram[rel_start..rel_start + file_len].copy_from_slice(src);
            assert!(
                mock_ram[rel_start + file_len..rel_start + mem_len]
                    .iter()
                    .all(|&b| b == 0),
                ".bss tail in mock_ram must remain zero-initialised"
            );
        }
        let entry_rel = usize::try_from(entry_phys - low_phys).expect("entry_rel fits in usize");
        assert!(entry_rel < span_usize);
        true
    } else {
        // Even when fuzz-chosen virtual/physical spans exceed 64 KiB, exercise bounded host copy
        // of every segment's file-backed bytes without ever allocating unbounded RAM.
        for seg in active {
            let src = image
                .segment_bytes(seg)
                .expect("validated segment must have valid file slice");
            let copy_len = src.len().min(mock_ram.len());
            mock_ram[..copy_len].copy_from_slice(&src[..copy_len]);
        }
        false
    }
}

fn exercise_memory_region_normaliser(low_phys: u64, high_phys: u64) {
    let synthetic_map = [
        RawMemoryRegion {
            start_phys: 0x1000,
            page_count: 256,
            kind: MemoryKind::Usable,
        },
        RawMemoryRegion {
            start_phys: KERNEL_PHYS_BASE,
            page_count: 512,
            kind: MemoryKind::BootInfo,
        },
    ];
    let empty_region = MemoryRegion {
        start_phys: 0,
        len: 0,
        kind: u32::from(MemoryKind::Reserved),
        _reserved: 0,
    };
    let mut out = [empty_region; 16];
    let (count, _usable) = normalise_memory_regions(synthetic_map, &mut out, low_phys, high_phys)
        .expect(
            "splitting synthetic 2-descriptor memory map around validated kernel span cannot fail",
        );
    assert!(count >= 2 && count <= out.len());
}

// ---------------------------------------------------------------------------
// Structured ELF64 Seed Corpus (< 512 bytes per seed, pure Rust construction)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct PhdrSpec {
    p_type: u32,
    p_flags: u32,
    p_offset: u64,
    p_vaddr: u64,
    p_paddr: u64,
    p_filesz: u64,
    p_memsz: u64,
    p_align: u64,
}

fn put_u16(buf: &mut [u8], offset: usize, val: u16) {
    buf[offset..offset + 2].copy_from_slice(&val.to_le_bytes());
}

fn put_u32(buf: &mut [u8], offset: usize, val: u32) {
    buf[offset..offset + 4].copy_from_slice(&val.to_le_bytes());
}

fn put_u64(buf: &mut [u8], offset: usize, val: u64) {
    buf[offset..offset + 8].copy_from_slice(&val.to_le_bytes());
}

fn build_elf(entry: u64, phdrs: &[PhdrSpec], payload: &[u8]) -> Vec<u8> {
    let phoff = usize::from(ELF64_EHDR_SIZE);
    let ph_bytes = phdrs.len() * usize::from(ELF64_PHDR_SIZE);
    let total = phoff + ph_bytes + payload.len();
    let mut buf = vec![0u8; total];
    buf[0..4].copy_from_slice(&ELF_MAGIC);
    buf[4] = ELFCLASS64;
    buf[5] = ELFDATA2LSB;
    buf[6] = 1;
    put_u16(&mut buf, 16, ET_EXEC);
    put_u16(&mut buf, 18, EM_X86_64);
    put_u32(&mut buf, 20, 1);
    put_u64(&mut buf, 24, entry);
    put_u64(&mut buf, 32, phoff as u64);
    put_u16(&mut buf, 52, ELF64_EHDR_SIZE);
    put_u16(&mut buf, 54, ELF64_PHDR_SIZE);
    put_u16(&mut buf, 56, phdrs.len() as u16);

    for (idx, ph) in phdrs.iter().enumerate() {
        let base = phoff + idx * usize::from(ELF64_PHDR_SIZE);
        put_u32(&mut buf, base, ph.p_type);
        put_u32(&mut buf, base + 4, ph.p_flags);
        put_u64(&mut buf, base + 8, ph.p_offset);
        put_u64(&mut buf, base + 16, ph.p_vaddr);
        put_u64(&mut buf, base + 24, ph.p_paddr);
        put_u64(&mut buf, base + 32, ph.p_filesz);
        put_u64(&mut buf, base + 40, ph.p_memsz);
        put_u64(&mut buf, base + 48, ph.p_align);
    }
    buf[phoff + ph_bytes..].copy_from_slice(payload);
    buf
}

/// Builds the 20 structured ELF64 seed cases (each strictly `< 512` bytes) spanning valid
/// single-segment, higher-half multi-segment, boundary-aligned, and every rejection class.
#[must_use]
pub fn build_seed_corpus() -> Vec<SeedCase> {
    let mut seeds = Vec::with_capacity(20);

    // 00: Valid minimal single-segment executable
    seeds.push(SeedCase {
        name: "00_valid_minimal_exec.elf",
        expected: FuzzOutcome::AcceptedLoadPlan,
        bytes: build_elf(
            0x1000,
            &[PhdrSpec {
                p_type: PT_LOAD,
                p_flags: SEG_FLAG_READ | SEG_FLAG_EXEC,
                p_offset: 120,
                p_vaddr: 0x1000,
                p_paddr: 0x1000,
                p_filesz: 16,
                p_memsz: 16,
                p_align: 0x1000,
            }],
            b"MALRYNTH_TEXT_00",
        ),
    });

    // 01: Realistic higher-half 3-segment kernel layout (.text RX, .rodata R, .data/.bss RW)
    seeds.push(SeedCase {
        name: "01_valid_higher_half_3seg.elf",
        expected: FuzzOutcome::AcceptedLoadPlan,
        bytes: build_elf(
            KERNEL_VIRT_BASE,
            &[
                PhdrSpec {
                    p_type: PT_LOAD,
                    p_flags: SEG_FLAG_READ | SEG_FLAG_EXEC,
                    p_offset: 232,
                    p_vaddr: KERNEL_VIRT_BASE,
                    p_paddr: KERNEL_PHYS_BASE,
                    p_filesz: 16,
                    p_memsz: 16,
                    p_align: 0x1000,
                },
                PhdrSpec {
                    p_type: PT_LOAD,
                    p_flags: SEG_FLAG_READ,
                    p_offset: 248,
                    p_vaddr: KERNEL_VIRT_BASE + 0x1000,
                    p_paddr: KERNEL_PHYS_BASE + 0x1000,
                    p_filesz: 8,
                    p_memsz: 8,
                    p_align: 0x1000,
                },
                PhdrSpec {
                    p_type: PT_LOAD,
                    p_flags: SEG_FLAG_READ | SEG_FLAG_WRITE,
                    p_offset: 256,
                    p_vaddr: KERNEL_VIRT_BASE + 0x2000,
                    p_paddr: KERNEL_PHYS_BASE + 0x2000,
                    p_filesz: 8,
                    p_memsz: 64,
                    p_align: 0x1000,
                },
            ],
            b"CODE_RX_01234567RODATA00DATA0000",
        ),
    });

    // 02: Valid interspersed PT_NULL/PT_NOTE + p_align=0 + intra-page congruent offset
    seeds.push(SeedCase {
        name: "02_valid_subpage_align_zero.elf",
        expected: FuzzOutcome::AcceptedLoadPlan,
        bytes: build_elf(
            KERNEL_VIRT_BASE + 0x128,
            &[
                PhdrSpec {
                    p_type: PT_NOTE,
                    p_flags: SEG_FLAG_READ,
                    p_offset: 0,
                    p_vaddr: 0,
                    p_paddr: 0,
                    p_filesz: 0,
                    p_memsz: 0,
                    p_align: 1,
                },
                PhdrSpec {
                    p_type: PT_LOAD,
                    p_flags: SEG_FLAG_READ | SEG_FLAG_EXEC,
                    p_offset: 176,
                    p_vaddr: KERNEL_VIRT_BASE + 0x120,
                    p_paddr: KERNEL_PHYS_BASE + 0x120,
                    p_filesz: 16,
                    p_memsz: 32,
                    p_align: 0,
                },
            ],
            b"SUBPAGE_CONGRUEN",
        ),
    });

    // 03: Valid same-page non-overlapping segments with identical permissions
    seeds.push(SeedCase {
        name: "03_valid_same_page_matching_perms.elf",
        expected: FuzzOutcome::AcceptedLoadPlan,
        bytes: build_elf(
            0x2000,
            &[
                PhdrSpec {
                    p_type: PT_LOAD,
                    p_flags: SEG_FLAG_READ | SEG_FLAG_EXEC,
                    p_offset: 176,
                    p_vaddr: 0x2000,
                    p_paddr: 0x2000,
                    p_filesz: 8,
                    p_memsz: 8,
                    p_align: 0x1000,
                },
                PhdrSpec {
                    p_type: PT_LOAD,
                    p_flags: SEG_FLAG_READ | SEG_FLAG_EXEC,
                    p_offset: 184,
                    p_vaddr: 0x2100,
                    p_paddr: 0x2100,
                    p_filesz: 8,
                    p_memsz: 8,
                    p_align: 0x1000,
                },
            ],
            b"SEG_A_RXSEG_B_RX",
        ),
    });

    // 04: BadMagic
    let mut bad_magic = seeds[0].bytes.clone();
    bad_magic[0..4].copy_from_slice(b"MZ\x90\x00");
    seeds.push(SeedCase {
        name: "04_bad_magic.elf",
        expected: FuzzOutcome::BadMagic,
        bytes: bad_magic,
    });

    // 05: NotElf64Le (32-bit / big-endian)
    let mut not_elf64 = seeds[0].bytes.clone();
    not_elf64[4] = 1;
    seeds.push(SeedCase {
        name: "05_not_elf64_le.elf",
        expected: FuzzOutcome::NotElf64Le,
        bytes: not_elf64,
    });

    // 06: Truncated ELF header (< 64 bytes)
    seeds.push(SeedCase {
        name: "06_truncated_header.elf",
        expected: FuzzOutcome::Truncated,
        bytes: seeds[0].bytes[..63].to_vec(),
    });

    // 07: NotExecutable (ET_DYN PIE)
    let mut pie = seeds[0].bytes.clone();
    put_u16(&mut pie, 16, ET_DYN);
    seeds.push(SeedCase {
        name: "07_not_executable_pie.elf",
        expected: FuzzOutcome::NotExecutable,
        bytes: pie,
    });

    // 08: WrongArchitecture (AArch64)
    let mut wrong_arch = seeds[0].bytes.clone();
    put_u16(&mut wrong_arch, 18, EM_AARCH64);
    seeds.push(SeedCase {
        name: "08_wrong_arch_aarch64.elf",
        expected: FuzzOutcome::WrongArchitecture,
        bytes: wrong_arch,
    });

    // 09: InvalidProgramHeaderSize
    let mut bad_phent = seeds[0].bytes.clone();
    put_u16(&mut bad_phent, 54, 55);
    seeds.push(SeedCase {
        name: "09_invalid_phentsize.elf",
        expected: FuzzOutcome::InvalidProgramHeaderSize,
        bytes: bad_phent,
    });

    // 10: phnum == 0xFFFF (InvalidHeader)
    let mut phnum_max = seeds[0].bytes.clone();
    put_u16(&mut phnum_max, 56, u16::MAX);
    seeds.push(SeedCase {
        name: "10_phnum_u16_max.elf",
        expected: FuzzOutcome::InvalidHeader,
        bytes: phnum_max,
    });

    // 11: u64::MAX address/size overflow (BadSegmentSize)
    seeds.push(SeedCase {
        name: "11_u64_max_overflow.elf",
        expected: FuzzOutcome::BadSegmentSize,
        bytes: build_elf(
            u64::MAX - 7,
            &[PhdrSpec {
                p_type: PT_LOAD,
                p_flags: SEG_FLAG_READ | SEG_FLAG_EXEC,
                p_offset: 120,
                p_vaddr: u64::MAX - 7,
                p_paddr: u64::MAX - 7,
                p_filesz: 8,
                p_memsz: 16,
                p_align: 1,
            }],
            b"OVERFLOW",
        ),
    });

    // 12: W^X violation (PF_W | PF_X)
    seeds.push(SeedCase {
        name: "12_wx_violation.elf",
        expected: FuzzOutcome::WritableExecutableSegment,
        bytes: build_elf(
            0x1000,
            &[PhdrSpec {
                p_type: PT_LOAD,
                p_flags: SEG_FLAG_READ | SEG_FLAG_WRITE | SEG_FLAG_EXEC,
                p_offset: 120,
                p_vaddr: 0x1000,
                p_paddr: 0x1000,
                p_filesz: 8,
                p_memsz: 8,
                p_align: 0x1000,
            }],
            b"WX_BAD!!",
        ),
    });

    // 13: InvalidFlags (unknown high bits)
    seeds.push(SeedCase {
        name: "13_invalid_flags.elf",
        expected: FuzzOutcome::InvalidFlags,
        bytes: build_elf(
            0x1000,
            &[PhdrSpec {
                p_type: PT_LOAD,
                p_flags: 0x1000_0005,
                p_offset: 120,
                p_vaddr: 0x1000,
                p_paddr: 0x1000,
                p_filesz: 8,
                p_memsz: 8,
                p_align: 0x1000,
            }],
            b"BADFLAGS",
        ),
    });

    // 14: MisalignedSegmentOffset ((vaddr & 0xFFF) != (paddr & 0xFFF))
    seeds.push(SeedCase {
        name: "14_misaligned_page_offset.elf",
        expected: FuzzOutcome::MisalignedSegmentOffset,
        bytes: build_elf(
            0x1004,
            &[PhdrSpec {
                p_type: PT_LOAD,
                p_flags: SEG_FLAG_READ | SEG_FLAG_EXEC,
                p_offset: 120,
                p_vaddr: 0x1004,
                p_paddr: 0x1008,
                p_filesz: 8,
                p_memsz: 8,
                p_align: 0x1000,
            }],
            b"MISALIGN",
        ),
    });

    // 15: InvalidAlignment (non-power-of-two p_align)
    seeds.push(SeedCase {
        name: "15_invalid_alignment.elf",
        expected: FuzzOutcome::InvalidAlignment,
        bytes: build_elf(
            0x1000,
            &[PhdrSpec {
                p_type: PT_LOAD,
                p_flags: SEG_FLAG_READ | SEG_FLAG_EXEC,
                p_offset: 120,
                p_vaddr: 0x1000,
                p_paddr: 0x1000,
                p_filesz: 8,
                p_memsz: 8,
                p_align: 0x3000,
            }],
            b"BADALIGN",
        ),
    });

    // 16: OverlappingSegments
    seeds.push(SeedCase {
        name: "16_overlapping_segments.elf",
        expected: FuzzOutcome::OverlappingSegments,
        bytes: build_elf(
            0x1000,
            &[
                PhdrSpec {
                    p_type: PT_LOAD,
                    p_flags: SEG_FLAG_READ | SEG_FLAG_EXEC,
                    p_offset: 176,
                    p_vaddr: 0x1000,
                    p_paddr: 0x1000,
                    p_filesz: 16,
                    p_memsz: 16,
                    p_align: 0x1000,
                },
                PhdrSpec {
                    p_type: PT_LOAD,
                    p_flags: SEG_FLAG_READ | SEG_FLAG_EXEC,
                    p_offset: 176,
                    p_vaddr: 0x1008,
                    p_paddr: 0x1008,
                    p_filesz: 8,
                    p_memsz: 8,
                    p_align: 0x1000,
                },
            ],
            b"OVERLAP_PAYLOAD!",
        ),
    });

    // 17: ConflictingSegmentPage (two non-overlapping segments on same 4 KiB page with RX vs RW)
    seeds.push(SeedCase {
        name: "17_conflicting_segment_page.elf",
        expected: FuzzOutcome::ConflictingSegmentPage,
        bytes: build_elf(
            0x1000,
            &[
                PhdrSpec {
                    p_type: PT_LOAD,
                    p_flags: SEG_FLAG_READ | SEG_FLAG_EXEC,
                    p_offset: 176,
                    p_vaddr: 0x1000,
                    p_paddr: 0x1000,
                    p_filesz: 8,
                    p_memsz: 8,
                    p_align: 0x1000,
                },
                PhdrSpec {
                    p_type: PT_LOAD,
                    p_flags: SEG_FLAG_READ | SEG_FLAG_WRITE,
                    p_offset: 184,
                    p_vaddr: 0x1100,
                    p_paddr: 0x1100,
                    p_filesz: 8,
                    p_memsz: 8,
                    p_align: 0x1000,
                },
            ],
            b"RX_PART!RW_PART!",
        ),
    });

    // 18: EntryNotMapped (entry points into .bss zero-fill tail rather than file-backed bytes)
    seeds.push(SeedCase {
        name: "18_bss_entry_not_mapped.elf",
        expected: FuzzOutcome::EntryNotMapped,
        bytes: build_elf(
            0x1010,
            &[PhdrSpec {
                p_type: PT_LOAD,
                p_flags: SEG_FLAG_READ | SEG_FLAG_EXEC,
                p_offset: 120,
                p_vaddr: 0x1000,
                p_paddr: 0x1000,
                p_filesz: 8,
                p_memsz: 64,
                p_align: 0x1000,
            }],
            b"SHORTTXT",
        ),
    });

    // 19: NoLoadableSegments
    seeds.push(SeedCase {
        name: "19_no_loadable_segments.elf",
        expected: FuzzOutcome::NoLoadableSegments,
        bytes: build_elf(
            0x1000,
            &[PhdrSpec {
                p_type: PT_NULL,
                p_flags: 0,
                p_offset: 0,
                p_vaddr: 0,
                p_paddr: 0,
                p_filesz: 0,
                p_memsz: 0,
                p_align: 0,
            }],
            b"",
        ),
    });

    seeds
}

/// Writes all structured seed cases into `dir` (`build/elf-fuzz-corpus` or user-specified path).
pub fn dump_seed_corpus(dir: &Path) -> io::Result<usize> {
    fs::create_dir_all(dir)?;
    let seeds = build_seed_corpus();
    for seed in &seeds {
        fs::write(dir.join(seed.name), &seed.bytes)?;
    }
    Ok(seeds.len())
}

/// Loads binary seed inputs from `dir` (sorted lexicographically for determinism), falling back to
/// [`build_seed_corpus`] if `dir` contains no regular files.
pub fn load_or_init_corpus(dir: &Path) -> io::Result<Vec<Vec<u8>>> {
    if !dir.exists() {
        dump_seed_corpus(dir)?;
    }
    let mut paths = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            paths.push(entry.path());
        }
    }
    paths.sort();
    let mut corpus = Vec::with_capacity(paths.len());
    for path in paths {
        let data = fs::read(path)?;
        if data.len() <= 64 * 1024 {
            corpus.push(data);
        }
    }
    if corpus.is_empty() {
        corpus = build_seed_corpus().into_iter().map(|s| s.bytes).collect();
    }
    Ok(corpus)
}

// ---------------------------------------------------------------------------
// Deterministic SplitMix64 PRNG + Hybrid Havoc & Structure-Aware ELF64 Mutator
// ---------------------------------------------------------------------------

struct Prng {
    state: u64,
}

impl Prng {
    const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        if bound <= 1 {
            0
        } else {
            (self.next_u64() as usize) % bound
        }
    }

    fn pick<'a, T>(&mut self, slice: &'a [T]) -> &'a T {
        &slice[self.below(slice.len())]
    }
}

const MAX_MUTATED_LEN: usize = 2048;

fn mutate_havoc(rng: &mut Prng, buf: &mut Vec<u8>, corpus: &[Vec<u8>]) {
    let rounds = 1 + rng.below(5);
    for _ in 0..rounds {
        match rng.below(8) {
            0 if !buf.is_empty() => {
                // Single-bit flip
                let idx = rng.below(buf.len());
                let bit = 1u8 << rng.below(8);
                buf[idx] ^= bit;
            }
            1 if !buf.is_empty() => {
                // Byte overwrite
                let idx = rng.below(buf.len());
                buf[idx] = rng.next_u64() as u8;
            }
            2 if buf.len() >= 2 => {
                // Interesting u16 splice
                let idx = rng.below(buf.len() - 1);
                let val = *rng.pick(&INTERESTING_U16);
                put_u16(buf, idx, val);
            }
            3 if buf.len() >= 4 => {
                // Interesting u32 splice
                let idx = rng.below(buf.len() - 3);
                let val = *rng.pick(&INTERESTING_U32);
                put_u32(buf, idx, val);
            }
            4 if buf.len() >= 8 => {
                // Interesting u64 splice
                let idx = rng.below(buf.len() - 7);
                let val = *rng.pick(&INTERESTING_U64);
                put_u64(buf, idx, val);
            }
            5 if buf.len() >= 8 => {
                // 64-bit little-endian arithmetic +/- delta
                let idx = rng.below(buf.len() - 7);
                let mut arr = [0u8; 8];
                arr.copy_from_slice(&buf[idx..idx + 8]);
                let cur = u64::from_le_bytes(arr);
                let delta = 1 + (rng.next_u64() % 64);
                let next = if rng.below(2) == 0 {
                    cur.wrapping_add(delta)
                } else {
                    cur.wrapping_sub(delta)
                };
                put_u64(buf, idx, next);
            }
            6 => {
                // Truncate or extend
                if rng.below(2) == 0 && !buf.is_empty() {
                    let new_len = rng.below(buf.len());
                    buf.truncate(new_len);
                } else if buf.len() < MAX_MUTATED_LEN {
                    let extra = 1 + rng.below((MAX_MUTATED_LEN - buf.len()).min(128));
                    let fill = rng.next_u64() as u8;
                    buf.resize(buf.len() + extra, fill);
                }
            }
            _ => {
                // Cross-seed splice
                let donor = rng.pick(corpus);
                if !donor.is_empty() && !buf.is_empty() {
                    let dst = rng.below(buf.len());
                    let src = rng.below(donor.len());
                    let len = rng
                        .below((donor.len() - src).min(buf.len() - dst) + 1)
                        .min(64);
                    buf[dst..dst + len].copy_from_slice(&donor[src..src + len]);
                }
            }
        }
    }
}

fn mutate_elf_structure(rng: &mut Prng, buf: &mut Vec<u8>) {
    if buf.len() < usize::from(ELF64_EHDR_SIZE) {
        buf.resize(
            usize::from(ELF64_EHDR_SIZE) + usize::from(ELF64_PHDR_SIZE) + 32,
            0,
        );
    }
    // Keep magic & core header valid most of the time so mutations reach deep segment logic,
    // while still perturbing header fields at controlled frequencies.
    buf[0..4].copy_from_slice(&ELF_MAGIC);
    if rng.below(16) != 0 {
        buf[4] = ELFCLASS64;
        buf[5] = ELFDATA2LSB;
        buf[6] = 1;
        put_u16(buf, 16, ET_EXEC);
        put_u16(buf, 18, EM_X86_64);
        put_u32(buf, 20, 1);
        put_u16(buf, 52, ELF64_EHDR_SIZE);
        put_u16(buf, 54, ELF64_PHDR_SIZE);
    } else {
        match rng.below(6) {
            0 => buf[0] ^= 0xFF,
            1 => buf[4] = rng.below(4) as u8,
            2 => put_u16(buf, 16, *rng.pick(&[0, 1, ET_EXEC, ET_DYN, 4])),
            3 => put_u16(buf, 18, *rng.pick(&[0, 3, 40, EM_X86_64, EM_AARCH64])),
            4 => put_u16(buf, 52, *rng.pick(&[0, 52, 63, 64, 65])),
            _ => put_u16(buf, 54, *rng.pick(&[0, 32, 55, 56, 57])),
        }
    }

    // Occasionally synthesize a multi-segment table (1..=18 segments, testing the 16-segment cap).
    if rng.below(6) == 0 {
        let seg_count = 1 + rng.below(MAX_KERNEL_SEGMENTS + 3);
        let phoff = usize::from(ELF64_EHDR_SIZE);
        let payload_off = phoff + seg_count * usize::from(ELF64_PHDR_SIZE);
        let total_len = (payload_off + 64).min(MAX_MUTATED_LEN);
        buf.resize(total_len, 0x90);
        put_u64(buf, 32, phoff as u64);
        put_u16(buf, 56, seg_count as u16);

        let base_vaddr = if rng.below(2) == 0 {
            KERNEL_VIRT_BASE
        } else {
            0x20_0000
        };
        let base_paddr = KERNEL_PHYS_BASE;

        let clean_multi = rng.below(2) == 0;
        for idx in 0..seg_count {
            let ph = phoff + idx * usize::from(ELF64_PHDR_SIZE);
            if ph + usize::from(ELF64_PHDR_SIZE) > buf.len() {
                break;
            }
            let page_step = if !clean_multi && rng.below(8) == 0 {
                // Intentionally share or overlap pages on some trials
                (idx as u64) * 0x400
            } else {
                (idx as u64) * 0x1000
            };
            let intra = if !clean_multi && rng.below(8) == 0 {
                rng.next_u64() & 0xFF
            } else {
                0
            };
            let vaddr = base_vaddr.wrapping_add(page_step).wrapping_add(intra);
            let paddr = if !clean_multi && rng.below(12) == 0 {
                // Intentional intra-page mismatch probe
                base_paddr.wrapping_add(page_step).wrapping_add(intra ^ 0x8)
            } else {
                base_paddr.wrapping_add(page_step).wrapping_add(intra)
            };
            let flags = if clean_multi {
                if idx == 0 {
                    SEG_FLAG_READ | SEG_FLAG_EXEC
                } else if idx % 2 == 1 {
                    SEG_FLAG_READ
                } else {
                    SEG_FLAG_READ | SEG_FLAG_WRITE
                }
            } else {
                *rng.pick(&[
                    SEG_FLAG_READ | SEG_FLAG_EXEC,
                    SEG_FLAG_READ,
                    SEG_FLAG_READ | SEG_FLAG_WRITE,
                    SEG_FLAG_READ | SEG_FLAG_WRITE | SEG_FLAG_EXEC,
                    0x8000_0001,
                ])
            };
            let filesz = if clean_multi {
                16
            } else {
                *rng.pick(&[0u64, 1, 8, 16, 32])
            };
            let memsz = if clean_multi {
                *rng.pick(&[16u64, 64, 512])
            } else {
                *rng.pick(&[0u64, 4, 8, 16, 64, 4096])
            };
            let align = if clean_multi {
                0x1000
            } else {
                *rng.pick(&[0u64, 1, 8, 4096, 8192, 0x3000])
            };
            let foff = (payload_off as u64).min(buf.len().saturating_sub(16) as u64);

            put_u32(
                buf,
                ph,
                if !clean_multi && rng.below(10) == 0 {
                    PT_NOTE
                } else {
                    PT_LOAD
                },
            );
            put_u32(buf, ph + 4, flags);
            put_u64(buf, ph + 8, foff);
            put_u64(buf, ph + 16, vaddr);
            put_u64(buf, ph + 24, paddr);
            put_u64(buf, ph + 32, filesz);
            put_u64(buf, ph + 40, memsz);
            put_u64(buf, ph + 48, align);
        }

        let entry_delta = if clean_multi {
            *rng.pick(&[0u64, 4, 8])
        } else {
            *rng.pick(&[0u64, 4, 24, 0x1000, 0xFFFF])
        };
        put_u64(buf, 24, base_vaddr.wrapping_add(entry_delta));
        return;
    }

    // Mutate existing header / program header fields in place.
    let phoff = usize::try_from(u64::from_le_bytes(buf[32..40].try_into().unwrap())).unwrap_or(64);
    let phnum = u16::from_le_bytes([buf[56], buf[57]]) as usize;
    if rng.below(10) == 0 {
        put_u64(buf, 24, *rng.pick(&INTERESTING_U64));
    }
    if rng.below(12) == 0 {
        put_u64(buf, 32, *rng.pick(&INTERESTING_U64));
    }
    if rng.below(16) == 0 {
        put_u16(buf, 56, *rng.pick(&INTERESTING_U16));
    }

    if phnum > 0 && phoff < buf.len() {
        let target_idx = rng.below(phnum.min(32));
        let ph = phoff.saturating_add(target_idx.saturating_mul(usize::from(ELF64_PHDR_SIZE)));
        if ph + usize::from(ELF64_PHDR_SIZE) <= buf.len() {
            match rng.below(8) {
                0 => put_u32(buf, ph, *rng.pick(&[PT_NULL, PT_LOAD, PT_NOTE, u32::MAX])),
                1 => put_u32(buf, ph + 4, *rng.pick(&INTERESTING_U32)),
                2 => put_u64(buf, ph + 8, *rng.pick(&INTERESTING_U64)),
                3 => put_u64(buf, ph + 16, *rng.pick(&INTERESTING_U64)),
                4 => put_u64(buf, ph + 24, *rng.pick(&INTERESTING_U64)),
                5 => put_u64(buf, ph + 32, *rng.pick(&INTERESTING_U64)),
                6 => put_u64(buf, ph + 40, *rng.pick(&INTERESTING_U64)),
                _ => put_u64(
                    buf,
                    ph + 48,
                    *rng.pick(&[0, 1, 2, 3, 4095, 4096, 8192, u64::MAX]),
                ),
            }
        }
    }
}

/// Runs a deterministic fuzzing campaign for `iterations` inputs starting from `seed` and `corpus`.
#[must_use]
pub fn run_campaign(iterations: u64, seed: u64, corpus: &[Vec<u8>]) -> CampaignStats {
    let fallback_corpus;
    let active_corpus = if corpus.is_empty() {
        fallback_corpus = build_seed_corpus()
            .into_iter()
            .map(|s| s.bytes)
            .collect::<Vec<_>>();
        &fallback_corpus[..]
    } else {
        corpus
    };

    let start = Instant::now();
    let mut stats = CampaignStats::new(seed, active_corpus.len());
    let mut rng = Prng::new(seed);
    let mut mock_ram = vec![0u8; MOCK_RAM_BYTES];
    let mut work_buf = Vec::with_capacity(MAX_MUTATED_LEN);
    // Lazily allocated once only if an oversized (> 16 MiB) probe runs.
    let mut oversized_buf: Option<Vec<u8>> = None;

    for iter in 0..iterations {
        let mut seg_count = 0usize;
        let mut full_span = false;

        let outcome = if (iter as usize) < active_corpus.len() {
            // Evaluate unmodified seed corpus first to guarantee baseline branch coverage.
            evaluate_elf_input_detailed(
                &active_corpus[iter as usize],
                &mut mock_ram,
                &mut seg_count,
                &mut full_span,
            )
        } else if iter == active_corpus.len() as u64 || (iter > 0 && iter % 100_000 == 0) {
            // Exercise the `MAX_KERNEL_FILE_SIZE + 1` oversized image guard periodically.
            let big = oversized_buf.get_or_insert_with(|| {
                let mut v = vec![0u8; MAX_KERNEL_FILE_SIZE + 1];
                v[0..4].copy_from_slice(&ELF_MAGIC);
                v
            });
            stats.oversized_probes += 1;
            evaluate_elf_input_detailed(big, &mut mock_ram, &mut seg_count, &mut full_span)
        } else {
            let base = rng.pick(active_corpus);
            work_buf.clear();
            work_buf.extend_from_slice(base);
            match rng.below(3) {
                0 => mutate_havoc(&mut rng, &mut work_buf, active_corpus),
                1 => mutate_elf_structure(&mut rng, &mut work_buf),
                _ => {
                    mutate_elf_structure(&mut rng, &mut work_buf);
                    mutate_havoc(&mut rng, &mut work_buf, active_corpus);
                }
            }
            evaluate_elf_input_detailed(&work_buf, &mut mock_ram, &mut seg_count, &mut full_span)
        };

        stats.iterations += 1;
        stats.counts[outcome as usize] += 1;
        if outcome == FuzzOutcome::AcceptedLoadPlan {
            stats.max_accepted_segments = stats.max_accepted_segments.max(seg_count);
            if full_span {
                stats.full_span_mock_loads += 1;
            } else {
                stats.windowed_mock_loads += 1;
            }
        }
    }

    stats.elapsed = start.elapsed();
    stats
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structured_seeds_are_compact_and_hit_expected_outcomes() {
        let seeds = build_seed_corpus();
        assert_eq!(seeds.len(), 20);
        let mut mock_ram = vec![0u8; MOCK_RAM_BYTES];
        for seed in &seeds {
            assert!(
                seed.bytes.len() < 512,
                "seed {} is {} bytes (expected < 512)",
                seed.name,
                seed.bytes.len()
            );
            let actual = evaluate_elf_input(&seed.bytes, &mut mock_ram);
            assert_eq!(
                actual, seed.expected,
                "seed {} produced {:?}, expected {:?}",
                seed.name, actual, seed.expected
            );
            fuzz_target_one_input(&seed.bytes);
        }
    }

    #[test]
    fn enforces_max_kernel_segments_cap_boundary() {
        let mut phdrs_16 = Vec::with_capacity(MAX_KERNEL_SEGMENTS);
        for i in 0..MAX_KERNEL_SEGMENTS {
            phdrs_16.push(PhdrSpec {
                p_type: PT_LOAD,
                p_flags: if i == 0 {
                    SEG_FLAG_READ | SEG_FLAG_EXEC
                } else {
                    SEG_FLAG_READ
                },
                p_offset: (64 + MAX_KERNEL_SEGMENTS * 56) as u64,
                p_vaddr: KERNEL_VIRT_BASE + (i as u64) * 0x1000,
                p_paddr: KERNEL_PHYS_BASE + (i as u64) * 0x1000,
                p_filesz: 8,
                p_memsz: 8,
                p_align: 0x1000,
            });
        }
        let elf_16 = build_elf(KERNEL_VIRT_BASE, &phdrs_16, b"MAX16SEG");
        let mut mock_ram = vec![0u8; MOCK_RAM_BYTES];
        assert_eq!(
            evaluate_elf_input(&elf_16, &mut mock_ram),
            FuzzOutcome::AcceptedLoadPlan
        );

        let mut phdrs_17 = phdrs_16;
        for ph in &mut phdrs_17 {
            ph.p_offset += 56;
        }
        phdrs_17.push(PhdrSpec {
            p_type: PT_LOAD,
            p_flags: SEG_FLAG_READ,
            p_offset: (64 + (MAX_KERNEL_SEGMENTS + 1) * 56) as u64,
            p_vaddr: KERNEL_VIRT_BASE + (MAX_KERNEL_SEGMENTS as u64) * 0x1000,
            p_paddr: KERNEL_PHYS_BASE + (MAX_KERNEL_SEGMENTS as u64) * 0x1000,
            p_filesz: 8,
            p_memsz: 8,
            p_align: 0x1000,
        });
        let elf_17 = build_elf(KERNEL_VIRT_BASE, &phdrs_17, b"OVER16!!");
        assert_eq!(
            evaluate_elf_input(&elf_17, &mut mock_ram),
            FuzzOutcome::BadSegmentSize
        );
    }

    #[test]
    fn oversized_kernel_slice_is_rejected_cleanly() {
        let mut big = vec![0u8; MAX_KERNEL_FILE_SIZE + 1];
        big[0..4].copy_from_slice(&ELF_MAGIC);
        let mut mock_ram = vec![0u8; MOCK_RAM_BYTES];
        assert_eq!(
            evaluate_elf_input(&big, &mut mock_ram),
            FuzzOutcome::InvalidHeader
        );
    }

    #[test]
    fn campaign_is_deterministic_and_covers_every_outcome() {
        let corpus: Vec<Vec<u8>> = build_seed_corpus().into_iter().map(|s| s.bytes).collect();
        let run_a = run_campaign(10_000, DEFAULT_SEED, &corpus);
        let run_b = run_campaign(10_000, DEFAULT_SEED, &corpus);
        assert_eq!(run_a.counts, run_b.counts);
        assert_eq!(run_a.max_accepted_segments, run_b.max_accepted_segments);
        assert!(
            run_a.all_outcomes_covered(),
            "missing outcome coverage in {:?}",
            run_a.counts
        );
    }
}
