//! El driver de la placa de red Intel 82540EM.
//!
//! Se maneja con registros y con dos **anillos** en memoria. Un anillo es un arreglo
//! de descriptores: cada uno dice donde hay un buffer y cuanto se uso. La placa y el
//! driver se persiguen por el anillo con dos indices, y se avisan moviendo el suyo.
//!
//! Corre en un nucleo propio y con privilegio, asi que le habla a la placa directo, sin
//! pasar por el kernel: lo que hubo que pedirle —la ventana, la memoria y el permiso de
//! DMA— ya lo pidio `launch.rs`.

use core::ptr::{read_volatile, write_volatile};
use payload::filter;
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::time::Instant;
use verbs::gate;

/// Que placas maneja: dispositivo arriba y fabricante abajo.
///
/// Es una lista y no una clase porque `02.00.00` solo dice "ethernet", y los registros
/// de otro modelo no se parecen en nada (D20).
pub const MODELS: &[u32] = &[0x100E_8086];
pub const CLASS: u32 = 0x02_00_00;
/// Cuanto mide su ventana de registros.
pub const WINDOW: u64 = 0x2_0000;

const CTRL: u64 = 0x0000;
const STATUS: u64 = 0x0008;
const IMC: u64 = 0x00D8;
const RCTL: u64 = 0x0100;
const TCTL: u64 = 0x0400;
const TIPG: u64 = 0x0410;
const RDBAL: u64 = 0x2800;
const RDBAH: u64 = 0x2804;
const RDLEN: u64 = 0x2808;
const RDH: u64 = 0x2810;
const RDT: u64 = 0x2818;
const TDBAL: u64 = 0x3800;
const TDH: u64 = 0x3810;
const TDT: u64 = 0x3818;
const MTA: u64 = 0x5200;
const RAL: u64 = 0x5400;
const RAH: u64 = 0x5404;

const CTRL_SLU: u32 = 1 << 6; // que levante el enlace
const CTRL_RST: u32 = 1 << 26;
const STATUS_LU: u32 = 1 << 1; // hay enlace
const RAH_VALID: u32 = 1 << 31;
const RCTL_EN: u32 = 1 << 1;
// Todo lo que va a un grupo. IPv6 pregunta por los vecinos asi, y la placa solo
// deja pasar los grupos que se le digan o todos.
const RCTL_MPE: u32 = 1 << 4;
const RCTL_BAM: u32 = 1 << 15; // y lo que va a todos
const RCTL_SECRC: u32 = 1 << 26; // sin la suma de ethernet al final
const TCTL_EN: u32 = 1 << 1;
const TCTL_PSP: u32 = 1 << 3; // rellenar los paquetes cortos
const DONE: u8 = 1; // el aparato termino con este descriptor
const LAST: u8 = 1 << 1; // el paquete entero entro aca
const COMMAND: u8 = 1 | 1 << 1 | 1 << 3; // es entero, ponele la suma, y avisa

/// Cuantos lugares tiene cada anillo. La placa pide que sean de a ocho.
const SLOTS: usize = 32;
/// Cuanto mide cada buffer, que es lo que la placa usa si no se le dice otra cosa.
const BUFFER: usize = 2048;
/// El paquete de ethernet mas largo, sin su suma.
const FRAME: usize = 1514;

/// Un descriptor, como lo lee la placa. Los de mandar y los de recibir no son iguales:
/// `tail` son los ultimos ocho bytes y cada lado los entiende a su manera.
#[repr(C)]
struct Descriptor {
    address: u64,
    tail: [u8; 8],
}

/// La memoria que comparte con la placa. Es **lo unico** que la placa alcanza: el
/// codigo y las claves van en otro reclamo, que no se le declaro a nadie.
#[repr(C, align(4096))]
pub struct Shared {
    incoming: [Descriptor; SLOTS],
    outgoing: [Descriptor; SLOTS],
    // Que los buffers no caigan en la pagina de los anillos.
    _gap: [u8; 4096 - 2 * SLOTS * 16],
    received: [[u8; BUFFER]; SLOTS],
    sent: [[u8; BUFFER]; SLOTS],
}

#[derive(Clone, Copy)]
struct Registers(u64);

