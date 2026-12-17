//! El lado del agente de los once verbos, para el codigo que corre adentro.
//!
//! Lo comparten el blob (`blob/`) y el programa que el blob trae del disco
//! (`payload/`). **No tiene dependencias y no las puede tener**: el blob no puede
//! tener GOT ni `.bss` (ver `blob/blob.ld`), y lo que se agregue aca termina
//! adentro de el.

#![no_std]

pub mod cbor;
pub mod gate;
pub mod kernel;
pub mod pcie;
