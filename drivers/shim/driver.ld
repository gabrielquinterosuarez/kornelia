/* Un driver sale a un binario plano, como el programa que lo carga: se corrigen sus
 * direcciones y se lo llama. Adelante va lo que hay que saber para hacer las dos cosas,
 * todo como distancia desde el principio. */
PROVIDE(kornelia_disk = 0);
PROVIDE(kornelia_disk_do = 0);
SECTIONS
{
    . = 0;
    .header : {
        QUAD(0x325652444E524F4B)        /* KORNDRV2 */
        LONG(__image_end)
        LONG(__rela_start)
        LONG(__rela_end)
        LONG(kornelia_start)
        LONG(kornelia_receive)
        LONG(kornelia_send)
        LONG(kornelia_has_link)
        LONG(kornelia_stop)
        /* Las de los discos, que solo tiene el de USB. En los demas es cero. */
        LONG(kornelia_disk)
        LONG(kornelia_disk_do)
    }
    .text : { *(.text .text.*) }
    .rodata : { *(.rodata .rodata.*) }
    .rela.dyn : { __rela_start = .; *(.rela .rela.*) __rela_end = .; }
    .dynamic : { *(.dynamic) }
    .dynsym : { *(.dynsym) }
    .dynstr : { *(.dynstr) }
    .hash : { *(.hash) }
    .gnu.hash : { *(.gnu.hash) }
    .data : {
        *(.data .data.*) *(.got .got.plt)
        /* Las tablas que iPXE arma juntando pedazos de cada archivo. */
        . = ALIGN(64);
        __drivers_start = .;
        KEEP(*(SORT(.tbl.pci_drivers.*)))
        __drivers_end = .;
        KEEP(*(SORT(.tbl.*)))
    }
    .bss : { *(.bss .bss.*) *(COMMON) }
    __image_end = .;
    /DISCARD/ : { *(.interp) *(.gnu.version*) *(.eh_frame*) *(.comment) *(.note*)
                  *(.einfo*) *(.sbat*) *(.debug*) }
}
