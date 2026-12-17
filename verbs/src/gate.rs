//! Las dos puertas por las que el blob habla con el kernel.
//!
//! El blob corre **sin privilegio** (D29), asi que no puede llamar a una funcion
//! del kernel ni aunque supiera donde esta. Lo que hay son dos instrucciones que
//! provocan una excepcion a proposito, y el kernel las distingue:
//!
//! - la de **servicio** dice "atendeme esto y devolveme el control", y el codigo
//!   sigue en la instruccion siguiente;
//! - la de **fin** dice "termine", con lo que quiera dejar.
//!
//! Los bytes de las dos los publica `describe exec` para que el agente no los
//! tenga horneados (P4). Aca **si** estan horneados, y es la unica forma: esto
//! es codigo maquina compilado para una arquitectura concreta, que no puede
//! preguntar nada antes de poder preguntar. Un blob de aarch64 ya sabe que es de
//! aarch64.

/// Le pide **un** verbo al kernel y sigue corriendo.
///
/// `req` son los bytes del pedido en CBOR y `out` es donde el kernel deja la
/// respuesta. Devuelve cuantos bytes ocupa, o cero si no se pudo — que incluye
/// el caso de que no entrara en `cap`.
///
/// Los cuatro argumentos van en los registros de la ABI de C **del kernel**, que
/// se compila para UEFI: en x86_64 eso es la ABI de Windows (`rcx`, `rdx`, `r8`,
/// `r9`), no la de Linux. Por eso van puestos a mano en vez de dejar que el
/// compilador los acomode: este crate se compila para bare-metal, donde
/// `extern "C"` significa la otra cosa, y el sintoma de equivocarse serian
/// cuatro punteros nulos vistos desde adentro del kernel.
#[cfg(target_arch = "x86_64")]
pub unsafe fn service(req: *const u8, len: usize, out: *mut u8, cap: usize) -> usize {
    let used: u64;
    // La ventanilla devuelve el resultado en `rax` y deja el resto como estaba.
    // Los cuatro de los argumentos se declaran pisados igual: es lo que dice la
    // ABI, y no cuesta nada no depender de mas.
    core::arch::asm!(
        "int 0x81",
        inlateout("rcx") req as u64 => _,
        inlateout("rdx") len as u64 => _,
        inlateout("r8") out as u64 => _,
        inlateout("r9") cap as u64 => _,
        lateout("rax") used,
    );
    used as usize
}

/// En aarch64 hay una sola ABI de C y los cuatro argumentos ya van en `x0`-`x3`.
/// La ventanilla preserva todo salvo `x0`, que trae el resultado.
#[cfg(target_arch = "aarch64")]
pub unsafe fn service(req: *const u8, len: usize, out: *mut u8, cap: usize) -> usize {
    let used: u64;
    core::arch::asm!(
        "svc #1",
        inlateout("x0") req as u64 => used,
        in("x1") len as u64,
        in("x2") out as u64,
        in("x3") cap as u64,
    );
    used as usize
}

/// Termina el blob, dejando `value` para que se lo pueda ver desde afuera.
///
/// El kernel informa **el primer registro** y nada mas: es lo unico que puede
/// contar sin saber que hace el blob, y alcanza para comprobar desde afuera que
/// corrio de verdad.
#[cfg(target_arch = "x86_64")]
pub fn finish(value: u64) -> ! {
    unsafe {
        core::arch::asm!(
            "int 0x80",
            in("rax") value,
            options(noreturn),
        )
    }
}

#[cfg(target_arch = "aarch64")]
pub fn finish(value: u64) -> ! {
    unsafe {
        core::arch::asm!(
            "svc #0",
            in("x0") value,
            options(noreturn),
        )
    }
}

/// El contador de la maquina. Leerlo no pide privilegio.
#[cfg(target_arch = "x86_64")]
pub fn ticks() -> u64 {
    let (low, high): (u32, u32);
    unsafe {
        core::arch::asm!("lfence", "rdtsc", out("eax") low, out("edx") high,
                         options(nomem, nostack))
    };
    (high as u64) << 32 | low as u64
}

#[cfg(target_arch = "aarch64")]
pub fn ticks() -> u64 {
    let t: u64;
    unsafe {
        core::arch::asm!("isb", "mrs {}, cntpct_el0", out(reg) t, options(nomem, nostack))
    };
    t
}

/// Que todo lo escrito hasta aca se vea, tambien desde un aparato, **antes** que lo
/// que se escriba despues.
///
/// Un aparato mira la memoria por su cuenta. Si el aviso de "hay algo nuevo" le llega
/// antes que lo nuevo, lee lo viejo. x86_64 no reordena estas dos cosas y alcanza con
/// que no las reordene el compilador; ARM si.
#[cfg(target_arch = "x86_64")]
pub fn settle() {
    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
}

#[cfg(target_arch = "aarch64")]
pub fn settle() {
    unsafe { core::arch::asm!("dsb sy", options(nostack)) };
}

/// Se rompe a proposito, para que el kernel lo vea y lo cuente.
///
/// En un nucleo propio no hay otra forma de decir "esto termino mal": volver seria
/// decir que termino bien.
#[cfg(target_arch = "x86_64")]
pub fn give_up() -> ! {
    unsafe { core::arch::asm!("ud2", options(noreturn)) }
}

#[cfg(target_arch = "aarch64")]
pub fn give_up() -> ! {
    unsafe { core::arch::asm!("udf #0", options(noreturn)) }
}

/// Deja ese rango listo para **ejecutarse**.
///
/// Lo que trajo el disco llego como datos, y hay maquinas donde el camino de
/// instrucciones no mira donde miran los datos: saltar sin esto es ejecutar lo
/// que habia antes en esa memoria. En x86_64 el hardware lo resuelve solo.
#[cfg(target_arch = "x86_64")]
pub fn make_runnable(_start: u64, _bytes: u64) {}

#[cfg(target_arch = "aarch64")]
pub fn make_runnable(start: u64, bytes: u64) {
    let ctr: u64;
    // SAFETY: el rango es memoria propia, y estas instrucciones no la cambian.
    unsafe {
        core::arch::asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack));
        let data = 4u64 << ((ctr >> 16) & 0xF);
        let code = 4u64 << (ctr & 0xF);
        let mut at = start & !(data - 1);
        while at < start + bytes {
            core::arch::asm!("dc cvau, {}", in(reg) at, options(nostack));
            at += data;
        }
        core::arch::asm!("dsb ish", options(nostack));
        let mut at = start & !(code - 1);
        while at < start + bytes {
            core::arch::asm!("ic ivau, {}", in(reg) at, options(nostack));
            at += code;
        }
        core::arch::asm!("dsb ish", "isb", options(nostack));
    }
}
