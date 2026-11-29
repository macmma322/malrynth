/* Malrynth kernel linker script -- M1B higher half (ADR-0007).
 *
 * The small physical `.boot` entry stub and `.boot.bss` bootstrap page tables sit at
 * KERNEL_PHYS_BASE (0x1000_0000) so they execute directly under UEFI's identity map, set up
 * minimal bootstrap page tables, enable NX/WP, and jump into the higher-half kernel linked
 * at KERNEL_VIRT_BASE (0xFFFF_FFFF_8000_0000).
 *
 * Every higher-half section is page-aligned in its own W^X PT_LOAD segment so M1B's
 * Malrynth-owned page tables map text (R-X), rodata (R--), and data/bss (RW-) strictly.
 */

ENTRY(_start)

KERNEL_PHYS_BASE = 0x10000000;
KERNEL_VIRT_BASE = 0xFFFFFFFF80000000;

PHDRS
{
    boot    PT_LOAD FLAGS(5);  /* R-X physical bootstrap entry */
    bootbss PT_LOAD FLAGS(6);  /* RW- physical bootstrap page tables */
    text    PT_LOAD FLAGS(5);  /* R-X higher-half kernel text */
    rodata  PT_LOAD FLAGS(4);  /* R-- higher-half kernel rodata */
    data    PT_LOAD FLAGS(6);  /* RW- higher-half kernel data + bss */
}

SECTIONS
{
    . = KERNEL_PHYS_BASE;

    .boot ALIGN(4K) : AT(KERNEL_PHYS_BASE) {
        *(.text.boot)
    } :boot

    .boot.bss ALIGN(4K) (NOLOAD) : AT(ALIGN(LOADADDR(.boot) + SIZEOF(.boot), 4K)) {
        *(.bss.boot)
    } :bootbss

    __kernel_phys_base = ALIGN(LOADADDR(.boot.bss) + SIZEOF(.boot.bss), 4K);

    . = KERNEL_VIRT_BASE;
    __kernel_start = .;

    .text ALIGN(4K) : AT(__kernel_phys_base) {
        *(.text.entry)
        *(.text .text.*)
    } :text

    .rodata ALIGN(4K) : AT(ALIGN(LOADADDR(.text) + SIZEOF(.text), 4K)) {
        *(.rodata .rodata.*)
        *(.data.rel.ro .data.rel.ro.*)
    } :rodata

    .data ALIGN(4K) : AT(ALIGN(LOADADDR(.rodata) + SIZEOF(.rodata), 4K)) {
        *(.got .got.*)
        *(.data .data.*)
    } :data

    .bss ALIGN(4K) : {
        __bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        __bss_end = .;
    } :data

    __kernel_end = .;

    /* Discard host/unwinding metadata that has no meaning in a freestanding kernel. */
    /DISCARD/ : { *(.eh_frame) *(.eh_frame_hdr) *(.note .note.*) *(.comment) }
}

ASSERT((__kernel_end - __kernel_start) <= 2M, "kernel higher-half image exceeds .text.boot 2 MiB bootstrap mapping");
