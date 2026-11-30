//! Hardware-independent x86-64 descriptor layouts (GDT, TSS, IDT), exception metadata, and
//! page-fault error-code classification for M1C.
//!
//! All bit-level descriptor encodings, TSS IST placement, IDT gate formatting, hardware
//! error-code presence rules, and `#PF` bit decoding live here so they are unit-tested on the
//! host before being loaded by `core/kernel/src/arch/x86_64/exceptions.rs`.

/// GDT selector for 64-bit ring-0 kernel code (`index = 1, TI = 0, RPL = 0`).
pub const KERNEL_CODE_SELECTOR: u16 = 0x08;
/// GDT selector for ring-0 kernel data/stack (`index = 2, TI = 0, RPL = 0`).
pub const KERNEL_DATA_SELECTOR: u16 = 0x10;
/// GDT selector for the 16-byte 64-bit Task State Segment (`index = 3..4, TI = 0, RPL = 0`).
pub const TSS_SELECTOR: u16 = 0x18;

/// 1-based Interrupt Stack Table index reserved exclusively for `#DF` (Vector 8 Double Fault).
pub const DOUBLE_FAULT_IST_INDEX: u8 = 1;

/// Number of architectural CPU exception vectors (`0..32`).
pub const EXCEPTION_VECTOR_COUNT: usize = 32;
/// Total number of x86-64 IDT vectors (`0..256`).
pub const IDT_ENTRY_COUNT: usize = 256;

/// x86-64 64-bit Task State Segment (`104` bytes, packed per Intel SDM Vol. 3A §8.7).
#[repr(C, packed)]
#[derive(Clone, Copy, Debug)]
pub struct TaskStateSegment {
    /// Reserved at offset `0x00`.
    pub reserved0: u32,
    /// Ring 0..2 stack pointers (`RSP0`, `RSP1`, `RSP2`) used on privilege-level transitions (M2+).
    pub privilege_stacks: [u64; 3],
    /// Reserved at offset `0x1C`.
    pub reserved1: u64,
    /// Interrupt Stack Table pointers `IST1..=IST7` (`ist[0]` corresponds to `IST1`).
    pub ist: [u64; 7],
    /// Reserved at offset `0x5C`.
    pub reserved2: u64,
    /// Reserved at offset `0x64`.
    pub reserved3: u16,
    /// Offset to the I/O permission bitmap; setting `size_of::<Self>()` (`104`) disables IOPB.
    pub iomap_base: u16,
}

const _: () = {
    assert!(core::mem::size_of::<TaskStateSegment>() == 104);
};

impl Default for TaskStateSegment {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskStateSegment {
    /// Creates a zeroed TSS with the I/O permission bitmap disabled (`iomap_base = 104`).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            reserved0: 0,
            privilege_stacks: [0; 3],
            reserved1: 0,
            ist: [0; 7],
            reserved2: 0,
            reserved3: 0,
            iomap_base: core::mem::size_of::<Self>() as u16,
        }
    }

    /// Configures a 16-byte-aligned Interrupt Stack Table top (`1..=7`), rejecting invalid indices
    /// or misaligned stack tops.
    pub const fn set_ist(&mut self, ist_index: u8, stack_top: u64) -> bool {
        if ist_index < 1 || ist_index > 7 || stack_top == 0 || !stack_top.is_multiple_of(16) {
            return false;
        }
        self.ist[(ist_index - 1) as usize] = stack_top;
        true
    }
}

/// Malrynth-owned Global Descriptor Table (`null`, `kernel_code`, `kernel_data`, 16-byte `tss`).
///
/// User-mode descriptors (`USER_DATA` / `USER_CODE` for future M2 `SYSCALL`/`SYSRET`) are
/// deliberately omitted until M2 user processes exist so CPL 3 is structurally unreachable in M1.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug)]
pub struct GlobalDescriptorTable {
    /// Raw 64-bit descriptor slots (`5 * 8 = 40` bytes: null, code64, data, tss_low, tss_high).
    pub entries: [u64; 5],
}

impl Default for GlobalDescriptorTable {
    fn default() -> Self {
        Self::empty()
    }
}

impl GlobalDescriptorTable {
    /// Uninitialized zeroed GDT.
    #[must_use]
    pub const fn empty() -> Self {
        Self { entries: [0; 5] }
    }

