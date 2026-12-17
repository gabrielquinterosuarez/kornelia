//! UART PL011. El cordón umbilical (D5) del lado ARM.
//!
//! A diferencia de x86, ARM no tiene puertos de E/S: los registros del UART son
//! memoria (MMIO). Y la dirección no es fija por arquitectura sino **por
//! placa**, así que no se puede saber sin preguntarle a la máquina.
//!
//! El firmware UEFI ya lo dejó configurado, así que no hace falta init.
//!
//! # La dirección la dice la máquina, o no hay
//!
//! Antes había una horneada —la de la máquina de prueba— para poder hablar antes
//! de leer ninguna tabla. Pero en otra placa ahí hay otra cosa, o nada, y la
//! primera letra del arranque ya la escribía: el kernel moría sin haber dicho ni
//! eso. La tabla se lee antes del primer byte, y si la máquina no dice dónde está
//! su puerto, este cable no existe y queda la pantalla (P4).

/// Dónde están sus registros. Cero: no hay.
static mut BASE: u64 = 0;

/// Si la dirección en uso es la que informó la máquina.
static mut FROM_MACHINE: bool = false;

/// Dónde están los registros del UART ahora mismo.
pub fn base() -> u64 {
    unsafe { BASE }
}

/// Si la dirección en uso salió de la máquina.
///
/// Se publica porque es la diferencia entre "anda" y "anda **porque la máquina
/// dijo dónde**", que es lo único que hace que ande en otra placa (P4).
pub fn from_machine() -> bool {
    unsafe { FROM_MACHINE }
}

/// Se muda a la dirección que informó la máquina.
///
/// Si esa dirección fuera mala, el cordón se pierde acá mismo — por eso quien
/// llama comprueba antes que sea alcanzable, y por eso este es el último
/// momento en que todavía se puede avisar por la vieja.
///
/// # Safety
///
/// `addr` tiene que ser la ventana de registros de un PL011, mapeada como
/// memoria de dispositivo.
pub unsafe fn move_to(addr: u64) {
    BASE = addr;
    FROM_MACHINE = true;
}

fn reg(off: usize) -> usize {
    base() as usize + off
}

const UARTDR: usize = 0x00; // dato
const UARTFR: usize = 0x18; // banderas

const UARTIMSC: usize = 0x38; // que interrupciones estan permitidas
const UARTICR: usize = 0x44; // limpiar interrupciones

const DR_OVERRUN: u32 = 1 << 11; // se perdieron bytes antes de este
const DR_BREAK: u32 = 1 << 10; // no es un byte: cortaron la línea
/// Cuánto se espera a que haya lugar para un byte. Un puerto que el firmware dejó
/// apagado no vacía nunca su cola, y esperarlo para siempre es no arrancar.
const SPINS: u32 = 10_000_000;

const IMSC_RXIM: u32 = 1 << 4; // llego un byte
const IMSC_RTIM: u32 = 1 << 6; // llego algo y dejo de llegar (cola a medias)

const FR_RXFE: u32 = 1 << 4; // cola de recepción vacía
const FR_TXFF: u32 = 1 << 5; // cola de transmisión llena

pub fn write_byte(b: u8) {
    if base() == 0 {
        return;
    }
    unsafe {
        let mut spins = 0;
        while core::ptr::read_volatile(reg(UARTFR) as *const u32) & FR_TXFF != 0 {
            spins += 1;
            if spins > SPINS {
                return;
            }
            core::hint::spin_loop();
        }
        core::ptr::write_volatile(reg(UARTDR) as *mut u32, b as u32);
    }
}

/// Le dice al UART que levante la mano cuando llegue un byte.
///
/// Se piden las dos: "llego un byte" y "llego algo y dejo de llegar". La segunda
/// hace falta porque el UART junta bytes en una cola y avisa cuando se llena;
/// sin ella, un pedido que no llene la cola se quedaria esperando a un byte que
/// no va a venir.
pub fn enable_rx_interrupt() {
    unsafe { core::ptr::write_volatile(reg(UARTIMSC) as *mut u32, IMSC_RXIM | IMSC_RTIM) };
}

/// Baja la mano del UART. Se llama antes de vaciar la cola.
pub fn clear_rx_interrupt() {
    unsafe { core::ptr::write_volatile(reg(UARTICR) as *mut u32, IMSC_RXIM | IMSC_RTIM) };
}

/// Levanta un byte si hay alguno esperando. No bloquea.
///
/// El registro de datos es de 32 bits, pero solo los 8 de abajo son el byte. De
/// los de arriba, que dicen cosas de la línea, se miran dos: que se perdieron bytes
/// —un pedido incompleto sin ese número es un misterio— y que cortaron a propósito.
pub fn read_byte() -> Option<u8> {
    if base() == 0 {
        return None;
    }
    unsafe {
        loop {
            if core::ptr::read_volatile(reg(UARTFR) as *const u32) & FR_RXFE != 0 {
                return None;
            }
            let d = core::ptr::read_volatile(reg(UARTDR) as *const u32);
            if d & DR_OVERRUN != 0 {
                kernel_core::serial::missed();
            }
            if d & DR_BREAK != 0 {
                // Viene en la cola como un cero con esta marca. El cero no se
                // entrega: nadie lo mandó.
                kernel_core::serial::start_over();
                continue;
            }
            return Some(d as u8);
        }
    }
}
