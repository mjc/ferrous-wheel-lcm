/* Slot B bootloader updater (FWB2): isolate the 16-byte header on page 20
 * so erasing page 20 during cleanup never erases executing code. */
ENTRY(Reset)
MEMORY {
    ROM (rx) : ORIGIN = image_base, LENGTH = image_size
    RAM (rwx) : ORIGIN = 0x20000000, LENGTH = 2048
}
SECTIONS {
    .bl_header : {
        KEEP(*(.bl_header))
        . = ALIGN(128);
    } > ROM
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
ASSERT(SIZEOF(.bl_header) == 128, "header page must isolate page 20")
ASSERT(ADDR(.text) >= image_base + 128, "updater code must start on page 21+")
ASSERT(SIZEOF(.data) == 0 && SIZEOF(.bss) == 0, "startup has no static initializers")
ASSERT(SIZEOF(.ramcode) <= 256, "leave at least 1792 B for the stack")
