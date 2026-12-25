//! El que guarda: atiende los pedidos de leer y escribir en el pendrive (D34).
//!
//! El kernel no sabe de discos (D4), asi que esto no es un verbo. Es un **mostrador** en la
//! memoria de este programa: el agente deja un pedido con `mem.write`, y busca la respuesta
//! con `mem.read`. Sirve igual desde el cable y desde el tunel.
//!
//! Que se puede escribir y que no, lo decide `payload::store`.

use crate::cards::{Cards, SLOTS};
use crate::driver::{Job, Nic, DISKS, DISK_FLUSH, DISK_READ, DISK_SIZE, DISK_WRITE};
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};
use payload::store::{self, Store, BLOCK};

/// Cuanto entra de una vez en `buffer`.
pub const BUFFER: u64 = 64 * 1024;
/// Cuantas veces se prueba. A un disco le pasa de contestar mal una vez y despues bien.
const TRIES: u32 = 3;

/// El mostrador. El orden es parte del acuerdo: `client.py` lo usa por posicion.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Desk {
    /// Ver `State`.
    pub state: u32,
    /// Por que no se pudo usar el ultimo disco: `store::Why`. Cero es nada.
    pub why: u32,
    /// Cuantos bloques hay, y de que tamano.
    pub blocks: u64,
    pub block_bytes: u32,
    pub buffer_bytes: u32,
    /// Donde se dejan y de donde se sacan los datos.
    pub buffer: u64,
    /// Que archivo es. Cambia si se rehace el pendrive.
    pub id: [u8; 16],
    // El pedido. `ticket` se escribe al final, con un numero distinto del anterior.
    pub what: u32,
    pub count: u32,
    pub block: u64,
    pub ticket: u64,
    /// Y la respuesta: cuando es igual a `ticket`, `result` es la de ese.
    pub answered: u64,
    pub result: i32,
    /// Con que numero contesto mal el disco la ultima vez, como lo dice iPXE.
    pub disk_error: i32,
}

#[derive(Clone, Copy)]
#[repr(u32)]
pub enum State {
    /// No hay ningun disco USB, o todavia no aparecio.
    NoDisk = 0,
    Ready = 1,
    /// Hay disco, y no se puede guardar ahi. Por que, `why`.
    NotUsable = 2,
}

// Lo que se puede pedir.
const READ: u32 = 1;
const WRITE: u32 = 2;
/// Que lo escrito quede de verdad en el disco, y no en su memoria.
const FLUSH: u32 = 3;

// Y lo que se contesta.
const OK: i32 = 0;
/// El disco no confirma que lo haya bajado. Hay pendrives que no entienden la pregunta.
const UNCONFIRMED: i32 = 1;
const NO_STORE: i32 = -1;
const BAD_REQUEST: i32 = -2;
const DISK_FAILED: i32 = -3;

/// El pedido en curso con el disco. Fijo en su lugar: el driver lo escribe cuando contesta.
static mut JOB: Job = Job {
    disk: 0,
    what: 0,
    block: 0,
    count: 0,
    bytes: 0,
    at: 0,
    rc: 0,
    done: 0,
    blocks: 0,
    block_bytes: 0,
    reserved: 0,
};

/// Lo que esta en marcha: un pedido del agente, y cuantos bytes van.
struct Going {
    ticket: u64,
    what: u32,
    block: u64,
    count: u32,
    done: u64,
    /// De cuantos bytes es el pedazo que esta en camino. Cero es que no hay.
    piece: u32,
    tries: u32,
}

pub struct Keeper {
    desk: *mut Desk,
    /// El disco donde se guarda: en que controlador, en que lugar, y con que numero.
    disk: Option<(usize, u32, u32)>,
    store: Option<Store>,
    /// Los que ya se miraron, para no volver a leerlos en cada vuelta.
    looked: [[u32; DISKS as usize]; SLOTS],
    going: Option<Going>,
}