    /// Encodes a Malrynth-owned GDT bound to `tss_virt_addr` (`TaskStateSegment` base).
    ///
    /// Segment bit definitions (Intel SDM Vol. 3A §3.4.5 & §8.2.3):
    /// - `entries[1]` (`0x08` Kernel Code): `P=1, DPL=0, S=1, Type=0xA (Exec/Read), L=1`
    ///   (`0x00AF_9A00_0000_FFFF`).
    /// - `entries[2]` (`0x10` Kernel Data): `P=1, DPL=0, S=1, Type=0x2 (Data Read/Write), G=1, B=1`
    ///   (`0x00CF_9200_0000_FFFF`).
    /// - `entries[3..=4]` (`0x18` 64-bit Available TSS): `P=1, DPL=0, S=0, Type=0x9`, `limit = 103`.
    #[must_use]
    pub const fn with_tss(tss_virt_addr: u64) -> Self {
        let limit = (core::mem::size_of::<TaskStateSegment>() - 1) as u64;
        let tss_low = (limit & 0xFFFF)
            | ((tss_virt_addr & 0x00FF_FFFF) << 16)
            | (0x89u64 << 40) // Present (bit 7) | Available 64-bit TSS (0x9)
            | (((limit >> 16) & 0xF) << 48)
            | (((tss_virt_addr >> 24) & 0xFF) << 56);
        let tss_high = tss_virt_addr >> 32;

        Self {
            entries: [
                0,
                0x00AF_9A00_0000_FFFF,
                0x00CF_9200_0000_FFFF,
                tss_low,
                tss_high,
            ],
        }
    }
}

/// 16-byte x86-64 Interrupt Descriptor Table gate entry.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IdtEntry {
    offset_low: u16,
    selector: u16,
    ist_and_zero: u8,
    type_attr: u8,
    offset_mid: u16,
    offset_high: u32,
    reserved: u32,
}

const _: () = {
    assert!(core::mem::size_of::<IdtEntry>() == 16);
};

impl IdtEntry {
    /// Non-present empty IDT gate.
    pub const MISSING: Self = Self {
        offset_low: 0,
        selector: 0,
        ist_and_zero: 0,
        type_attr: 0,
        offset_mid: 0,
        offset_high: 0,
        reserved: 0,
    };

    /// Encodes a present 64-bit ring-0 Interrupt Gate (`type = 0xE`, clears `IF` on entry).
    ///
    /// `ist_index` must lie in `0..=7` (`0` = stay on current kernel stack; `1` = switch to `IST1`).
    #[must_use]
    pub const fn interrupt_gate(handler_virt: u64, selector: u16, ist_index: u8) -> Option<Self> {
        if ist_index > 7 || handler_virt == 0 {
            return None;
        }
        Some(Self {
            offset_low: handler_virt as u16,
            selector,
            ist_and_zero: ist_index & 0x7,
            type_attr: 0x8E, // Present=1, DPL=0, Type=0xE (64-bit Interrupt Gate)
            offset_mid: (handler_virt >> 16) as u16,
            offset_high: (handler_virt >> 32) as u32,
            reserved: 0,
        })
    }

    /// Reconstructs the 64-bit handler address encoded in this gate.
    #[must_use]
    pub const fn handler_addr(self) -> u64 {
        (self.offset_low as u64)
            | ((self.offset_mid as u64) << 16)
            | ((self.offset_high as u64) << 32)
    }

    /// Returns whether the gate has `Present` set.
    #[must_use]
    pub const fn is_present(self) -> bool {
        (self.type_attr & 0x80) != 0
    }

    /// Returns the 3-bit IST index (`0..=7`).
    #[must_use]
    pub const fn ist_index(self) -> u8 {
        self.ist_and_zero & 0x7
    }

    /// Returns the encoded code-segment selector.
    #[must_use]
    pub const fn selector(self) -> u16 {
        self.selector
    }
}

/// Complete 256-entry Interrupt Descriptor Table (`4096` bytes).
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct InterruptDescriptorTable {
    /// 256 gate entries (`0..32` architectural exceptions; `32..256` external/unexpected vectors).
    pub entries: [IdtEntry; IDT_ENTRY_COUNT],
}

impl Default for InterruptDescriptorTable {
    fn default() -> Self {
        Self::new()
    }
}

