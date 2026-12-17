//! Los numeros impredecibles que trajo el firmware (D32).
//!
//! El kernel no los usa. Los pide porque **solo el firmware sabe de donde sacarlos** en
//! una maquina cuyo procesador no trae generador, y despues de `ExitBootServices` ya no
//! hay a quien pedirselos (D25). Es el mismo caso que la pantalla o el blob.
//!
//! **Se entregan una sola vez y se borran.** Quien los recibe arma claves con ellos: si
//! quedaran aca, cualquiera que hablara con el kernel despues podria rehacer esas claves
//! y abrir lo que ya paso. Y dos que recibieran los mismos armarian las mismas.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

pub const BYTES: usize = 64;

/// Donde quedan hasta que alguien los pida.
pub struct Pool {
    bytes: UnsafeCell<[u8; BYTES]>,
    full: AtomicBool,
}

// SAFETY: los bytes se escriben antes de marcarlo lleno, y los saca uno solo: el que
// consigue cambiar la marca.
unsafe impl Sync for Pool {}

impl Pool {
    pub const fn new() -> Self {
        Self { bytes: UnsafeCell::new([0; BYTES]), full: AtomicBool::new(false) }
    }

    /// Guarda lo que escriba `write`, si dice que pudo.
    ///
    /// Todos iguales no se aceptan aunque diga que si: es lo que deja un generador roto, y
    /// creerle seria peor que no tener ninguno.
    pub fn fill(&self, write: impl FnOnce(&mut [u8; BYTES]) -> bool) -> bool {
        let mut got = [0; BYTES];
        let good = write(&mut got) && got.iter().any(|b| *b != got[0]);
        if good && !self.full.load(Ordering::Acquire) {
            // SAFETY: todavia no esta lleno, asi que nadie los esta sacando.
            unsafe { *self.bytes.get() = got };
            self.full.store(true, Ordering::Release);
        }
        forget(&mut got);
        good
    }

    pub fn is_full(&self) -> bool {
        self.full.load(Ordering::Acquire)
    }

    /// Los entrega y los borra. La segunda vez no hay nada.
    pub fn take(&self) -> Option<[u8; BYTES]> {
        if !self.full.swap(false, Ordering::AcqRel) {
            return None;
        }
        // SAFETY: solo uno consigue pasar la linea de arriba.
        let here = unsafe { &mut *self.bytes.get() };
        let out = *here;
        forget(here);
        Some(out)
    }
}

impl Default for Pool {
    fn default() -> Self {
        Self::new()
    }
}

/// Borra de verdad. Una escritura comun a memoria que nadie vuelve a leer es justo la que
/// el compilador saca.
pub fn forget(bytes: &mut [u8]) {
    for b in bytes {
        // SAFETY: es una referencia valida.
        unsafe { core::ptr::write_volatile(b, 0) };
    }
}