impl Registers {
    fn read(self, off: u64) -> u32 {
        // SAFETY: la ventana entera esta reclamada, y todos los registros son de 32 bits.
        unsafe { read_volatile((self.0 + off) as *const u32) }
    }
    fn write(self, off: u64, value: u32) {
        // Lo que se dejo en memoria tiene que verse antes que el aviso.
        gate::settle();
        // SAFETY: idem.
        unsafe { write_volatile((self.0 + off) as *mut u32, value) }
    }
}

pub enum Failed {
    Reset,
    NoAddress,
}

pub struct E1000 {
    regs: Registers,
    shared: *mut Shared,
    next_in: usize,
    next_out: usize,
    pub mac: [u8; 6],
    pub received: u64,
    pub sent: u64,
    /// Los que se tiraron: rotos, partidos, o de los que no hay que creer.
    pub dropped: u64,
}

impl E1000 {
    /// # Safety
    ///
    /// `window` son los registros de la placa y `shared` memoria que ella alcanza, las
    /// dos reclamadas y de nadie mas.
    pub unsafe fn start(
        window: u64,
        shared: *mut Shared,
        mut waited: impl FnMut() -> bool,
    ) -> Result<Self, Failed> {
        let regs = Registers(window);
        // Callarla primero, y resetearla: el firmware pudo haberla dejado andando, con
        // anillos en memoria que ya es de otro.
        regs.write(IMC, 0xFFFF_FFFF);
        regs.write(RCTL, 0);
        regs.write(TCTL, 0);
        regs.write(CTRL, regs.read(CTRL) | CTRL_RST);
        while regs.read(CTRL) & CTRL_RST != 0 {
            if waited() {
                return Err(Failed::Reset);
            }
        }
        regs.write(IMC, 0xFFFF_FFFF);
        regs.write(CTRL, regs.read(CTRL) | CTRL_SLU);

        // La direccion la trae la placa (P4).
        let (low, high) = (regs.read(RAL), regs.read(RAH));
        let l = low.to_le_bytes();
        let h = high.to_le_bytes();
        let mac = [l[0], l[1], l[2], l[3], h[0], h[1]];
        // El primer bit dice que es de un grupo, y ninguna placa es un grupo.
        if high & RAH_VALID == 0 || mac == [0; 6] || mac[0] & 1 != 0 {
            return Err(Failed::NoAddress);
        }
        for i in 0..128 {
            regs.write(MTA + i * 4, 0);
        }

        // Un reclamo trae lo que hubiera en esa memoria, y un descriptor viejo puede
        // parecer listo.
        core::ptr::write_bytes(shared as *mut u8, 0, size_of::<Shared>());
        for i in 0..SLOTS {
            (*shared).incoming[i].address = &raw const (*shared).received[i] as u64;
            (*shared).outgoing[i].address = &raw const (*shared).sent[i] as u64;
            // Los de mandar arrancan terminados: estan libres.
            (*shared).outgoing[i].tail[4] = DONE;
        }
        // Los dos juegos de registros estan ordenados igual, uno en cada lado.
        let ring = |base: u64, at: u64, regs: Registers| {
            regs.write(base, at as u32);
            regs.write(base + (RDBAH - RDBAL), (at >> 32) as u32);
            regs.write(base + (RDLEN - RDBAL), (SLOTS * 16) as u32);
        };
        ring(RDBAL, &raw const (*shared).incoming as u64, regs);
        ring(TDBAL, &raw const (*shared).outgoing as u64, regs);
        regs.write(RDH, 0);
        // Uno atras de la cabeza: iguales quiere decir que no hay lugar.
        regs.write(RDT, SLOTS as u32 - 1);
        regs.write(TDH, 0);
        regs.write(TDT, 0);
        // El hueco entre paquetes que manda el manual para cable de cobre.
        regs.write(TIPG, 10 | 8 << 10 | 6 << 20);
        regs.write(TCTL, TCTL_EN | TCTL_PSP | 0x0F << 4 | 0x40 << 12);
        regs.write(RCTL, RCTL_EN | RCTL_MPE | RCTL_BAM | RCTL_SECRC);
        Ok(Self { regs, shared, next_in: 0, next_out: 0, mac, received: 0, sent: 0, dropped: 0 })
    }

    pub fn has_link(&self) -> bool {
        self.regs.read(STATUS) & STATUS_LU != 0
    }

