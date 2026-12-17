//! El ITS: como interrumpe un aparato en una maquina con GICv3.
//!
//! # Que hace
//!
//! Un aparato de hoy no tiene cable: interrumpe **escribiendo un numero** en una
//! direccion. En un GICv2 ese numero era la interrupcion, tal cual. Aca no: el ITS
//! mira *quien* escribio y *que* numero, y con las dos cosas busca en unas tablas
//! que interrupcion es y a que nucleo va. O sea que el numero que escribe cada
//! aparato es suyo, y dos aparatos pueden usar el mismo sin molestarse.
//!
//! De ahi sale la unica diferencia que el agente ve: **hay que decir para que
//! aparato es** (`irq.install {msi, device}`). Y no se la puede hacer sonar a mano
//! escribiendo: si la escritura no viene de ese aparato, es de otro.
//!
//! # Como se le habla
//!
//! Con un anillo de comandos en memoria, igual que al SMMU: se deja un comando y
//! se le toca el registro que dice hasta donde escribimos. Las tablas son suyas —se
//! le da memoria en cero y las escribe el— asi que el CPU no las lee nunca.
//!
//! Las interrupciones que entrega van aparte de las demas: se llaman LPI, arrancan
//! en el 8192, y si estan habilitadas y con que prioridad no lo dice un registro
//! sino **un byte por cada una en memoria**.
//!
//! Se enciende la primera vez que hace falta. Una maquina donde nadie pide una
//! interrupcion por escritura no tiene por que pasar por aca.

use crate::gic::{read32, read64, settle, write32, write64};
use kernel_core::acpi::{self, Hardware};

const GITS_CTLR: u64 = 0x00;
const GITS_TYPER: u64 = 0x08;
const GITS_CBASER: u64 = 0x80;
const GITS_CWRITER: u64 = 0x88;
const GITS_CREADR: u64 = 0x90;
const GITS_BASER: u64 = 0x100;
/// Donde escribe el aparato. Vive en otra pagina que el resto a proposito: es la
/// unica que se le permite tocar.
const GITS_TRANSLATER: u64 = 0x1_0040;

/// Y en el redistribuidor: prenderlas, y donde estan sus dos tablas.
const GICR_CTLR: u64 = 0x00;
const GICR_TYPER: u64 = 0x08;
const GICR_PROPBASER: u64 = 0x70;
const GICR_PENDBASER: u64 = 0x78;

const QUIESCENT: u32 = 1 << 31;
const VALID: u64 = 1 << 63;
/// Memoria comun sin cachear: lo que escribimos se empuja a mano, asi que anda
/// igual en una maquina donde el ITS mira las caches y en una donde no.
const UNCACHED: u64 = 1 << 59;
const UNCACHED_LOW: u64 = 1 << 7;

const MAPD: u64 = 0x08;
const MAPC: u64 = 0x09;
const MAPTI: u64 = 0x0A;
const INV: u64 = 0x0C;
const DISCARD: u64 = 0x0F;
const INVALL: u64 = 0x0D;
const SYNC: u64 = 0x05;

/// La primera interrupcion de esta clase. Lo fija la arquitectura.
const FIRST_LPI: u32 = 8192;
/// Cuantos bits de numero de interrupcion se usan: catorce, que son los 8192 de
/// abajo y otros tantos de estas. Es el minimo que se puede pedir.
const ID_BITS: u64 = 14;

/// Cuantos bits de numero propio se le dan a cada aparato. Usa el de su ranura.
const EVENT_BITS: u64 = 5;

const PAGE: u64 = 64 * 1024;
/// De aca salen las tablas, de a 64 KiB: es lo mas grande que puede pedir, y la
/// alineacion que exigen casi todas.
const POOL: usize = 40;

/// Un lugar de mas, porque la alineacion se hace a mano: el cargador no la respeta
/// por encima de la pagina.
#[repr(C, align(4096))]
struct Memory([u8; (POOL + 1) * PAGE as usize]);
static mut MEMORY: Memory = Memory([0; (POOL + 1) * PAGE as usize]);
static mut USED: usize = 0;

/// Un ITS encendido.
#[derive(Clone, Copy)]
struct Unit {
    base: u64,
    commands: u64,
    /// Como se le nombra al nucleo que atiende: un numero o una direccion, segun
    /// lo que pida este.
    target: u64,
    entry_bytes: u64,
    /// La tabla de aparatos: donde esta, cuanto mide cada entrada, cuantas entran
    /// por pagina si va en dos niveles, y hasta que numero llega.
    devices: u64,
    per_page: u32,
    ceiling: u32,
}

