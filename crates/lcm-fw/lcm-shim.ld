/* 2-page immutable Stage-0 micro-shim (16-word Cortex-M0 core exception table + 8 B marker). */
ENTRY(Reset)
MEMORY {
    ROM (rx) : ORIGIN = image_base, LENGTH = image_size
    RAM (rwx) : ORIGIN = 0x20000000, LENGTH = 2048
}
SECTIONS {
    .vectors : { KEEP(*(.vectors)) } > ROM
    .marker : { KEEP(*(.marker)) } > ROM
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
ASSERT(SIZEOF(.vectors) == 64 && SIZEOF(.marker) == 8, "invalid Stage-0 shim vector table or marker")
ASSERT(SIZEOF(.data) == 0 && SIZEOF(.bss) == 0, "startup has no static initializers")
ASSERT(SIZEOF(.ramcode) == 0, "Stage-0 shim must not carry flash ramcode")
