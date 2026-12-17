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
//! # Por donde puede entrar
//!
//! Por dos caminos, y **no le cree a ninguno de los dos**: lo puede saltar el
//! kernel, si el programa es el blob mismo, o lo puede llamar el blob, si lo trajo
//! del disco. Pasan cosas distintas en los registros, asi que no los mira: donde
//! quedo lo averigua solo.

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
3:  and rsp, -16
    xor ebp, ebp
    call payload_main
    ud2
"#
);

#[cfg(target_arch = "aarch64")]
core::arch::global_asm!(
    r#"
    .section .text.entry, "ax"
    .global payload_entry
payload_entry:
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
3:  mov  x29, xzr
    mov  x30, xzr
    bl   payload_main
    udf  #0
"#
);
