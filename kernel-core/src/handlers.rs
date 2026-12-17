//! Los handlers de interrupcion que instala el agente (D9).
//!
//! # Por que los escribe el agente
//!
//! Una interrupcion se atiende en microsegundos; el agente, que es externo,
//! contesta en segundos. Nunca puede estar en ese lazo (P3). Asi que no es que
//! el kernel le pase el evento al agente: el agente **escribe el codigo que
//! corre sin el**, y el kernel solo lo pone en la tabla.
//!
//! El patron previsto es que ese handler escriba en un ring buffer y el agente
//! lea cuando vuelva. La maquina junta eventos sola durante horas.
//!
//! # Como se nombra una interrupcion (D3)
//!
//! Aca hubo que elegir, porque las dos arquitecturas cuentan distinto:
//!
//! - En x86_64 hay **dos** numeros: el cable del aparato y la ranura de la tabla
//!   de interrupciones adonde el IO-APIC lo manda. Son cosas distintas.
//! - En aarch64 hay **uno**: el GIC entrega el numero de la interrupcion y el
//!   reparto se hace en software.
//!
//! El protocolo usa el numero con el que **la maquina identifica la fuente** —el
//! que informan las tablas de ACPI y que `describe` ya publica— y cada
//! arquitectura se arregla con lo que necesite por dentro. Poner "vector" en el
//! protocolo hubiera sido hornear el modelo de x86.
//!
//! # Donde corren
//!
//! En el nucleo que atiende el protocolo, y **con privilegio** — el hardware no
//! sabe entregar una interrupcion a un nivel sin privilegio, asi que D27 no los
//! cubre y eso esta anotado en D27 mismo.

use crate::fault::Cause;

/// Cuantos handlers puede tener instalados el agente a la vez.
///
/// El numero es chico a proposito: cada uno necesita una ranura reservada en la
/// tabla de interrupciones de x86, y reservarlas de mas seria quitarle lugar a
/// lo que venga.
pub const MAX: usize = 8;

/// Un handler instalado.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub struct Handler {
    /// El numero con el que la maquina identifica esta interrupcion.
    pub interrupt: u32,
    /// Donde esta el codigo del agente.
    pub entry: u64,
    /// Si el kernel no pone nada alrededor.
    pub raw: bool,
    /// Cuantas veces se atendio. El agente lo lee con `describe` para saber si
    /// su aparato esta hablando, sin tener que instrumentar su propio codigo.
    pub count: u64,
    /// Las escrituras que hacen sonar esta interrupcion **a proposito**.
    ///
    /// Sirve para que el agente pueda probar su propio handler sin depender de
    /// que el aparato se digne a hablar. Se publica con la misma forma que el
    /// timbre del buzon: una lista de escrituras, sin nombrar el controlador.
    ///
    /// Vacio donde no se puede: hay controladores que miran **quien** escribio, y
    /// ahi solo la hace sonar el aparato.
    pub trigger: crate::channel::Doorbell,
    /// Con MSI, lo que hay que ponerle al aparato: donde escribe, y que.
    pub message: Option<(u64, u32)>,
    /// Si su codigo fallo: por que, y donde. Desde ese momento no se lo llama
    /// mas y su interrupcion queda callada, hasta que se suelte su memoria.
    ///
    /// Un handler corre con privilegio, asi que su fault llegaba al mismo lugar
    /// que uno del kernel y detenia la maquina. Ahora es un dato, como el de
    /// cualquier otro codigo del agente (P5).
    pub fault: Option<(Cause, u64)>,
    /// Cuanto puede tardar, en pasos del contador, si el agente lo declaro.
    ///
    /// Un handler corre en el nucleo que atiende el protocolo, con privilegio y con
    /// los timbres cerrados: uno que no vuelve deja la maquina muda. Cuanto es
    /// demasiado lo dice el agente, igual que en `exec` (D27); si no dice nada, el
    /// kernel no opina.
    pub limit: Option<u64>,
}

/// Por que no se pudo instalar.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub enum Error {
    /// Ya hay un handler para esa interrupcion.
    Taken,
    /// No quedan ranuras.
    TableFull,
    /// La maquina no usa ese numero de interrupcion.
    NoSuchInterrupt,
    /// Es una interrupcion del kernel: el cable serie o el timbre del buzon.
    /// Entregarla seria quedarse sin cordon.
    IsKernels,
    /// Esta arquitectura no tiene un camino mas crudo que el que ya usa.
    NoRawPath,
    /// En esta maquina la interrupcion de un aparato es de **ese** aparato, y no se
    /// dijo cual.
    NeedsDevice,
    /// Quien las convierte no se pudo programar.
    Refused(&'static str),
}

impl Error {
    pub fn code(&self) -> &'static str {
        match self {
            Error::Taken => "already-installed",
            Error::TableFull => "handler-table-full",
            Error::NoSuchInterrupt => "no-such-interrupt",
            Error::IsKernels => "is-kernel-interrupt",
            Error::NoRawPath => "no-raw-path-on-this-machine",
            Error::NeedsDevice => "msi-needs-device-on-this-machine",
            Error::Refused(reason) => reason,
        }
    }
}