impl InterruptDescriptorTable {
    /// Creates an IDT with all 256 gates marked `MISSING`.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: [IdtEntry::MISSING; IDT_ENTRY_COUNT],
        }
    }
}

/// Architectural metadata for an x86-64 exception vector.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExceptionMeta {
    /// Vector number (`0..=255`).
    pub vector: u8,
    /// Short Intel/AMD mnemonic (`"#DE"`, `"#PF"`, `"#DF"`, etc.).
    pub mnemonic: &'static str,
    /// Human-readable architectural name.
    pub name: &'static str,
    /// Whether hardware pushes an error code on the exception stack for this vector.
    pub has_error_code: bool,
}

/// Returns whether x86-64 hardware pushes an error code for `vector`.
#[must_use]
pub const fn vector_has_hardware_error_code(vector: u8) -> bool {
    matches!(vector, 8 | 10 | 11 | 12 | 13 | 14 | 17 | 21 | 29 | 30)
}

/// Returns architectural metadata for `vector`.
#[must_use]
pub const fn exception_metadata(vector: u8) -> ExceptionMeta {
    let (mnemonic, name) = match vector {
        0 => ("#DE", "Divide Error"),
        1 => ("#DB", "Debug"),
        2 => ("NMI", "Non-Maskable Interrupt"),
        3 => ("#BP", "Breakpoint"),
        4 => ("#OF", "Overflow"),
        5 => ("#BR", "BOUND Range Exceeded"),
        6 => ("#UD", "Invalid Opcode"),
        7 => ("#NM", "Device Not Available"),
        8 => ("#DF", "Double Fault"),
        9 => ("#MF9", "Coprocessor Segment Overrun"),
        10 => ("#TS", "Invalid TSS"),
        11 => ("#NP", "Segment Not Present"),
        12 => ("#SS", "Stack-Segment Fault"),
        13 => ("#GP", "General Protection Fault"),
        14 => ("#PF", "Page Fault"),
        16 => ("#MF", "x87 Floating-Point Exception"),
        17 => ("#AC", "Alignment Check"),
        18 => ("#MC", "Machine Check"),
        19 => ("#XM", "SIMD Floating-Point Exception"),
        20 => ("#VE", "Virtualization Exception"),
        21 => ("#CP", "Control Protection Exception"),
        28 => ("#HV", "Hypervisor Injection Exception"),
        29 => ("#VC", "VMM Communication Exception"),
        30 => ("#SX", "Security Exception"),
        15 | 22..=27 | 31 => ("#RSV", "Reserved Exception"),
        _ => ("IRQ?", "Unexpected Interrupt"),
    };
    ExceptionMeta {
        vector,
        mnemonic,
        name,
        has_error_code: vector_has_hardware_error_code(vector),
    }
}

/// Decoded x86-64 `#PF` (Vector 14) hardware error-code classification.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PageFaultClassification {
    /// `P` (bit 0): `true` = page-level protection violation; `false` = non-present page.
    pub protection_violation: bool,
    /// `W/R` (bit 1): `true` = write access caused fault; `false` = read/fetch caused fault.
    pub write_access: bool,
    /// `U/S` (bit 2): `true` = CPL 3 user-mode access; `false` = CPL 0 supervisor access.
    pub user_mode: bool,
    /// `RSVD` (bit 3): `true` = reserved bit set in a paging-structure entry (`MAXPHYADDR` / PS).
    pub reserved_bit_violation: bool,
    /// `I/D` (bit 4): `true` = instruction fetch caused fault (`NX` violation or unmapped fetch).
    pub instruction_fetch: bool,
}

impl PageFaultClassification {
    /// Decodes a raw `#PF` error code per Intel SDM Vol. 3A §4.7.
    #[must_use]
    pub const fn decode(error_code: u64) -> Self {
        Self {
            protection_violation: (error_code & (1 << 0)) != 0,
            write_access: (error_code & (1 << 1)) != 0,
            user_mode: (error_code & (1 << 2)) != 0,
            reserved_bit_violation: (error_code & (1 << 3)) != 0,
            instruction_fetch: (error_code & (1 << 4)) != 0,
        }
    }

