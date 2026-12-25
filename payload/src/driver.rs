//! Cargar un driver y hablarle a la placa por el (D33), o a lo que haya en el USB (D34).
//!
//! Un driver es un binario suelto con una cabecera que dice como arrancarlo y por donde
//! llamarlo (`drivers/shim/driver.ld`). Se lo copia a su lugar, se le corrigen las
//! direcciones —igual que hace este programa consigo mismo, en `start.rs`— y se lo llama
//! con todo lo que puede tocar (`drivers/shim/shim.h`).
//!
//! **Corre con el privilegio de este nucleo.** La placa no alcanza las claves, porque el
//! IOMMU solo le deja su memoria; el driver si podria. Por eso los que van en el paquete son
//! codigo que se eligio, y no cualquiera.

use payload::filter;
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::time::Instant;
use verbs::gate;

/// El paquete de ethernet mas largo, sin su suma.
const FRAME: usize = 1514;
/// Que placas se buscan: ethernet. Cual es cual lo dice el modelo.
pub const CLASS: u32 = 0x02_00_00;
/// Y los controladores de USB: los de hoy, y los de antes.
pub const USB: [u32; 2] = [0x0C_03_30, 0x0C_03_20];
/// Cuanta memoria se le da para compartir con la placa, y cuanta para el.
pub const SHARED: u64 = 4 << 20;
pub const PRIVATE: u64 = 1 << 20;

/// Todo lo que el driver recibe. El mismo orden que `struct card` en `shim.h`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Card {
    pub config: u64,
    pub shared: u64,
    pub shared_bytes: u64,
    pub private: u64,
    pub private_bytes: u64,
    pub hz: u64,
    pub bar_bytes: [u64; 6],
    pub busdevfn: u32,
    pub dropped: u32,
    pub mac: [u8; 6],
    pub reserved: [u8; 2],
}

/// La cabecera de un driver: donde esta cada cosa, desde su principio.
#[repr(C)]
struct Header {
    magic: [u8; 8],
    image_end: u32,
    fixes: u32,
    fixes_end: u32,
    start: u32,
    receive: u32,
    send: u32,
    has_link: u32,
    stop: u32,
    disk: u32,
    disk_do: u32,
}

const MAGIC: [u8; 8] = *b"KORNDRV2";

/// Un pedido a un disco. El mismo orden que `struct disk_job` en `shim.h`, que dice que es
/// cada cosa.
#[repr(C)]
pub struct Job {
    pub disk: u32,
    pub what: u32,
    pub block: u64,
    pub count: u32,
    pub bytes: u32,
    pub at: u64,
    pub rc: i32,
    pub done: u32,
    pub blocks: u64,
    pub block_bytes: u32,
    pub reserved: u32,
}
pub const DISK_SIZE: u32 = 0;
pub const DISK_READ: u32 = 1;
pub const DISK_WRITE: u32 = 2;
pub const DISK_FLUSH: u32 = 3;
/// Cuantos discos puede haber en cada controlador.
pub const DISKS: u32 = 8;

type Start = unsafe extern "C" fn(*mut Card) -> i32;
type Receive = unsafe extern "C" fn(*mut u8, usize) -> usize;
type Send = unsafe extern "C" fn(*const u8, usize) -> i32;
type HasLink = unsafe extern "C" fn() -> i32;
type Stop = unsafe extern "C" fn();
type Disk = unsafe extern "C" fn(u32) -> u32;
type DiskDo = unsafe extern "C" fn(*mut Job) -> i32;

/// Un driver andando: una placa, o un controlador de USB con lo que tenga enchufado.
pub struct Nic {
    card: *mut Card,
    receive: Receive,
    send: Send,
    has_link: HasLink,
    stop: Stop,
    /// Solo en el de USB.
    disk: Option<(Disk, DiskDo)>,
    pub received: u64,
    pub sent: u64,
    /// Los que se tiraron por no ser de fiar. Los que tiro el driver los cuenta el.
    refused: u64,
}

/// La cabecera no es la de un driver que se sepa cargar.
pub const NOT_A_DRIVER: i32 = i32::MIN;

