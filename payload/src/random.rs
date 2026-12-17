//! Numeros que nadie pueda adivinar.
//!
//! WireGuard inventa una clave en cada conexion, y si alguien pudiera adivinarla
//! leeria todo lo que pasa por el tunel. De donde sale lo impredecible lo junta
//! `entropy.rs`; aca se lo estira.
//!
//! Cada vez que se piden numeros la clave de adentro se reemplaza por otra que sale de
//! ella y no al reves: quien lea esta memoria manana no puede reconstruir lo que se uso
//! hoy.

use blake2::digest::{KeyInit, Mac};
use blake2::Blake2sMac256;

pub struct Random {
    key: [u8; 32],
}

impl Random {
    /// `seed` tiene que ser impredecible. Si no lo es, nada de lo que salga lo es.
    pub fn new(seed: [u8; 32]) -> Self {
        Self { key: seed }
    }

    /// Mezcla algo mas. No hace falta que sea impredecible, y nunca empeora lo que habia.
    pub fn stir(&mut self, more: &[u8]) {
        let mut mac = self.keyed(2);
        mac.update(more);
        self.key = mac.finalize().into_bytes().into();
    }

    pub fn fill(&mut self, out: &mut [u8]) {
        for (i, piece) in out.chunks_mut(32).enumerate() {
            let mut mac = self.keyed(1);
            mac.update(&(i as u64).to_le_bytes());
            let block: [u8; 32] = mac.finalize().into_bytes().into();
            piece.copy_from_slice(&block[..piece.len()]);
        }
        self.key = self.keyed(0).finalize().into_bytes().into();
    }

    pub fn array<const N: usize>(&mut self) -> [u8; N] {
        let mut out = [0; N];
        self.fill(&mut out);
        out
    }

    /// Para que cada uso de la clave sea una cuenta distinta.
    fn keyed(&self, what_for: u8) -> Blake2sMac256 {
        let mut mac = <Blake2sMac256 as KeyInit>::new(&self.key.into());
        mac.update(&[what_for]);
        mac
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_never_says_the_same_twice() {
        let mut a = Random::new([7; 32]);
        let first: [u8; 64] = a.array();
        let second: [u8; 64] = a.array();
        assert_ne!(first, second);
        assert_ne!(first[..32], first[32..]);
        // La misma semilla da lo mismo: por eso no se puede repetir.
        let mut b = Random::new([7; 32]);
        assert_eq!(b.array::<64>(), first);
        // Y mezclar algo la separa.
        let mut c = Random::new([7; 32]);
        c.stir(b"x");
        assert_ne!(c.array::<64>(), first);
    }
}