    /// Primary cause token (`"PROTECTION_VIOLATION"` or `"NON_PRESENT_PAGE"`).
    #[must_use]
    pub const fn cause_str(self) -> &'static str {
        if self.protection_violation {
            "PROTECTION_VIOLATION"
        } else {
            "NON_PRESENT_PAGE"
        }
    }

    /// Access-kind token (`"INSTRUCTION_FETCH"`, `"WRITE"`, or `"READ"`).
    #[must_use]
    pub const fn access_str(self) -> &'static str {
        if self.instruction_fetch {
            "INSTRUCTION_FETCH"
        } else if self.write_access {
            "WRITE"
        } else {
            "READ"
        }
    }

    /// Privilege-mode token (`"USER"` or `"SUPERVISOR"`).
    #[must_use]
    pub const fn mode_str(self) -> &'static str {
        if self.user_mode { "USER" } else { "SUPERVISOR" }
    }
}

/// Saved CPU register and hardware exception frame passed from the assembly stub to Rust.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExceptionFrame {
    /// Saved `r15`.
    pub r15: u64,
    /// Saved `r14`.
    pub r14: u64,
    /// Saved `r13`.
    pub r13: u64,
    /// Saved `r12`.
    pub r12: u64,
    /// Saved `r11`.
    pub r11: u64,
    /// Saved `r10`.
    pub r10: u64,
    /// Saved `r9`.
    pub r9: u64,
    /// Saved `r8`.
    pub r8: u64,
    /// Saved `rbp`.
    pub rbp: u64,
    /// Saved `rdi`.
    pub rdi: u64,
    /// Saved `rsi`.
    pub rsi: u64,
    /// Saved `rdx`.
    pub rdx: u64,
    /// Saved `rcx`.
    pub rcx: u64,
    /// Saved `rbx`.
    pub rbx: u64,
    /// Saved `rax`.
    pub rax: u64,
    /// Exception vector (`0..=255`).
    pub vector: u64,
    /// Hardware error code (or `0` synthesized by stub when `has_error_code == false`).
    pub error_code: u64,
    /// Faulting or next instruction pointer (`RIP`).
    pub rip: u64,
    /// Interrupted code segment selector (`CS`).
    pub cs: u64,
    /// Interrupted `RFLAGS`.
    pub rflags: u64,
    /// Interrupted stack pointer (`RSP` — always pushed in 64-bit mode!).
    pub rsp: u64,
    /// Interrupted stack segment selector (`SS` — always pushed in 64-bit mode!).
    pub ss: u64,
}

const _: () = {
    assert!(core::mem::size_of::<ExceptionFrame>() == 22 * 8);
};

