/* Vector-less PVAPP004 application image. */
ENTRY(Reset)
MEMORY {
    ROM (rx) : ORIGIN = image_base, LENGTH = image_size
    RAM (rwx) : ORIGIN = 0x20000000, LENGTH = 2048
}
SECTIONS {
    .marker : { KEEP(*(.marker)) } > ROM
    /* Fill alignment gaps with Thumb UDF #0 (little endian). LLD's default
       0xd4d4 decodes as a conditional branch into unrelated code. */
    .text : {
        KEEP(*(.text.Reset))
        *(.text .text.*)
        *(.rodata .rodata.*)
    } > ROM =0x00de00de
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
ASSERT(SIZEOF(.marker) == 8, "invalid app marker size")
ASSERT((Reset & ~1) == image_base + 8, "Reset must sit at the PVAPP004 entry offset")
ASSERT(SIZEOF(.data) == 0 && SIZEOF(.bss) == 0, "startup has no static initializers")
ASSERT(SIZEOF(.ramcode) <= 256, "leave at least 1792 B for the stack")