const MAX_UNITS: usize = 4;
static mut UNITS: [Option<Unit>; MAX_UNITS] = [None; MAX_UNITS];

/// Los aparatos que ya tienen su tabla: en que ITS, y con que numero.
static mut KNOWN: [Option<(usize, u32)>; kernel_core::handlers::MAX] =
    [None; kernel_core::handlers::MAX];

/// De quien es cada ranura, para poder soltarla.
static mut OWNERS: [Option<(usize, u32)>; kernel_core::handlers::MAX] =
    [None; kernel_core::handlers::MAX];

/// La tabla con un byte por interrupcion. Cero: todavia no hay.
static mut CONFIG: u64 = 0;

unsafe fn take(pages: usize) -> Option<u64> {
    let first = (core::ptr::addr_of!(MEMORY) as u64).next_multiple_of(PAGE);
    if USED + pages > POOL {
        return None;
    }
    let at = first + USED as u64 * PAGE;
    USED += pages;
    // Viene en cero, pero no necesariamente para el que la mira sin pasar por la
    // cache.
    crate::smmu::publish(at, pages * PAGE as usize);
    Some(at)
}

const NO_ROOM: &str = "no memory left for the interrupt tables";

impl Unit {
    unsafe fn send(&self, command: [u64; 4]) -> Result<(), &'static str> {
        let at = read64(self.base + GITS_CWRITER);
        let slot = (self.commands + at) as *mut u64;
        for (i, word) in command.iter().enumerate() {
            *slot.add(i) = *word;
        }
        crate::smmu::publish(slot as u64, 32);
        let next = (at + 32) % PAGE;
        write64(self.base + GITS_CWRITER, next);
        // Se espera a cada uno. Son pocos, y asi el que falla se sabe cual fue: si
        // no entiende un comando se queda clavado ahi.
        for _ in 0..10_000_000 {
            if read64(self.base + GITS_CREADR) == next {
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err("the ITS did not take a command")
    }

    unsafe fn sync(&self) -> Result<(), &'static str> {
        self.send([SYNC, 0, self.target, 0])
    }

    /// Que tenga donde anotar a ese aparato. La tabla grande va en dos niveles, y
    /// la pagina de abajo se pone la primera vez.
    unsafe fn room_for(&self, device: u32) -> Result<(), &'static str> {
        if device >= self.ceiling {
            return Err("that device number is above what the ITS takes");
        }
        if self.per_page == 0 {
            return Ok(());
        }
        let entry = (self.devices as *mut u64).add((device / self.per_page) as usize);
        if *entry & VALID == 0 {
            *entry = take(1).ok_or(NO_ROOM)? | VALID;
            crate::smmu::publish(entry as u64, 8);
        }
        Ok(())
    }
}

/// Las dos tablas de las interrupciones de esta clase, y prenderlas en el nucleo
/// que atiende.
unsafe fn turn_on_here() -> Result<(), &'static str> {
    if CONFIG != 0 {
        return Ok(());
    }
    let frame = crate::gic::this_redistributor();
    if read64(frame + GICR_TYPER) & 1 == 0 {
        return Err("this GIC takes no interrupts by write");
    }
    // Con las de antes prendidas no se pueden cambiar las tablas, y hay algunos que
    // una vez prendidas no las dejan apagar.
    write32(frame + GICR_CTLR, read32(frame + GICR_CTLR) & !1);
    if !settle(frame + GICR_CTLR, 1 << 3 | 1, 0) {
        return Err("the firmware left the GIC tables in use");
    }
    let config = take(1).ok_or(NO_ROOM)?;
    let pending = take(1).ok_or(NO_ROOM)?;
    write64(frame + GICR_PROPBASER, config | UNCACHED_LOW | (ID_BITS - 1));
    // Bit 62: la tabla viene en cero, no hace falta leerla.
    write64(frame + GICR_PENDBASER, pending | UNCACHED_LOW | 1 << 62);
    crate::smmu::publish(config, 0);
    write32(frame + GICR_CTLR, read32(frame + GICR_CTLR) | 1);
    if read32(frame + GICR_CTLR) & 1 == 0 {
        return Err("the GIC does not turn on interrupts by write");
    }
    CONFIG = config;
    Ok(())
}

