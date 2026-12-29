ENTRY(_start)
SECTIONS
{
    . = 0x7C00;
    .mbr : { KEEP(*(.mbr)) }
    ASSERT(. <= 0x7C00 + 440, "the first sector is full")
    . = 0x8000;
    .text : { KEEP(*(.start)) *(.text*) *(.rodata*) *(.data*) }
    ASSERT(. <= 0x10000, "the loader is over 32 KiB")
    . = 0x10000;
    .bss (NOLOAD) : { *(.bss*) *(COMMON) }
    ASSERT(. <= 0x18000, "too much data")
    /DISCARD/ : { *(.eh_frame*) *(.comment*) *(.note*) }
}