static mut TABLE: [Option<Handler>; MAX] = [None; MAX];

/// Reserva una ranura para esa interrupcion.
///
/// Devuelve el numero de ranura, que es lo que la arquitectura usa para saber
/// cual handler llamar.
pub fn reserve(interrupt: u32, entry: u64, raw: bool) -> Result<usize, Error> {
    let t = unsafe { &mut *core::ptr::addr_of_mut!(TABLE) };

    if t.iter().flatten().any(|h| h.interrupt == interrupt) {
        return Err(Error::Taken);
    }
    let slot = t.iter().position(|h| h.is_none()).ok_or(Error::TableFull)?;
    t[slot] = Some(Handler {
        interrupt,
        entry,
        raw,
        count: 0,
        trigger: crate::channel::Doorbell::blank(),
        message: None,
        fault: None,
        limit: None,
    });
    Ok(slot)
}

/// Anota cuanto puede tardar. Antes de instalarla: puede sonar enseguida.
pub fn set_limit(slot: usize, limit: Option<u64>) {
    if slot < MAX {
        unsafe {
            if let Some(h) = &mut (*core::ptr::addr_of_mut!(TABLE))[slot] {
                h.limit = limit;
            }
        }
    }
}

/// Anota que el codigo de esa ranura fallo.
pub fn failed(slot: usize, cause: Cause, pc: u64) {
    if slot < MAX {
        unsafe {
            if let Some(h) = &mut (*core::ptr::addr_of_mut!(TABLE))[slot] {
                h.fault = Some((cause, pc));
            }
        }
    }
}

/// La ranura de algun handler cuyo codigo viva en ese rango.
///
/// La usa `release`: memoria que se devuelve con un handler adentro es un salto
/// con privilegio a lo que el proximo dueno ponga ahi.
pub fn living_in(start: u64, end: u64) -> Option<usize> {
    let t = unsafe { &*core::ptr::addr_of!(TABLE) };
    t.iter().position(|h| h.is_some_and(|x| start <= x.entry && x.entry < end))
}

/// Suelta una ranura: porque la instalacion no salio, o porque se devolvio la
/// memoria donde vive el codigo.
pub fn release_slot(slot: usize) {
    if slot < MAX {
        unsafe { (*core::ptr::addr_of_mut!(TABLE))[slot] = None }
    }
}

/// Anota como se hace sonar esa interrupcion a proposito.
/// Corrige el numero de la interrupcion de una ranura ya tomada.
///
/// Hace falta porque con MSI **el numero lo elige la arquitectura**: la ranura
/// se toma antes de saberlo, y el reparto la busca por ese numero. Sin esto, un
/// handler instalado por escritura no lo encontraria nunca nadie.
pub fn set_interrupt(slot: usize, interrupt: u32) {
    if slot >= MAX {
        return;
    }
    unsafe {
        if let Some(h) = &mut (*core::ptr::addr_of_mut!(TABLE))[slot] {
            h.interrupt = interrupt;
        }
    }
}

/// Anota lo que hay que ponerle al aparato.
pub fn set_message(slot: usize, message: (u64, u32)) {
    if slot < MAX {
        unsafe {
            if let Some(h) = &mut (*core::ptr::addr_of_mut!(TABLE))[slot] {
                h.message = Some(message);
            }
        }
    }
}

pub fn set_trigger(slot: usize, t: crate::channel::Doorbell) {
    if slot >= MAX {
        return;
    }
    unsafe {
        if let Some(h) = &mut (*core::ptr::addr_of_mut!(TABLE))[slot] {
            h.trigger = t;
        }
    }
}

/// El handler de esa ranura.
pub fn at(slot: usize) -> Option<Handler> {
    if slot >= MAX {
        return None;
    }
    unsafe { (*core::ptr::addr_of!(TABLE))[slot] }
}

/// La ranura que atiende esa interrupcion.
pub fn slot_of(interrupt: u32) -> Option<usize> {
    let t = unsafe { &*core::ptr::addr_of!(TABLE) };
    t.iter().position(|h| h.map(|x| x.interrupt) == Some(interrupt))
}

/// Anota que se atendio una vez.
///
/// Lo llama la arquitectura desde el camino de la interrupcion.
pub fn served(slot: usize) {
    if slot >= MAX {
        return;
    }
    unsafe {
        if let Some(h) = &mut (*core::ptr::addr_of_mut!(TABLE))[slot] {
            h.count = h.count.wrapping_add(1);
        }
    }
}

pub fn all() -> impl Iterator<Item = Handler> {
    let t = unsafe { &*core::ptr::addr_of!(TABLE) };
    t.iter().filter_map(|h| *h)
}

pub fn count() -> usize {
    all().count()
}

/// Borra la tabla. Solo para los tests.
#[cfg(test)]
pub fn reset() {
    unsafe { *core::ptr::addr_of_mut!(TABLE) = [None; MAX] }
}