macro_rules! tell {
    ($desk:expr, $field:ident, $value:expr) => {
        // SAFETY: el lugar lo dejo `launch.rs`, y esos campos los escribe solo este nucleo.
        unsafe { write_volatile(&raw mut (*$desk).$field, $value) }
    };
}
macro_rules! ask {
    ($desk:expr, $field:ident) => {
        // SAFETY: idem.
        unsafe { read_volatile(&raw const (*$desk).$field) }
    };
}

/// Un disco, para `store::find`: pide y espera. Mientras espera no se atiende nada mas, y
/// por eso se usa solo al encontrarlo.
struct Waiting<'a> {
    nic: &'a mut Nic,
    disk: u32,
    sector: u32,
    sectors: u64,
}

impl Waiting<'_> {
    fn ask(&mut self, what: u32, block: u64, count: u32, at: u64) -> bool {
        for _ in 0..TRIES {
            if start(self.nic, self.disk, what, block, count, self.sector, at) {
                // Siempre termina: el driver abandona al que no contesta.
                loop {
                    self.nic.idle();
                    if let Some(rc) = answer() {
                        if rc == 0 {
                            return true;
                        }
                        break;
                    }
                }
            } else {
                self.nic.idle();
            }
        }
        false
    }
}

impl store::Disk for Waiting<'_> {
    fn shape(&self) -> (u32, u64) {
        (self.sector, self.sectors)
    }
    fn read(&mut self, sector: u64, out: &mut [u8]) -> Option<()> {
        self.ask(DISK_READ, sector, 1, out.as_mut_ptr() as u64).then_some(())
    }
}

fn start(nic: &mut Nic, disk: u32, what: u32, block: u64, count: u32, sector: u32, at: u64) -> bool {
    let bytes = count * sector;
    let job = Job {
        disk,
        what,
        block,
        count,
        bytes,
        at,
        rc: 0,
        done: 0,
        blocks: 0,
        block_bytes: 0,
        reserved: 0,
    };
    // SAFETY: hay uno en curso por vez, y el que llama espera a que conteste.
    unsafe {
        (&raw mut JOB).write_volatile(job);
        nic.ask_disk(&raw mut JOB)
    }
}

/// Que contesto el disco. `None` es que todavia no.
fn answer() -> Option<i32> {
    // SAFETY: lo escribe el driver, que corre en este mismo nucleo.
    unsafe {
        let job = &raw const JOB;
        (read_volatile(&raw const (*job).done) != 0).then(|| read_volatile(&raw const (*job).rc))
    }
}

impl Keeper {
    pub fn new(desk: *mut Desk) -> Self {
        tell!(desk, state, State::NoDisk as u32);
        tell!(desk, blocks, 0);
        Self { desk, disk: None, store: None, looked: [[0; DISKS as usize]; SLOTS], going: None }
    }

    /// Cuanto hay para guardar, en bytes, si hay donde.
    pub fn room(&self) -> Option<u64> {
        self.store.as_ref().map(|s| s.blocks * BLOCK as u64)
    }

    /// Una vuelta: ver que discos hay, y avanzar con lo que se haya pedido.
    pub fn step(&mut self, cards: &mut Cards) {
        self.watch(cards);
        if self.going.is_none() {
            let ticket = ask!(self.desk, ticket);
            if ticket == ask!(self.desk, answered) {
                return;
            }
            // El ticket se escribe al final: lo demas ya esta.
            fence(Ordering::Acquire);
            self.going = Some(Going {
                ticket,
                what: ask!(self.desk, what),
                block: ask!(self.desk, block),
                count: ask!(self.desk, count),
                done: 0,
                piece: 0,
                tries: 0,
            });
        }
        if let Some(result) = self.advance(cards) {
            let Some(going) = self.going.take() else { return };
            tell!(self.desk, result, result);
            fence(Ordering::Release);
            tell!(self.desk, answered, going.ticket);
        }
    }