/// Enciende uno y le deja la cola y sus tablas.
unsafe fn start(base: u64, highest: u32) -> Result<Unit, &'static str> {
    crate::paging::map_device(base, 2 * PAGE)?;
    turn_on_here()?;

    write32(base + GITS_CTLR, read32(base + GITS_CTLR) & !1);
    if !settle(base + GITS_CTLR, QUIESCENT, QUIESCENT) {
        return Err("the ITS does not stop");
    }
    let typer = read64(base + GITS_TYPER);

    let mut unit = Unit {
        base,
        commands: take(1).ok_or(NO_ROOM)?,
        target: 0,
        entry_bytes: (typer >> 4 & 0xF) + 1,
        devices: 0,
        per_page: 0,
        ceiling: 0,
    };
    let frame = crate::gic::this_redistributor();
    // Bit 19: a los nucleos los nombra por la direccion de su redistribuidor. Si no,
    // por el numero que ese redistribuidor dice tener.
    unit.target = if typer & (1 << 19) != 0 {
        frame & 0x000F_FFFF_FFFF_0000
    } else {
        (read64(frame + GICR_TYPER) >> 8 & 0xFFFF) << 16
    };

    for i in 0..8 {
        let reg = base + GITS_BASER + i * 8;
        let was = read64(reg);
        let kind = was >> 56 & 0b111;
        let entry = (was >> 48 & 0x1F) + 1;
        // 1: los aparatos. 4: los nucleos. El resto son de maquinas virtuales.
        let pages = match kind {
            1 => {
                let bits = (typer >> 13 & 0x1F) + 1;
                // Cuantos hacen falta: los que la maquina dice que hay, no los que
                // el numero podria llegar a tener.
                let wanted = (highest as u64 + 1).min(1 << bits);
                // En dos niveles si puede. Se le pregunta escribiendoselo.
                write64(reg, 1 << 62 | size_field(2));
                let two_levels = read64(reg) & (1 << 62) != 0;
                let page = page_bytes(read64(reg));
                if two_levels {
                    unit.per_page = (page / entry) as u32;
                    let top = wanted.div_ceil(page / entry) * 8;
                    unit.ceiling = wanted as u32;
                    top.div_ceil(PAGE)
                } else {
                    let n = (wanted * entry).div_ceil(PAGE).min(16);
                    unit.ceiling = (n * PAGE / entry).min(wanted) as u32;
                    n
                }
            }
            4 => 1,
            _ => {
                write64(reg, 0);
                continue;
            }
        };
        let table = take(pages as usize).ok_or(NO_ROOM)?;
        let mut value = VALID | UNCACHED | table;
        if kind == 1 {
            unit.devices = table;
            if unit.per_page != 0 {
                value |= 1 << 62;
            }
        }
        // El tamano de pagina lo acepta o no. Con las suyas mas chicas, se le dice
        // cuantas entran en lo mismo.
        write64(reg, value | size_field(2));
        let page = page_bytes(read64(reg));
        let field = read64(reg) & size_field(3);
        let count = (pages * PAGE / page).min(256);
        write64(reg, value | field | (count - 1));
        if read64(reg) & VALID == 0 {
            return Err("the ITS does not take its tables");
        }
    }
    if unit.devices == 0 {
        return Err("the ITS has no device table");
    }

    // Dieciseis paginas de 4 KiB de cola.
    write64(base + GITS_CBASER, VALID | UNCACHED | unit.commands | (PAGE / 4096 - 1));
    write64(base + GITS_CWRITER, 0);
    write32(base + GITS_CTLR, read32(base + GITS_CTLR) | 1);

    // Un solo grupo de destino, que es el nucleo que atiende el protocolo.
    unit.send([MAPC, 0, VALID | unit.target, 0])?;
    unit.sync()?;
    unit.send([INVALL, 0, 0, 0])?;
    unit.sync()?;
    Ok(unit)
}

/// El campo del tamano de pagina: 0, 1 o 2 para 4, 16 o 64 KiB.
const fn size_field(n: u64) -> u64 {
    n << 8
}
fn page_bytes(baser: u64) -> u64 {
    [4096, 16384, PAGE, PAGE][(baser >> 8 & 0b11) as usize]
}

