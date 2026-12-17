//! Tocar memoria que la maquina puede rechazar, sin morirse en el intento (P5).
//!
//! # Que problema resuelve
//!
//! `mem.read` y `mem.write` pueden apuntar al registro de un dispositivo, y un
//! dispositivo **puede rechazar el acceso**: un registro que solo acepta cuatro
//! bytes, leido de a uno, es un acceso invalido. En x86_64 eso devuelve ceros y
//! sigue; en aarch64 el bus lo rechaza con un abort y la maquina queda muda.
//!
//! Y ese acceso lo hace el **kernel**, en el camino del protocolo. Durante un
//! `exec` un fault vuelve como dato porque hay un punto de recuperacion armado;
//! aca no habia ninguno, asi que el agente podia quedarse sin cordon con un
//! pedido legitimo — justo lo que D5 y D17 dicen que no puede pasar.
//!
//! # Como
//!
//! Con la misma maquinaria de `exec`, usada afuera de `exec`: se arma el punto
//! de recuperacion en el bloque de este nucleo, se hace **un** acceso, y se
//! desarma. Si la maquina lo rechaza, el handler desvia el regreso al punto de
//! recuperacion igual que haria con codigo del agente.
//!
//! La ventana armada es de una sola instruccion, a proposito: cuanto mas corta,
//! menos posibilidades de que capture un fault que no era el que se esperaba.

core::arch::global_asm!(
    r#"
.section .text
.globl guarded_access

// rdi = direccion, rsi = ancho en bytes, rdx = puntero al valor, rcx != 0 si
// escribe. Devuelve 0 si el acceso ocurrio, 1 si la maquina lo rechazo.
//
// `extern "sysv64"` del lado de Rust, y el bloque de este nucleo se alcanza por
// `gs:` con los offsets de `PerCpu`, verificados al compilar.
guarded_access:
    // Guardar el punto de recuperacion que ya hubiera armado, porque **puede
    // haberlo**: el blob pide verbos desde adentro de un `exec` (D19), y ese
    // `exec` tiene el suyo. Pisarlo y despues borrarlo dejaba al blob sin forma
    // de volver —su `int 0x80` veia "no hay exec en curso" y hacia `iretq`— y
    // encima sin red ante un fault, que es P5 roto en el unico lugar donde el
    // agente no puede mirar. El sintoma no se parece en nada a la causa: una
    // instruccion invalida, en el `ud2` que el compilador pone despues de algo
    // que no deberia volver nunca.
    mov rax, gs:[0]
    push rax
    mov rax, gs:[8]
    push rax
    mov rax, gs:[16]
    push rax

    lea rax, [rip + guarded_recovery]
    mov gs:[8], rax                    // rip: adonde volver si falla
    mov gs:[16], rsp
    mov qword ptr gs:[0], 1            // armado

    test rcx, rcx
    jnz guarded_store

    cmp rsi, 1
    je guarded_load1
    cmp rsi, 2
    je guarded_load2
    cmp rsi, 4
    je guarded_load4
    mov rax, [rdi]
    jmp guarded_loaded
guarded_load1:
    movzx rax, byte ptr [rdi]
    jmp guarded_loaded
guarded_load2:
    movzx rax, word ptr [rdi]
    jmp guarded_loaded
guarded_load4:
    mov eax, [rdi]
guarded_loaded:
    mov [rdx], rax
    jmp guarded_done

guarded_store:
    mov rax, [rdx]
    cmp rsi, 1
    je guarded_store1
    cmp rsi, 2
    je guarded_store2
    cmp rsi, 4
    je guarded_store4
    mov [rdi], rax
    jmp guarded_done
guarded_store1:
    mov [rdi], al
    jmp guarded_done
guarded_store2:
    mov [rdi], ax
    jmp guarded_done
guarded_store4:
    mov [rdi], eax

guarded_done:
    xor rax, rax
    jmp guarded_restore

guarded_recovery:
    // Aca aterriza el `iretq` del handler. La pila se recupera del bloque
    // porque el acceso pudo haber entrado por una pila de excepcion, y queda
    // apuntando justo a los tres valores que se guardaron al entrar.
    mov rsp, gs:[16]
    mov rax, 1

guarded_restore:
    // Devolver el punto de recuperacion anterior tal cual estaba, en vez de
    // dejarlo en cero. Los dos caminos pasan por aca.
    pop rcx
    mov gs:[16], rcx
    pop rcx
    mov gs:[8], rcx
    pop rcx
    mov gs:[0], rcx
    ret

.globl guarded_call
// rdi = a donde saltar, rsi != 0 si va con los timbres abiertos. Devuelve 0 si
// volvio, 1 si fallo o lo cortaron.
//
// El mismo punto de recuperacion, pero alrededor de una llamada: es para los
// handlers del agente, que corren con privilegio y en medio de cualquier cosa.
// Como ese codigo puede fallar en cualquier lado, aca si hay que guardar los
// registros que la convencion le prohibe pisar.
guarded_call:
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    mov rax, gs:[0]
    push rax
    mov rax, gs:[8]
    push rax
    mov rax, gs:[16]
    push rax

    lea rax, [rip + guarded_call_recovery]
    mov gs:[8], rax
    mov gs:[16], rsp
    mov qword ptr gs:[0], 1

    // Nueve valores y la direccion de vuelta son 80 bytes: la pila ya esta
    // alineada a 16 para la llamada.
    //
    // Los timbres se abren recien aca, con el punto de recuperacion armado: un corte
    // que entre antes encontraria el de quien esto interrumpio.
    test rsi, rsi
    jz 1f
    sti
1:  call rdi
    cli
    xor eax, eax
    jmp guarded_call_restore

guarded_call_recovery:
    cli
    mov rsp, gs:[16]
    mov eax, 1

guarded_call_restore:
    cld
    pop rcx
    mov gs:[16], rcx
    pop rcx
    mov gs:[8], rcx
    pop rcx
    mov gs:[0], rcx
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbx
    pop rbp
    ret
"#
);