/// Returns whether a saved `RBP` frame pointer lies strictly inside one of the known mapped
/// kernel stacks (`boot_stack` or `ist1_stack`) with room for `[saved_rbp, return_addr]`,
/// preventing a fatal exception handler from faulting on a corrupted/guard-page `RBP`!
#[must_use]
pub const fn is_frame_pointer_on_mapped_stack(
    rbp: u64,
    boot_stack_base: u64,
    boot_stack_top: u64,
    ist1_stack_base: u64,
    ist1_stack_top: u64,
) -> bool {
    if rbp == 0 || !rbp.is_multiple_of(8) {
        return false;
    }
    let Some(frame_end) = rbp.checked_add(16) else {
        return false;
    };
    let in_boot = rbp >= boot_stack_base && frame_end <= boot_stack_top;
    let in_ist1 = rbp >= ist1_stack_base && frame_end <= ist1_stack_top;
    in_boot || in_ist1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gdt_and_tss_encodings_match_x86_64_sdm() {
        let mut tss = TaskStateSegment::new();
        assert_eq!(core::mem::size_of::<TaskStateSegment>(), 104);
        assert!(!tss.set_ist(0, 0xFFFF_E000_0001_C000));
        assert!(!tss.set_ist(8, 0xFFFF_E000_0001_C000));
        assert!(!tss.set_ist(1, 0xFFFF_E000_0001_C008)); // misaligned!
        assert!(tss.set_ist(DOUBLE_FAULT_IST_INDEX, 0xFFFF_E000_0001_C000));
        let ist1 = tss.ist[0];
        assert_eq!(ist1, 0xFFFF_E000_0001_C000);

        let tss_addr = 0xFFFF_FFFF_8002_4000u64;
        let gdt = GlobalDescriptorTable::with_tss(tss_addr);
        assert_eq!(gdt.entries[0], 0);
        // Kernel 64-bit code: L=1 (bit 53), P=1 (bit 47), S=1 (bit 44), Exec/Read.
        assert_ne!(gdt.entries[1] & (1 << 53), 0);
        assert_ne!(gdt.entries[1] & (1 << 47), 0);
        // TSS 16-byte descriptor reconstructs exact 64-bit higher-half base and limit 103.
        let low = gdt.entries[3];
        let high = gdt.entries[4];
        let decoded_limit = (low & 0xFFFF) | (((low >> 48) & 0xF) << 16);
        let decoded_base =
            ((low >> 16) & 0x00FF_FFFF) | (((low >> 56) & 0xFF) << 24) | (high << 32);
        let decoded_type = (low >> 40) & 0xFF;
        assert_eq!(decoded_limit, 103);
        assert_eq!(decoded_base, tss_addr);
        assert_eq!(decoded_type, 0x89);
    }

    #[test]
    fn idt_gate_and_hardware_error_code_rules_are_exact() {
        assert!(IdtEntry::interrupt_gate(0, KERNEL_CODE_SELECTOR, 0).is_none());
        assert!(IdtEntry::interrupt_gate(0xFFFF_FFFF_8000_1234, KERNEL_CODE_SELECTOR, 8).is_none());

        let df_gate = IdtEntry::interrupt_gate(
            0xFFFF_FFFF_8000_5678,
            KERNEL_CODE_SELECTOR,
            DOUBLE_FAULT_IST_INDEX,
        )
        .unwrap();
        assert!(df_gate.is_present());
        assert_eq!(df_gate.selector(), KERNEL_CODE_SELECTOR);
        assert_eq!(df_gate.ist_index(), 1);
        assert_eq!(df_gate.handler_addr(), 0xFFFF_FFFF_8000_5678);

        // Verify hardware error-code presence across representative vectors.
        for vec_with_err in [8u8, 10, 11, 12, 13, 14, 17, 21, 29, 30] {
            assert!(
                exception_metadata(vec_with_err).has_error_code,
                "vector {vec_with_err} must push hardware error code"
            );
        }
        for vec_no_err in [0u8, 1, 2, 3, 4, 5, 6, 7, 16, 18, 19, 20, 32, 255] {
            assert!(
                !exception_metadata(vec_no_err).has_error_code,
                "vector {vec_no_err} must NOT push hardware error code"
            );
        }
    }

    #[test]
    fn page_fault_classification_and_stack_bounds_filter_work() {
        // Unmapped read from supervisor: error_code = 0x0
        let unmapped = PageFaultClassification::decode(0x0);
        assert_eq!(unmapped.cause_str(), "NON_PRESENT_PAGE");
        assert_eq!(unmapped.access_str(), "READ");
        assert_eq!(unmapped.mode_str(), "SUPERVISOR");

        // Read-only kernel write (`CR0.WP = 1`): P=1, W=1 -> 0x3
        let ro_write = PageFaultClassification::decode(0x3);
        assert_eq!(ro_write.cause_str(), "PROTECTION_VIOLATION");
        assert_eq!(ro_write.access_str(), "WRITE");

        // NX instruction fetch on present heap/stack page: P=1, I/D=1 -> 0x11
        let nx_exec = PageFaultClassification::decode(0x11);
        assert_eq!(nx_exec.cause_str(), "PROTECTION_VIOLATION");
        assert_eq!(nx_exec.access_str(), "INSTRUCTION_FETCH");
        assert!(nx_exec.instruction_fetch);

        // Guard-page pointer `0xFFFF_E000_0000_3FF8` just below `0xFFFF_E000_0000_4000` MUST be rejected!
        assert!(!is_frame_pointer_on_mapped_stack(
            0xFFFF_E000_0000_3FF8,
            0xFFFF_E000_0000_4000,
            0xFFFF_E000_0001_4000,
            0xFFFF_E000_0001_8000,
            0xFFFF_E000_0001_C000,
        ));
        assert!(is_frame_pointer_on_mapped_stack(
            0xFFFF_E000_0001_3FE0,
            0xFFFF_E000_0000_4000,
            0xFFFF_E000_0001_4000,
            0xFFFF_E000_0001_8000,
            0xFFFF_E000_0001_C000,
        ));
    }
}
