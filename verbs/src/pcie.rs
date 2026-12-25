//! Recorrer el bus para encontrar un aparato.
//!
//! El kernel publica **donde preguntar**, no que hay conectado (D4): el que recorre
//! es el agente.

use crate::kernel::{Bus, Session};

/// Cuanto ocupa la ventana de configuracion de un bus.
const BUS_WINDOW: u64 = 1 << 20;

/// Que se busca.
pub struct Wanted<'a> {
    /// Que **hace** el aparato: clase, subclase e interfaz, en un numero.
    pub class: u32,
    /// Y que modelo es, cuando saber lo que hace no alcanza: dispositivo arriba y
    /// fabricante abajo, como vienen juntos en el registro. Vacio es cualquiera.
    pub models: &'a [u32],
}

/// Un aparato encontrado.
pub struct Found {
    /// Como lo nombra el bus. Es lo que pide `dma.allow`.
    pub bdf: u64,
    /// Donde estan sus registros.
    pub window: u64,
    /// Que modelo es: dispositivo arriba y fabricante abajo.
    pub model: u32,
    /// Su pagina de configuracion.
    pub config: u64,
}

/// El primero que sea lo que se busca, ya prendido.
pub fn find<const R: usize>(
    k: &mut Session<R>,
    pcie: &Bus,
    wanted: &Wanted<'_>,
) -> Option<Found> {
    let mut first = None;
    each(k, pcie, wanted, |found| {
        first = Some(found);
        false
    });
    first
}

/// Recorre PCIe y entrega los que sean lo que se busca, ya prendidos, hasta que el que los
/// recibe diga que no quiere mas.
///
/// **No alcanza con mirar el primer bus.** En una maquina de verdad los aparatos
/// suelen colgar de un puente, en un bus propio, y en el cero no hay ninguno. Se empieza
/// por el primero y cada puente que aparece suma el que tiene del otro lado.
///
/// Y si asi no aparece ninguno, los demas. Una maquina grande tiene **varias raices**, y a
/// las otras no se llega por ningun puente de esta: cuales son lo dice ACPI en un
/// lenguaje que no se interpreta, asi que se miran todos. Cuesta, y por eso va
/// segundo.
pub fn each<const R: usize>(
    k: &mut Session<R>,
    pcie: &Bus,
    wanted: &Wanted<'_>,
    mut take: impl FnMut(Found) -> bool,
) {
    // Que buses falta mirar, un bit cada uno. Cuatro numeros y no un arreglo: son
    // 256 bits, y poner un arreglo en cero puede terminar en un `memset`, que en
    // un blob no existe.
    let (mut b0, mut b1, mut b2, mut b3) = (0u64, 0u64, 0u64, 0u64);
    let mark = |words: (&mut u64, &mut u64, &mut u64, &mut u64), bus: u64| {
        let bit = 1u64 << (bus % 64);
        match bus / 64 {
            0 => *words.0 |= bit,
            1 => *words.1 |= bit,
            2 => *words.2 |= bit,
            _ => *words.3 |= bit,
        }
    };
    mark((&mut b0, &mut b1, &mut b2, &mut b3), pcie.first);

    let mut bus = pcie.first;
    let mut everywhere = false;
    let mut any = false;
    loop {
        if bus > pcie.last {
            if everywhere || any {
                return;
            }
            everywhere = true;
            bus = pcie.first;
        }
        let word = match bus / 64 {
            0 => b0,
            1 => b1,
            2 => b2,
            _ => b3,
        };
        // En la segunda vuelta, justo los que la primera salteo.
        if (word & (1 << (bus % 64)) == 0) != everywhere {
            bus += 1;
            continue;
        }
        let at = pcie.base + (bus - pcie.first) * BUS_WINDOW;
        let Some(cfg) = k.claim_at(at, BUS_WINDOW) else { return };
        let mut slot = 0u64; // dispositivo y funcion juntos
        while slot < 256 {
            let at = slot << 12;
            // Un lugar vacio del bus se lee como todos unos: no hay nadie que
            // conteste y el bus devuelve eso en vez de fallar.
            let who = k.read_u32(cfg.handle, at).unwrap_or(0xFFFF_FFFF);
            if who == 0xFFFF_FFFF || who == 0 {
                // Sin la funcion cero no hay ninguna de las otras.
                slot += if slot % 8 == 0 { 8 } else { 1 };
                continue;
            }
            let class = k.read_u32(cfg.handle, at + 8).unwrap_or(0) >> 8;
            let header = k.read_u32(cfg.handle, at + 12).unwrap_or(0) >> 16;

            if class == wanted.class && is_one_of(who, wanted.models) {
                // Que responda a accesos de memoria y que pueda ser maestro del
                // bus: sin lo segundo no puede leer lo que se le deja en RAM.
                k.write_u16(cfg.handle, at + 4, 0x0006);
                let config = pcie.base + (bus - pcie.first) * BUS_WINDOW + at;
                if let Some(window) = bar0(k, cfg.handle, at) {
                    any = true;
                    if !take(Found { bdf: bus << 8 | slot, window, model: who, config }) {
                        k.release(cfg.handle);
                        return;
                    }
                }
            }
            if header & 0x7F == 1 {
                // Un puente: del otro lado hay un bus, y su numero lo dice el.
                let next = k.read_u32(cfg.handle, at + 0x18).unwrap_or(0) >> 8 & 0xFF;
                if next as u64 > bus && !everywhere {
                    mark((&mut b0, &mut b1, &mut b2, &mut b3), next as u64);
                }
            }
            // El bit 7 del encabezado dice si tiene mas funciones.
            slot += if slot % 8 == 0 && header & 0x80 == 0 { 8 } else { 1 };
        }
        // La ventana de configuracion se devuelve siempre: encontrar o no
        // encontrar no cambia que se la habia pedido prestada.
        k.release(cfg.handle);
        bus += 1;
    }
}

