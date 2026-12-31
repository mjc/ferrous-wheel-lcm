/* Headered image (Stage-1 bootloader Slot A or Slot B updater). */
ENTRY(Reset)
MEMORY {
    ROM (rx) : ORIGIN = image_base, LENGTH = image_size
    RAM (rwx) : ORIGIN = 0x20000000, LENGTH = 2048
}
SECTIONS {
    .bl_header : { KEEP(*(.bl_header)) } > ROM
    .text : { *(.text .text.*) *(.rodata .rodata.*) } > ROM
    /DISCARD/ : { *(.ARM.exidx* .ARM.extab*) }
    .ramcode : ALIGN(4) {
        ram_start = .;
        KEEP(*(.ramcode))
        . = ALIGN(4);
        ram_end = .;
    } > RAM AT> ROM
    ram_source = LOADADDR(.ramcode);
    .data : { *(.data .data.*) } > RAM AT> ROM
    .bss (NOLOAD) : { *(.bss .bss.*) } > RAM
}
ASSERT(SIZEOF(.bl_header) == 16, "invalid bootloader header size")
ASSERT(SIZEOF(.data) == 0 && SIZEOF(.bss) == 0, "startup has no static initializers")
ASSERT(SIZEOF(.ramcode) <= 256, "leave at least 1792 B for the stack")
