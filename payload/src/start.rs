//! Por donde entra el programa, antes de que se pueda correr Rust.
//!
//! # Por que hace falta ensamblador
//!
//! El programa se compila como si empezara en cero y recien al cargarlo se sabe
//! donde quedo. Casi todo se refiere a lo demas por distancia y eso anda en
//! cualquier lado, pero hay direcciones que tienen que estar **escritas** en
//! memoria: una tabla de funciones, un puntero a un texto. El enlazador las deja
//! anotadas, y alguien les tiene que sumar el lugar donde quedo el programa.
//!
//! Ese alguien no puede ser Rust: el compilador da por hecho que ya esta, y usa
//! esas mismas direcciones para llegar a cualquier lado.
//!
//! # Las dos entradas
//!
//! - `payload_entry`, en el byte cero. Llega por dos caminos y **no le cree a ninguno
//!   de los dos**: lo puede saltar el kernel, si el programa es el blob mismo, o lo
//!   puede llamar el blob, si lo trajo del disco. Pasan cosas distintas en los
//!   registros, asi que no los mira: donde quedo lo averigua solo.
//! - `resident_entry`, por donde entra la copia que queda atendiendo en su propio
//!   nucleo (`launch.rs`). A esta se vuelve a entrar si el programa entra en panico, y
//!   por eso vuelve a poner la pila en su lugar en vez de seguir con la que habia.
//!
//! Las dos corrigen las direcciones, y hacerlo dos veces no molesta: cada una se
//! calcula de cero y no a partir de lo que habia.

// `__image_start` es el byte cero. Cada anotacion son tres numeros de 64 bits:
// donde hay que escribir, de que tipo es, y que sumarle. De que sean todas del
// tipo mas simple —la base mas un numero— se ocupa `flatten-elf.py`, al compilar.
#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    r#"
    .section .text.entry, "ax"
    .global payload_entry
payload_entry:
    cld
    call relocate
    and rsp, -16
    xor ebp, ebp
    call payload_main
    ud2

    .global resident_entry
resident_entry:
    cld
    push rbp
    mov rbp, rsp
    call relocate
    // Lo guardado queda al fondo de la pila que puso el kernel, asi que desde un
    // panico se vuelve ahi y no a donde haya quedado.
    mov [rip + RESIDENT_STACK], rbp
1:  and rsp, -16
    call resident_main
    mov rsp, rbp
    pop rbp
    ret

    .global resident_again
resident_again:
    cld
    lea rdi, [rip + __image_start]
    mov rbp, [rip + RESIDENT_STACK]
    mov rsp, rbp
    jmp 1b

relocate:
    lea rdi, [rip + __image_start]
    lea rsi, [rip + __rela_start]
    lea rdx, [rip + __rela_end]
2:  cmp rsi, rdx
    jae 3f
    mov rax, [rsi]
    mov rcx, [rsi + 16]
    add rcx, rdi
    mov [rdi + rax], rcx
    add rsi, 24
    jmp 2b
3:  ret
"#
);

#[cfg(target_arch = "aarch64")]
core::arch::global_asm!(
    r#"
    .section .text.entry, "ax"
    .global payload_entry
payload_entry:
    bl   relocate
    mov  x29, xzr
    mov  x30, xzr
    bl   payload_main
    udf  #0

    .global resident_entry
resident_entry:
    stp  x29, x30, [sp, #-16]!
    mov  x29, sp
    bl   relocate
    // Lo guardado queda al fondo de la pila que puso el kernel, asi que desde un
    // panico se vuelve ahi y no a donde haya quedado.
    adrp x3, RESIDENT_STACK
    str  x29, [x3, :lo12:RESIDENT_STACK]
1:  bl   resident_main
    ldp  x29, x30, [sp], #16
    ret

    .global resident_again
resident_again:
    adrp x0, __image_start
    add  x0, x0, :lo12:__image_start
    adrp x3, RESIDENT_STACK
    ldr  x29, [x3, :lo12:RESIDENT_STACK]
    mov  sp, x29
    b    1b

relocate:
    adrp x0, __image_start
    add  x0, x0, :lo12:__image_start
    adrp x1, __rela_start
    add  x1, x1, :lo12:__rela_start
    adrp x2, __rela_end
    add  x2, x2, :lo12:__rela_end
2:  cmp  x1, x2
    b.hs 3f
    ldr  x3, [x1]
    ldr  x4, [x1, #16]
    add  x4, x4, x0
    str  x4, [x0, x3]
    add  x1, x1, #24
    b    2b
3:  ret
"#
);

/// Donde estaba la pila al entrar la copia residente.
#[no_mangle]
static mut RESIDENT_STACK: u64 = 0;

extern "C" {
    static __image_start: u8;
    static __image_end: u8;
    fn resident_entry();
    /// Vuelve a empezar la copia residente, con la pila limpia.
    pub fn resident_again() -> !;
}

/// Cuanto mide el programa en memoria, con sus ceros.
pub fn image_bytes() -> u64 {
    (&raw const __image_end as u64) - (&raw const __image_start as u64)
}

/// En que byte esta la segunda entrada.
pub fn resident_offset() -> u64 {
    resident_entry as *const () as u64 - (&raw const __image_start as u64)
}
