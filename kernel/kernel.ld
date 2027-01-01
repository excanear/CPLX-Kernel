/* O OpenSBI entrega o controle neste endereço, em modo supervisor. */
OUTPUT_ARCH(riscv)
ENTRY(_start)

SECTIONS
{
    . = 0x80200000;
    .text : { *(.text.entry) *(.text .text.*) }

    . = ALIGN(4096);
    __rodata_start = .;
    .rodata : { *(.rodata .rodata.* .srodata .srodata.*) }
    .eh_frame : { *(.eh_frame .eh_frame_hdr) }

    . = ALIGN(4096);
    __data_start = .;
    .data : { *(.data .data.* .sdata .sdata.*) }
    . = ALIGN(8);
    __bss_start = .;
    .bss (NOLOAD) : { *(.sbss .sbss.* .bss .bss.*) *(COMMON) }
    . = ALIGN(8);
    __bss_end = .;

    /* Página sem mapeamento: estourar a pilha do kernel vira exceção. */
    . = ALIGN(4096);
    __guard = .;
    . += 4096;
    . += 64K;
    __stack_top = .;
    . += 4096;
    __panic_stack_top = .;
    __kernel_end = .;
}
