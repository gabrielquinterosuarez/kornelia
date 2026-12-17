//! El programa que va a hacer que la maquina atienda por red sola (D31).
//!
//! Por ahora es el cimiento: entra, se comprueba a si mismo, y dice como le fue.
//! Lo que esta probado con eso es lo que no habia: un programa **compilado, con
//! bibliotecas adentro**, corriendo sin sistema operativo.
//!
//! Sirve en los dos lugares donde puede estar, y es el mismo archivo: en el disco,
//! traido por el blob (D19), o como `blob.bin`, al lado del kernel.

#![no_std]
#![no_main]

mod start;

use core::panic::PanicInfo;
use payload::selftest;
use payload::settings::{self, Settings};
use verbs::gate;

/// Lo que deja si todo lo que lleva adentro anda y nadie lo configuro.
const SOUND: u64 = 0x50_11D0;
/// Lo mismo, y ademas con lo que escribio el instalador a la vista.
const CONFIGURED: u64 = 0x50_11D1;
/// Hay algo escrito en el hueco y no se entiende.
const BAD_SETTINGS: u64 = 0xBAD7;

/// El hueco que llena el instalador. El lugar lo fija `payload.ld`.
#[used]
#[link_section = ".settings"]
static SETTINGS: [u8; settings::ROOM] = settings::EMPTY;

/// # Safety
///
/// La llama `start.rs`, una sola vez y con las direcciones ya corregidas.
#[no_mangle]
unsafe extern "C" fn payload_main(base: u64) -> ! {
    // El codigo alcanza lo suyo de a paginas: cargado en cualquier otro lado,
    // todas las direcciones darian mal, y el sintoma no se pareceria a la causa.
    if base == 0 || base % 4096 != 0 {
        gate::finish(0xBADE);
    }
    if let Err(which) = selftest::run() {
        gate::finish(which as u64);
    }
    // `black_box`: para el compilador esto es una constante que ya conoce, y la
    // usaria sin mirar la memoria. Pero el archivo lo cambiaron despues.
    match settings::read(core::hint::black_box(&SETTINGS)) {
        Settings::Missing => gate::finish(SOUND),
        Settings::Written(_) => gate::finish(CONFIGURED),
        Settings::Unreadable => gate::finish(BAD_SETTINGS),
    }
}

/// No hay por donde contar nada, asi que sale por la misma puerta con un valor
/// distinto. El arranque sigue igual (P5).
#[panic_handler]
fn panicked(_: &PanicInfo) -> ! {
    gate::finish(0xDEAD)
}
