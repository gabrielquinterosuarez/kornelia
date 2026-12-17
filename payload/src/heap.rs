//! De donde saca memoria `snow`.
//!
//! Pide pocas cosas, chicas y por poco tiempo: unas cuantas por conexion. Asi que son
//! lugares todos iguales y una marca de cual esta ocupado. No se puede fragmentar, y si se
//! acaban es un panico, que vuelve a empezar (`resident.rs`).
//!
//! Lo que se devuelve **se borra**: por ahi pasan claves.

use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::{AtomicU64, AtomicU8, Ordering};

/// Cuanto mide cada lugar. Lo mas grande que pide `snow` entra de sobra.
const SLOT: usize = 512;
const SLOTS: usize = 256;
/// Cuanta memoria hay que darle.
pub const BYTES: usize = SLOT * SLOTS;

pub struct Heap {
    /// Donde empiezan los lugares. Cero es que todavia no hay.
    at: AtomicU64,
    used: [AtomicU8; SLOTS],
}

#[global_allocator]
pub static HEAP: Heap = Heap { at: AtomicU64::new(0), used: [const { AtomicU8::new(0) }; SLOTS] };

impl Heap {
    /// Empieza de cero en esa memoria, y olvida todo lo que hubiera.
    ///
    /// # Safety
    ///
    /// Son `BYTES` bytes de nadie mas, alineados a `SLOT`, y nada de lo que se haya
    /// entregado antes se vuelve a usar.
    pub unsafe fn open(&self, at: u64) {
        for one in &self.used {
            one.store(0, Ordering::Relaxed);
        }
        self.at.store(at, Ordering::Relaxed);
    }
}

// SAFETY: un lugar es de quien consigue marcarlo, y no se entrega nada que no entre.
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let at = self.at.load(Ordering::Relaxed);
        if at == 0 || layout.size() > SLOT || layout.align() > SLOT {
            return core::ptr::null_mut();
        }
        for (i, one) in self.used.iter().enumerate() {
            if one.swap(1, Ordering::Acquire) == 0 {
                return (at as usize + i * SLOT) as *mut u8;
            }
        }
        core::ptr::null_mut()
    }

    unsafe fn dealloc(&self, what: *mut u8, _: Layout) {
        let i = (what as usize - self.at.load(Ordering::Relaxed) as usize) / SLOT;
        for b in 0..SLOT {
            what.add(b).write_volatile(0);
        }
        self.used[i].store(0, Ordering::Release);
    }
}