    /// Avanza lo que se pueda sin esperar. Devuelve el resultado cuando termina.
    fn advance(&mut self, cards: &mut Cards) -> Option<i32> {
        let going = self.going.as_mut()?;
        let (Some((slot, _, disk)), Some(store)) = (self.disk, self.store.as_ref()) else {
            return Some(NO_STORE);
        };
        let nic = cards.get(slot)?;
        if going.piece != 0 {
            match answer()? {
                0 => {
                    going.done += going.piece as u64;
                    going.tries = 0;
                }
                why => {
                    tell!(self.desk, disk_error, why);
                    if going.what == FLUSH {
                        return Some(UNCONFIRMED);
                    }
                    going.tries += 1;
                    if going.tries >= TRIES {
                        return Some(DISK_FAILED);
                    }
                }
            }
            going.piece = 0;
            if going.what == FLUSH {
                return Some(OK);
            }
        }
        let total = going.count as u64 * BLOCK as u64;
        let what = match going.what {
            FLUSH => {
                going.piece = 1;
                if !start(nic, disk, DISK_FLUSH, 0, 0, store.sector(), 0) {
                    return Some(UNCONFIRMED);
                }
                return None;
            }
            READ => DISK_READ,
            WRITE => DISK_WRITE,
            _ => return Some(BAD_REQUEST),
        };
        if total > BUFFER {
            return Some(BAD_REQUEST);
        }
        if going.done == total && total != 0 {
            return Some(OK);
        }
        let Some((sector, count)) = store.place(going.block, going.count, going.done) else {
            return Some(BAD_REQUEST);
        };
        let at = ask!(self.desk, buffer) + going.done;
        if start(nic, disk, what, sector, count, store.sector(), at) {
            going.piece = count * store.sector();
        } else {
            going.tries += 1;
            if going.tries >= TRIES {
                return Some(DISK_FAILED);
            }
        }
        None
    }

    /// Ve si el disco sigue, y si no hay, si aparecio uno que sirva.
    fn watch(&mut self, cards: &mut Cards) {
        if let Some((slot, which, id)) = self.disk {
            if cards.get(slot).is_some_and(|nic| nic.disk(which) == id) {
                return;
            }
            // Lo sacaron. El driver ya contesto lo que hubiera en curso, con un error.
            self.disk = None;
            self.store = None;
            tell!(self.desk, state, State::NoDisk as u32);
            tell!(self.desk, blocks, 0);
        }
        // Con un pedido a medio camino no se empieza otro: primero que se conteste.
        if self.going.is_some() {
            return;
        }
        let mut any = false;
        for slot in 0..SLOTS {
            let Some(nic) = cards.get(slot) else { continue };
            for which in 0..DISKS {
                let id = nic.disk(which);
                any |= id != 0;
                let looked = &mut self.looked[slot][which as usize];
                if core::mem::replace(looked, id) == id || id == 0 {
                    continue;
                }
                match look(nic, id) {
                    Ok(store) => {
                        tell!(self.desk, id, store.id);
                        tell!(self.desk, blocks, store.blocks);
                        tell!(self.desk, why, 0);
                        tell!(self.desk, state, State::Ready as u32);
                        self.disk = Some((slot, which, id));
                        self.store = Some(store);
                        // Los demas se vuelven a mirar si este se va.
                        self.looked = [[0; DISKS as usize]; SLOTS];
                        return;
                    }
                    Err(why) => {
                        tell!(self.desk, why, why as u32);
                        tell!(self.desk, state, State::NotUsable as u32);
                    }
                }
            }
        }
        if !any {
            tell!(self.desk, state, State::NoDisk as u32);
        }
    }
}

fn look(nic: &mut Nic, disk: u32) -> Result<Store, store::Why> {
    let mut disk = Waiting { nic, disk, sector: 0, sectors: 0 };
    if !disk.ask(DISK_SIZE, 0, 0, 0) {
        return Err(store::Why::Unreadable);
    }
    // SAFETY: ya contesto.
    unsafe {
        let job = &raw const JOB;
        disk.sector = read_volatile(&raw const (*job).block_bytes);
        disk.sectors = read_volatile(&raw const (*job).blocks);
    }
    store::find(&mut disk)
}