/// Arma la interrupcion de esa ranura para ese aparato.
///
/// Devuelve su numero, y donde y que tiene que escribir el aparato.
///
/// # Safety
///
/// El GIC tiene que estar encendido, y esto correr en el nucleo que atiende.
pub unsafe fn install(
    hw: &Hardware,
    slot: usize,
    device: u32,
    priority: u8,
) -> Result<(u32, u64, u32), &'static str> {
    // Que ITS le toca y con que numero lo ve llegar. Si la maquina no lo dice, lo
    // unico que se puede suponer es que hay uno y que no cambia el numero.
    let (id, sender) = if hw.senders.is_empty() {
        (hw.its.first().map(|i| i.id).unwrap_or(0), device)
    } else {
        acpi::route(hw.senders, device).ok_or("the machine does not say who interrupts for it")?
    };
    let which = hw.its.iter().position(|i| i.id == id).filter(|i| *i < MAX_UNITS);
    let which = which.ok_or("the machine reports no such ITS")?;

    let units = &mut *core::ptr::addr_of_mut!(UNITS);
    if units[which].is_none() {
        // El numero mas alto con el que puede llegar alguien.
        let highest = hw.senders.iter().filter(|r| r.target == id)
            .map(|r| r.to.saturating_add(r.count - 1)).max().unwrap_or(0xFFFF);
        units[which] = Some(start(hw.its[which].base, highest)?);
    }
    let unit = units[which].ok_or(NO_ROOM)?;

    let known = &mut *core::ptr::addr_of_mut!(KNOWN);
    if !known.contains(&Some((which, sender))) {
        let free = known.iter().position(|k| k.is_none()).ok_or("too many devices interrupt")?;
        unit.room_for(sender)?;
        // La tabla de los numeros de ese aparato. Una pagina para todas: cada una es
        // de 32 entradas chicas.
        let tables = event_tables()?;
        let at = tables + free as u64 * 8192;
        debug_assert!(unit.entry_bytes << EVENT_BITS <= 8192);
        core::ptr::write_bytes(at as *mut u8, 0, 8192);
        crate::smmu::publish(at, 8192);
        unit.send([MAPD | (sender as u64) << 32, EVENT_BITS - 1, VALID | at, 0])?;
        unit.sync()?;
        known[free] = Some((which, sender));
    }

    let event = slot as u32;
    let lpi = FIRST_LPI + slot as u32;
    configure(lpi, priority | 0b11);
    let device = (sender as u64) << 32;
    unit.send([MAPTI | device, event as u64 | (lpi as u64) << 32, 0, 0])?;
    unit.send([INV | device, event as u64, 0, 0])?;
    unit.sync()?;
    (*core::ptr::addr_of_mut!(OWNERS))[slot] = Some((which, sender));
    Ok((lpi, unit.base + GITS_TRANSLATER, event))
}

/// Donde van las tablas de numeros de los aparatos.
static mut EVENTS: u64 = 0;
unsafe fn event_tables() -> Result<u64, &'static str> {
    if EVENTS == 0 {
        EVENTS = take(1).ok_or(NO_ROOM)?;
    }
    Ok(EVENTS)
}

/// El byte de una interrupcion: prioridad, y en el bit de abajo si esta habilitada.
unsafe fn configure(lpi: u32, value: u8) {
    let at = CONFIG + (lpi - FIRST_LPI) as u64;
    core::ptr::write_volatile(at as *mut u8, value);
    crate::smmu::publish(at, 1);
}

/// Si esa interrupcion es de las que entrega el ITS.
pub fn owns(interrupt: u32) -> bool {
    interrupt >= FIRST_LPI
}

/// La calla, sin olvidarse de quien era.
///
/// # Safety
///
/// Tiene que haberla dado `install`.
pub unsafe fn silence(interrupt: u32) {
    let slot = interrupt.wrapping_sub(FIRST_LPI) as usize;
    let Some(Some((which, sender))) = (*core::ptr::addr_of!(OWNERS)).get(slot) else { return };
    let Some(unit) = UNITS[*which] else { return };
    configure(interrupt, 0);
    let _ = unit.send([INV | (*sender as u64) << 32, slot as u64, 0, 0]);
    let _ = unit.sync();
}

/// La suelta: si el aparato insiste, el ITS ya no sabe que hacer con el numero.
///
/// # Safety
///
/// Tiene que haberla dado `install`.
pub unsafe fn uninstall(interrupt: u32) {
    silence(interrupt);
    let slot = interrupt.wrapping_sub(FIRST_LPI) as usize;
    let owners = &mut *core::ptr::addr_of_mut!(OWNERS);
    let Some(Some((which, sender))) = owners.get(slot).copied() else { return };
    let Some(unit) = UNITS[which] else { return };
    let _ = unit.send([DISCARD | (sender as u64) << 32, slot as u64, 0, 0]);
    let _ = unit.sync();
    owners[slot] = None;

    // Y si era la ultima de ese aparato, se devuelve tambien su tabla: son pocas, y
    // sin esto el noveno aparato no entraba nunca.
    if !owners.contains(&Some((which, sender))) {
        let _ = unit.send([MAPD | (sender as u64) << 32, 0, 0, 0]);
        let _ = unit.sync();
        let known = &mut *core::ptr::addr_of_mut!(KNOWN);
        for k in known.iter_mut().filter(|k| **k == Some((which, sender))) {
            *k = None;
        }
    }
}
