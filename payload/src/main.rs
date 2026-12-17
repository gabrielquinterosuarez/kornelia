//! El programa que va a hacer que la maquina atienda por red sola (D31).
//!
//! Por ahora consigue una direccion y escucha un puerto, **sin atender a nadie**: falta
//! la puerta, y hasta que este no se abre nada.
//!
//! Sirve en los dos lugares donde puede estar, y es el mismo archivo: en el disco,
//! traido por el blob (D19), o como `blob.bin`, al lado del kernel.

#![no_std]
#![no_main]

mod e1000;
mod launch;
mod resident;
mod start;
mod status;

use core::panic::PanicInfo;
use payload::selftest;
use payload::settings::{self, Settings};
use verbs::gate;

/// Lo que deja si todo lo que lleva adentro anda y nadie lo configuro.
const SOUND: u64 = 0x50_11D0;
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
    let written = match settings::read(core::hint::black_box(&SETTINGS)) {
        Settings::Missing => gate::finish(SOUND),
        Settings::Unreadable => gate::finish(BAD_SETTINGS),
        Settings::Written(written) => written,
    };
    // Que se entienda se mira **antes** de tomar nada: si no, quedarian un nucleo y una
    // placa reclamados para un programa que no va a arrancar.
    if settings::network(written).is_none() {
        gate::finish(BAD_SETTINGS);
    }
    match launch::launch(base) {
        // Donde va contando como le va. Es lo unico que se puede dejar dicho.
        Ok(status) => gate::finish(status),
        Err(why) => gate::finish(why as u64),
    }
}

/// No hay por donde contar nada. En la copia que atiende, volver a empezar; en el
/// programa que la lanza, salir por la misma puerta con un valor distinto, y el arranque
/// sigue igual (P5).
#[panic_handler]
fn panicked(_: &PanicInfo) -> ! {
    resident::start_over();
    gate::finish(0xDEAD)
}