    /// La apaga. Despues de esto no escribe mas en memoria.
    pub fn stop(&self) {
        self.regs.write(RCTL, 0);
        self.regs.write(TCTL, 0);
        self.regs.write(CTRL, self.regs.read(CTRL) | CTRL_RST);
    }

    fn can_send(&self) -> bool {
        // SAFETY: `next_out` siempre es menor que SLOTS.
        unsafe { read_volatile(&raw const (*self.shared).outgoing[self.next_out].tail[4]) & DONE != 0 }
    }

    /// Le devuelve a la placa el lugar del que se leyo.
    fn give_slot_back(&mut self) {
        let slot = self.next_in;
        // SAFETY: idem. Primero se limpia y despues se avisa: al reves, la placa podria
        // escribir en un lugar que todavia dice estar listo.
        unsafe { write_volatile(&raw mut (*self.shared).incoming[slot].tail, [0; 8]) };
        self.regs.write(RDT, slot as u32);
        self.next_in = (slot + 1) % SLOTS;
    }
}

pub struct Received<'a>(&'a [u8]);
pub struct Sending<'a> {
    regs: Registers,
    shared: *mut Shared,
    next_out: &'a mut usize,
    sent: &'a mut u64,
}

impl RxToken for Received<'_> {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(self.0)
    }
}

impl TxToken for Sending<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let slot = *self.next_out;
        // SAFETY: el lugar estaba libre al armar esto, y hasta mover el indice la placa
        // no lo mira. `len` no pasa de lo que dice `capabilities`, y si pasara es un
        // panico y no una escritura afuera.
        let r = unsafe { f(&mut (&mut (*self.shared).sent[slot])[..len]) };
        let size = (len as u16).to_le_bytes();
        // SAFETY: idem.
        unsafe {
            write_volatile(
                &raw mut (*self.shared).outgoing[slot].tail,
                [size[0], size[1], 0, COMMAND, 0, 0, 0, 0],
            )
        };
        *self.next_out = (slot + 1) % SLOTS;
        *self.sent += 1;
        self.regs.write(TDT, *self.next_out as u32);
        r
    }
}

impl Device for E1000 {
    type RxToken<'a> = Received<'a>;
    type TxToken<'a> = Sending<'a>;

    fn receive(&mut self, _: Instant) -> Option<(Received<'_>, Sending<'_>)> {
        // Sin donde dejar una respuesta no se lee: el paquete espera en su lugar.
        while self.can_send() {
            let slot = self.next_in;
            // SAFETY: `slot` es menor que SLOTS.
            let tail = unsafe { read_volatile(&raw const (*self.shared).incoming[slot].tail) };
            if tail[4] & DONE == 0 {
                return None;
            }
            // Que lo de adentro del buffer no se lea de antes de que estuviera listo.
            gate::settle();
            let len = u16::from_le_bytes([tail[0], tail[1]]) as usize;
            let (status, errors) = (tail[4], tail[5]);
            // Se copia antes de devolver el lugar: despues la placa puede escribir ahi.
            static mut FRAME_COPY: [u8; BUFFER] = [0; BUFFER];
            // SAFETY: este nucleo es el unico que corre esto, y lo prestado se suelta
            // antes de volver a entrar, porque sale atado a `self`.
            let copy = unsafe { &mut *(&raw mut FRAME_COPY) };
            let whole = status & LAST != 0 && errors == 0 && len >= 14 && len <= FRAME;
            if whole {
                // SAFETY: la placa ya termino con este buffer.
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        &raw const (*self.shared).received[slot] as *const u8,
                        copy.as_mut_ptr(),
                        len,
                    )
                };
            }
            self.give_slot_back();
            if !whole || !filter::is_safe(&copy[..len]) {
                self.dropped += 1;
                continue;
            }
            self.received += 1;
            let sending = Sending {
                regs: self.regs,
                shared: self.shared,
                next_out: &mut self.next_out,
                sent: &mut self.sent,
            };
            return Some((Received(&copy[..len]), sending));
        }
        None
    }

    fn transmit(&mut self, _: Instant) -> Option<Sending<'_>> {
        self.can_send().then_some(Sending {
            regs: self.regs,
            shared: self.shared,
            next_out: &mut self.next_out,
            sent: &mut self.sent,
        })
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = FRAME;
        caps
    }
}
