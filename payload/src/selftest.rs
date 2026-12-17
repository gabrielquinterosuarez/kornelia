//! Se comprueba a si mismo antes de hacer nada.
//!
//! Un cifrado que calcula mal no se ve roto: se ve como una clave que no sirve, o
//! peor, como una que anda. Asi que antes de abrirle la puerta a nadie se hacen
//! cuentas cuyo resultado ya se conoce, que son las que publican los estandares.
//!
//! Y de paso comprueba el cargado: si las direcciones no se hubieran corregido, o
//! los ceros no estuvieran en cero, esto es lo primero que lo nota.

use blake2::{Blake2s256, Digest};
use chacha20poly1305::{aead::AeadInOut, ChaCha20Poly1305, KeyInit};
use core::hint::black_box;
use core::sync::atomic::{AtomicU64, Ordering};

/// Que fue lo que no dio. El numero es lo que se ve desde afuera.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u64)]
pub enum Broken {
    /// Las direcciones escritas en memoria no apuntan a donde tienen que apuntar.
    Addresses = 0xBAD1,
    /// Una variable que tenia que arrancar en cero no arranco en cero.
    Zeroes = 0xBAD2,
    /// BLAKE2s, con lo que se resumen los mensajes.
    Hash = 0xBAD3,
    /// X25519, con lo que las dos puntas acuerdan una clave.
    Agreement = 0xBAD4,
    /// ChaCha20-Poly1305, con lo que se cifra y se firma.
    Cipher = 0xBAD5,
    /// Lo mismo, pero lo que fallo es **rechazar** un mensaje tocado.
    Forgery = 0xBAD6,
}

pub fn run() -> Result<(), Broken> {
    addresses()?;
    zeroes()?;
    hash()?;
    agreement()?;
    cipher()
}

fn one() -> u64 {
    1
}
fn two() -> u64 {
    2
}

/// Una tabla de funciones y una de textos: las dos son direcciones **escritas en
/// memoria**, que es justo lo que hay que corregir al arrancar.
static CALLS: [fn() -> u64; 2] = [one, two];
static TEXTS: [&str; 2] = ["left", "right"];

fn addresses() -> Result<(), Broken> {
    // `black_box` para que el compilador no resuelva la cuenta el solo y la prueba
    // termine sin haber mirado la memoria.
    let calls = black_box(&CALLS);
    let texts = black_box(&TEXTS);
    if calls[0]() + calls[1]() != 3 || texts[0] != "left" || texts[1] != "right" {
        return Err(Broken::Addresses);
    }
    Ok(())
}

/// Ceros que nadie escribio en el codigo.
static UNTOUCHED: [AtomicU64; 64] = [const { AtomicU64::new(0) }; 64];

fn zeroes() -> Result<(), Broken> {
    for cell in black_box(&UNTOUCHED) {
        if cell.load(Ordering::Relaxed) != 0 {
            return Err(Broken::Zeroes);
        }
    }
    // Y que se pueda escribir, con la ultima que es la que cae mas lejos.
    UNTOUCHED[63].store(7, Ordering::Relaxed);
    let kept = black_box(&UNTOUCHED)[63].swap(0, Ordering::Relaxed);
    if kept != 7 {
        return Err(Broken::Zeroes);
    }
    Ok(())
}

/// RFC 7693, apendice B.
fn hash() -> Result<(), Broken> {
    const WANT: [u8; 32] = [
        0x50, 0x8C, 0x5E, 0x8C, 0x32, 0x7C, 0x14, 0xE2, 0xE1, 0xA7, 0x2B, 0xA3, 0x4E, 0xEB, 0x45,
        0x2F, 0x37, 0x45, 0x8B, 0x20, 0x9E, 0xD6, 0x3A, 0x29, 0x4D, 0x99, 0x9B, 0x4C, 0x86, 0x67,
        0x59, 0x82,
    ];
    if Blake2s256::digest(black_box(b"abc")).as_slice() != WANT {
        return Err(Broken::Hash);
    }
    Ok(())
}

