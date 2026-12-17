/* Como se arma el programa que corre en la maquina (D31).
 *
 * Igual que el blob, sale a un binario plano con la entrada en el byte cero. La
 * diferencia es que este **si** puede tener GOT y `.bss`, que es lo que hace
 * falta para enlazar bibliotecas:
 *
 * - Las direcciones que el enlazador no pudo dejar resueltas quedan anotadas en
 *   `.rela.dyn`, y `start.rs` las corrige antes de llegar a Rust. Es lo que hace
 *   un cargador cualquiera; aca el programa se lo hace a si mismo.
 * - Los ceros de `.bss` van escritos en el archivo (`flatten-elf.py --program`).
 *   Ocupan lugar, y a cambio no los tiene que poner nadie.
 */
ENTRY(payload_entry)

SECTIONS
{
    . = 0;
    __image_start = .;

    .entry : { *(.text.entry) }
    ASSERT(SIZEOF(.entry) <= 4096, "la entrada no entra antes del hueco de settings.rs")

    /* El hueco que llena el instalador, **siempre en el byte 4096** del archivo:
     * el que escribe ahi no tiene que buscar nada. Ver `settings.rs`. */
    .settings 4096 : { KEEP(*(.settings)) }
    ASSERT(SIZEOF(.settings) == 4096, "el hueco no mide lo que dice settings.rs")

    .text : { *(.text .text.*) }

    .rodata : {
        *(.rodata .rodata.*)
    }

    .rela.dyn : {
        __rela_start = .;
        *(.rela .rela.*)
        __rela_end = .;
    }

    /* El andamiaje de un ejecutable independiente de la posicion. No lo lee
     * nadie, y el enlazador no deja descartarlo. Va atras del codigo para que la
     * entrada siga en el byte cero. */
    .dynamic : { *(.dynamic) }
    .dynsym : { *(.dynsym) }
    .dynstr : { *(.dynstr) }
    .hash : { *(.hash) }
    .gnu.hash : { *(.gnu.hash) }

    .data : {
        *(.data .data.*)
        *(.got .got.plt)
    }

    .bss : {
        *(.bss .bss.*)
        *(COMMON)
    }
    /* Hasta donde hay que copiarlo para llevarlo a otro lado (`launch.rs`). */
    __image_end = .;

    /DISCARD/ : {
        *(.interp) *(.gnu.version*)
        *(.eh_frame*)
        *(.comment)
        *(.note*)
    }
}
