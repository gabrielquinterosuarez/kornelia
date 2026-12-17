//! El hueco donde el instalador escribe las claves y la red (D31).
//!
//! El programa se compila **una vez** y sale igual para todos. Lo que cambia de
//! una maquina a otra —que claves entran, que direccion tiene— va en este hueco,
//! que esta siempre en el mismo lugar del archivo: instalar es escribir unos bytes
//! ahi, no compilar. Por eso el instalador puede ser un script o una pagina.
//!
//! El largo del archivo no cambia, y nada de lo demas se mueve.
//!
//! ```text
//!   0  "KORNELIA-CONFIG\0"
//!  16  version, 32 bits
//!  20  cuantos bytes hay escritos; cero es "todavia no lo configuro nadie"
//!  24  lo escrito
//! ```

/// En que byte del archivo esta. Lo hace cumplir `payload.ld`.
pub const OFFSET: usize = 4096;
/// Cuanto mide entero.
pub const ROOM: usize = 4096;
/// Con que se reconoce. El que escribe **tiene** que comprobarlo antes.
pub const MAGIC: [u8; 16] = *b"KORNELIA-CONFIG\0";
pub const VERSION: u32 = 1;
const HEADER: usize = 24;

/// El hueco como sale de compilar: con la marca, y vacio.
pub const EMPTY: [u8; ROOM] = {
    let mut slot = [0; ROOM];
    let mut i = 0;
    while i < MAGIC.len() {
        slot[i] = MAGIC[i];
        i += 1;
    }
    let version = VERSION.to_le_bytes();
    let mut i = 0;
    while i < version.len() {
        slot[16 + i] = version[i];
        i += 1;
    }
    slot
};

#[derive(Debug, PartialEq, Eq)]
pub enum Settings<'a> {
    /// No lo configuro nadie. **Sin esto la red no se abre**: una maquina sin
    /// clave es una maquina de cualquiera.
    Missing,
    /// Hay algo escrito que esta version no entiende. Tampoco se abre, y se
    /// distingue de lo anterior porque el arreglo es otro.
    Unreadable,
    Written(&'a [u8]),
}

pub fn read(slot: &[u8]) -> Settings<'_> {
    if slot.len() < HEADER || slot[..16] != MAGIC {
        return Settings::Unreadable;
    }
    let word = |at: usize| u32::from_le_bytes([slot[at], slot[at + 1], slot[at + 2], slot[at + 3]]);
    if word(16) != VERSION {
        return Settings::Unreadable;
    }
    match word(20) as usize {
        0 => Settings::Missing,
        used => match slot[HEADER..].get(..used) {
            Some(written) => Settings::Written(written),
            None => Settings::Unreadable,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_untouched_slot_is_not_a_configured_one() {
        assert_eq!(read(&EMPTY), Settings::Missing);
    }

    #[test]
    fn what_the_installer_writes_is_what_is_read() {
        let mut slot = EMPTY;
        slot[20] = 3;
        slot[24..27].copy_from_slice(b"key");
        assert_eq!(read(&slot), Settings::Written(b"key"));
        // Justo lleno todavia vale; un byte mas ya se sale.
        slot[20..24].copy_from_slice(&((ROOM - HEADER) as u32).to_le_bytes());
        assert!(matches!(read(&slot), Settings::Written(w) if w.len() == ROOM - HEADER));
        slot[20..24].copy_from_slice(&((ROOM - HEADER + 1) as u32).to_le_bytes());
        assert_eq!(read(&slot), Settings::Unreadable);
        slot[20..24].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(read(&slot), Settings::Unreadable);
    }

    #[test]
    fn a_slot_that_is_not_understood_is_not_an_empty_one() {
        let mut other_version = EMPTY;
        other_version[16] = 2;
        assert_eq!(read(&other_version), Settings::Unreadable);
        let mut no_magic = EMPTY;
        no_magic[0] = 0;
        assert_eq!(read(&no_magic), Settings::Unreadable);
        assert_eq!(read(&[]), Settings::Unreadable);
    }
}