extern "sysv64" {
    fn guarded_access(addr: u64, width: u64, value: *mut u64, write: u64) -> u64;
    fn guarded_call(entry: u64, open: u64) -> u64;
}

/// Llama a un handler del agente. `false` si su codigo fallo; el detalle queda
/// donde queda cualquier fault.
///
/// # Safety
///
/// `entry` tiene que estar mapeada y ser ejecutable con privilegio.
///
/// Con `open`, mientras corre entran las interrupciones **mas prioritarias** que la
/// que se esta atendiendo: es lo que deja llegar al reloj que la corta.
pub unsafe fn call(entry: u64, open: bool) -> bool {
    guarded_call(entry, open as u64) == 0
}

/// Lee `width` bytes. `None` si la maquina rechazo el acceso.
///
/// El detalle de por que lo rechazo queda donde queda cualquier fault, y se
/// pide con `Platform::last_fault`: un acceso rechazado es un fault como
/// cualquier otro, y tener dos caminos para contar lo mismo seria tener dos
/// formatos que se van separando.
///
/// # Safety
///
/// `addr` tiene que estar mapeada y alineada a `width`. Que el aparato del otro
/// lado acepte el acceso **no** hace falta: de eso se trata.
pub unsafe fn read(addr: u64, width: u64) -> Option<u64> {
    let mut value = 0u64;
    (guarded_access(addr, width, &mut value, 0) == 0).then_some(value)
}

/// Escribe `width` bytes. `false` si la maquina rechazo el acceso.
///
/// # Safety
///
/// Lo mismo que `read`.
pub unsafe fn write(addr: u64, width: u64, mut value: u64) -> bool {
    guarded_access(addr, width, &mut value, 1) == 0
}
