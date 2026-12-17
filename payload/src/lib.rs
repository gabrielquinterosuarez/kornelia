//! La logica del programa, separada de como se entra y se sale de el.
//!
//! Esta aparte para poder probarla en la maquina de desarrollo, sin arrancar nada.

#![no_std]

#[cfg(test)]
extern crate std;

pub mod filter;
pub mod net;
pub mod selftest;
pub mod settings;
