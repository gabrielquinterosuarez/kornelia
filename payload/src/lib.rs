//! La logica del programa, separada de como se entra y se sale de el.
//!
//! Esta aparte para poder probarla en la maquina de desarrollo, sin arrancar nada.

#![no_std]

extern crate alloc;
#[cfg(test)]
extern crate std;

pub mod drivers;
pub mod filter;
pub mod inside;
pub mod net;
pub mod random;
pub mod relay;
pub mod selftest;
pub mod settings;
pub mod store;
pub mod tunnel;