/// Una ventana de un aparato: donde esta y cuanto mide. Cero es que no hay.
#[derive(Clone, Copy, Default)]
pub struct Window {
    pub start: u64,
    pub bytes: u64,
    /// Si es de puertos de entrada y salida, y no de memoria.
    pub ports: bool,
}

/// Todas las ventanas de un aparato, por la pagina de configuracion que se reclamo.
///
/// Cuanto mide cada una no esta escrito en ningun lado: se le escribe todo unos y se mira
/// que bits se quedaron. Mientras tanto la direccion es cualquiera, asi que se lo apaga.
pub fn windows<const R: usize>(k: &mut Session<R>, config: u64) -> Option<[Window; 6]> {
    let mut out = [Window::default(); 6];
    let command = k.read_reg(config, 4, 2)?;
    k.write_reg(config, 4, command & !3, 2)?;
    let mut i = 0;
    while i < 6 {
        let at = 0x10 + 4 * i as u64;
        let low = k.read_u32(config, at)? as u64;
        let ports = low & 1 != 0;
        let wide = !ports && low & 6 == 4 && i < 5;
        let high = if wide { k.read_u32(config, at + 4)? as u64 } else { 0 };
        k.write_reg(config, at, 0xFFFF_FFFF, 4)?;
        let mut kept = k.read_u32(config, at)? as u64;
        if wide {
            k.write_reg(config, at + 4, 0xFFFF_FFFF, 4)?;
            kept |= (k.read_u32(config, at + 4)? as u64) << 32;
            k.write_reg(config, at + 4, high, 4)?;
        }
        k.write_reg(config, at, low, 4)?;
        let kept = kept & if ports { !3 } else { !0xF };
        out[i] = Window {
            start: (high << 32 | low) & if ports { !3 } else { !0xF },
            // El bit mas bajo que se quedo es el tamano.
            bytes: kept & kept.wrapping_neg(),
            ports,
        };
        i += if wide { 2 } else { 1 };
    }
    k.write_reg(config, 4, command, 2)?;
    Some(out)
}

/// Donde tiene sus registros el aparato: su primer BAR.
///
/// Un BAR de 64 bits ocupa **dos** ranuras —los bits 2:1 en `10` dicen que la
/// mitad de arriba esta en la siguiente— y leer solo la primera da una direccion
/// truncada, que es peor que ninguna.
fn bar0<const R: usize>(k: &mut Session<R>, cfg: u64, at: u64) -> Option<u64> {
    let low = k.read_u32(cfg, at + 0x10)?;
    let wide = (low & 0x6) == 0x4;
    let high = if wide { k.read_u32(cfg, at + 0x14)? } else { 0 };
    Some(((high as u64) << 32) | ((low & !0xF) as u64))
}

/// A mano y no con `contains`, que el compilador puede convertir en una llamada a
/// otro objeto (ver `blob.ld`).
fn is_one_of(who: u32, models: &[u32]) -> bool {
    let mut i = 0;
    while i < models.len() {
        if models[i] == who {
            return true;
        }
        i += 1;
    }
    models.is_empty()
}