/// RFC 7748, seccion 6.1: las dos puntas tienen que llegar al mismo secreto, y a
/// uno que ya se conoce.
fn agreement() -> Result<(), Broken> {
    const ALICE: [u8; 32] = [
        0x77, 0x07, 0x6D, 0x0A, 0x73, 0x18, 0xA5, 0x7D, 0x3C, 0x16, 0xC1, 0x72, 0x51, 0xB2, 0x66,
        0x45, 0xDF, 0x4C, 0x2F, 0x87, 0xEB, 0xC0, 0x99, 0x2A, 0xB1, 0x77, 0xFB, 0xA5, 0x1D, 0xB9,
        0x2C, 0x2A,
    ];
    const BOB: [u8; 32] = [
        0x5D, 0xAB, 0x08, 0x7E, 0x62, 0x4A, 0x8A, 0x4B, 0x79, 0xE1, 0x7F, 0x8B, 0x83, 0x80, 0x0E,
        0xE6, 0x6F, 0x3B, 0xB1, 0x29, 0x26, 0x18, 0xB6, 0xFD, 0x1C, 0x2F, 0x8B, 0x27, 0xFF, 0x88,
        0xE0, 0xEB,
    ];
    const SHARED: [u8; 32] = [
        0x4A, 0x5D, 0x9D, 0x5B, 0xA4, 0xCE, 0x2D, 0xE1, 0x72, 0x8E, 0x3B, 0xF4, 0x80, 0x35, 0x0F,
        0x25, 0xE0, 0x7E, 0x21, 0xC9, 0x47, 0xD1, 0x9E, 0x33, 0x76, 0xF0, 0x9B, 0x3C, 0x1E, 0x16,
        0x17, 0x42,
    ];
    use x25519_dalek::{PublicKey, StaticSecret};
    let alice = StaticSecret::from(black_box(ALICE));
    let bob = StaticSecret::from(black_box(BOB));
    let here = alice.diffie_hellman(&PublicKey::from(&bob));
    let there = bob.diffie_hellman(&PublicKey::from(&alice));
    if here.as_bytes() != &SHARED || there.as_bytes() != &SHARED {
        return Err(Broken::Agreement);
    }
    Ok(())
}

/// RFC 8439, seccion 2.8.2.
fn cipher() -> Result<(), Broken> {
    const TEXT: &[u8; 114] = b"Ladies and Gentlemen of the class of '99: If I could offer you \
only one tip for the future, sunscreen would be it.";
    const ALONGSIDE: [u8; 12] =
        [0x50, 0x51, 0x52, 0x53, 0xC0, 0xC1, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7];
    const NONCE: [u8; 12] = [7, 0, 0, 0, 0x40, 0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47];
    const TAG: [u8; 16] = [
        0x1A, 0xE1, 0x0B, 0x59, 0x4F, 0x09, 0xE2, 0x6A, 0x7E, 0x90, 0x2E, 0xCB, 0xD0, 0x60, 0x06,
        0x91,
    ];
    const FIRST: [u8; 8] = [0xD3, 0x1A, 0x8D, 0x34, 0x64, 0x8E, 0x60, 0xDB];

    let key: [u8; 32] = core::array::from_fn(|i| 0x80 + i as u8);
    let cipher = ChaCha20Poly1305::new(&black_box(key).into());
    let mut text = *TEXT;
    let tag = cipher
        .encrypt_inout_detached(&NONCE.into(), &ALONGSIDE, text.as_mut_slice().into())
        .map_err(|_| Broken::Cipher)?;
    if tag.as_slice() != TAG || text[..8] != FIRST {
        return Err(Broken::Cipher);
    }

    // Con un solo bit cambiado **tiene** que rechazarlo: que abra lo bueno no dice
    // nada de si cierra lo malo, y lo segundo es para lo que esta.
    let mut touched = text;
    touched[50] ^= 1;
    let opened =
        cipher.decrypt_inout_detached(&NONCE.into(), &ALONGSIDE, touched.as_mut_slice().into(), &tag);
    if opened.is_ok() {
        return Err(Broken::Forgery);
    }
    cipher
        .decrypt_inout_detached(&NONCE.into(), &ALONGSIDE, text.as_mut_slice().into(), &tag)
        .map_err(|_| Broken::Cipher)?;
    if &text != TEXT {
        return Err(Broken::Cipher);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn everything_it_carries_works() {
        assert_eq!(super::run(), Ok(()));
    }
}
