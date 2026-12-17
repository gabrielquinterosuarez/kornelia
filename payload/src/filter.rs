//! Lo que no se le pasa a la pila de red.
//!
//! En una red local cualquiera puede hacerse pasar por router y anunciar lo que
//! quiera, sin clave y antes de que haya con quien autenticarse. `smoltcp` 0.14 arma
//! una direccion con lo que le anuncian y **entra en panico** si no es valida, en dos
//! casos: cuando el prefijo es de un grupo (`ff..`) y cuando dice medir mas de 128
//! bits. Un solo paquete alcanzaba para tirar el programa.
//!
//! Se frena aca y no en una copia corregida de la biblioteca: una copia hay que
//! mantenerla, y estas lineas se pueden borrar el dia que lo arreglen.

const ETHERNET: usize = 14;
const IPV6: usize = 40;

/// Si el paquete se puede pasar.
pub fn is_safe(frame: &[u8]) -> bool {
    if frame.get(12..14) != Some(&[0x86, 0xDD]) {
        return true;
    }
    let Some(&next) = frame.get(ETHERNET + 6) else { return true };
    // Con una cabecera intermedia el anuncio quedaria mas adelante, donde esto no lo
    // busca. Nada de lo que hace falta aca las usa.
    if next == 0 {
        return false;
    }
    let body = &frame[(ETHERNET + IPV6).min(frame.len())..];
    // 58 es ICMPv6, y 134 el anuncio de un router. Las opciones van desde el byte 16.
    if next != 58 || body.first() != Some(&134) {
        return true;
    }
    let mut rest = &body[16.min(body.len())..];
    while let [kind, units, ..] = *rest {
        let len = units as usize * 8;
        if len == 0 || len > rest.len() {
            return false;
        }
        // 3 es "este es el prefijo": cuanto mide, y 16 bytes despues, cual es.
        if kind == 3 && (len < 32 || rest[2] > 128 || rest[16] == 0xFF) {
            return false;
        }
        rest = &rest[len..];
    }
    true
}