impl Nic {
    /// Carga el driver que esta en `image` en `live`, y arranca la placa.
    ///
    /// El error es el numero que dio el driver. `image` queda como estaba: despues de un
    /// panico se vuelve a empezar desde ahi.
    ///
    /// # Safety
    ///
    /// `image` son `bytes` legibles, `live` otros tantos escribibles y alineados a una
    /// pagina, y lo que dice `card` esta reclamado y no lo usa nadie mas.
    pub unsafe fn start(
        image: u64,
        bytes: u64,
        live: u64,
        card: *mut Card,
    ) -> Result<Self, i32> {
        // Si esto es volver a empezar, la placa sigue andando y escribiendo en la memoria
        // que se esta por rearmar. Se le saca el bus antes de tocar nada.
        let command = ((*card).config + 4) as *mut u16;
        command.write_volatile(command.read_volatile() & !(1 << 2));
        gate::settle();

        core::ptr::copy_nonoverlapping(image as *const u8, live as *mut u8, bytes as usize);
        let header = &*(live as *const Header);
        if header.magic != MAGIC || header.image_end as u64 > bytes {
            return Err(NOT_A_DRIVER);
        }
        let mut at = live + header.fixes as u64;
        while at < live + header.fixes_end as u64 {
            let [place, _, value] = (at as *const [u64; 3]).read();
            ((live + place) as *mut u64).write_unaligned(live + value);
            at += 24;
        }
        gate::make_runnable(live, bytes);

        let at = |offset: u32| (live + offset as u64) as *const ();
        let start: Start = core::mem::transmute(at(header.start));
        (*card).dropped = 0;
        match start(card) {
            0 => Ok(Self {
                card,
                receive: core::mem::transmute::<*const (), Receive>(at(header.receive)),
                send: core::mem::transmute::<*const (), Send>(at(header.send)),
                has_link: core::mem::transmute::<*const (), HasLink>(at(header.has_link)),
                stop: core::mem::transmute::<*const (), Stop>(at(header.stop)),
                disk: (header.disk != 0).then(|| {
                    (
                        core::mem::transmute::<*const (), Disk>(at(header.disk)),
                        core::mem::transmute::<*const (), DiskDo>(at(header.disk_do)),
                    )
                }),
                received: 0,
                sent: 0,
                refused: 0,
            }),
            why => Err(why),
        }
    }

    /// Con que direccion. En USB aparece y desaparece con el adaptador; ceros es que no hay.
    pub fn mac(&self) -> [u8; 6] {
        // SAFETY: la escribe el driver, que corre en este mismo nucleo.
        unsafe { (&raw const (*self.card).mac).read_volatile() }
    }

    /// Que paquetes lleva. Es lo mismo en todas.
    pub fn shape() -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = FRAME;
        caps
    }

    /// Una vuelta para el que no se esta usando: que atienda lo suyo, y lo que le llegue de
    /// la red se tira. Sin esto un USB no se entera de lo que le enchufan.
    pub fn idle(&mut self) {
        let mut scratch = [0; FRAME];
        // SAFETY: como en `receive`.
        unsafe { (self.receive)(scratch.as_mut_ptr(), scratch.len()) };
    }

    /// El numero del disco que esta en ese lugar. Cero es que no hay.
    pub fn disk(&self, which: u32) -> u32 {
        // SAFETY: el driver esta arrancado, y lo llama un solo nucleo.
        self.disk.map_or(0, |(disk, _)| unsafe { disk(which) })
    }

    /// Le pide algo a un disco. Si vuelve verdadero, se contesta solo en `job`.
    ///
    /// # Safety
    ///
    /// `job` y lo que nombra no se mueven ni se usan hasta que conteste. Contesta siempre: al
    /// disco que tarda demasiado lo abandona el driver.
    pub unsafe fn ask_disk(&mut self, job: *mut Job) -> bool {
        self.disk.is_some_and(|(_, ask)| ask(job) == 0)
    }

    pub fn has_link(&self) -> bool {
        // SAFETY: el driver esta arrancado, y lo llama un solo nucleo.
        unsafe { (self.has_link)() != 0 }
    }

    pub fn dropped(&self) -> u64 {
        // SAFETY: idem.
        self.refused + unsafe { (&raw const (*self.card).dropped).read_volatile() } as u64
    }

    /// La apaga. Despues de esto no se la usa mas.
    pub fn stop(self) {
        // SAFETY: idem.
        unsafe { (self.stop)() }
    }
}

pub struct Received<'a>(&'a [u8]);
pub struct Sending<'a> {
    send: Send,
    sent: &'a mut u64,
}

impl RxToken for Received<'_> {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(self.0)
    }
}

impl TxToken for Sending<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut frame = [0; FRAME];
        let r = f(&mut frame[..len]);
        // SAFETY: el driver copia lo que se le da antes de volver. Si la placa no tiene
        // lugar ya espero un rato; lo que igual no salio se pierde, como en cualquier red.
        if unsafe { (self.send)(frame.as_ptr(), len) } == 0 {
            *self.sent += 1;
        }
        r
    }
}

impl Device for Nic {
    type RxToken<'a> = Received<'a>;
    type TxToken<'a> = Sending<'a>;

    fn receive(&mut self, _: Instant) -> Option<(Received<'_>, Sending<'_>)> {
        static mut FRAME_COPY: [u8; FRAME] = [0; FRAME];
        // SAFETY: este nucleo es el unico que corre esto, y lo prestado se suelta antes de
        // volver a entrar, porque sale atado a `self`.
        let copy = unsafe { &mut *(&raw mut FRAME_COPY) };
        loop {
            // SAFETY: el driver no escribe mas de lo que se le dice que hay.
            let len = unsafe { (self.receive)(copy.as_mut_ptr(), copy.len()) }.min(FRAME);
            if len == 0 {
                return None;
            }
            if len < 14 || !filter::is_safe(&copy[..len]) {
                self.refused += 1;
                continue;
            }
            self.received += 1;
            let sending = Sending { send: self.send, sent: &mut self.sent };
            return Some((Received(&copy[..len]), sending));
        }
    }

    fn transmit(&mut self, _: Instant) -> Option<Sending<'_>> {
        Some(Sending { send: self.send, sent: &mut self.sent })
    }

    fn capabilities(&self) -> DeviceCapabilities {
        Self::shape()
    }
}
