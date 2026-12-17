//! La red de adentro del tunel.
//!
//! Es otra red, con sus direcciones, que existe solo entre la maquina y los que tienen
//! clave. Lo que llega hasta aca ya se sabe de quien es.
//!
//! Lleva la pila de red entera por segunda vez y no es un exceso: adentro del tunel tambien
//! se pierden paquetes, y eso lo resuelve TCP, que necesita una abajo.

use crate::settings::Door;
use crate::tunnel::PLAIN;
use smoltcp::iface::{Config, Interface, SocketSet, SocketStorage};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::time::Instant;
use smoltcp::wire::{HardwareAddress, IpAddress};

/// Lo mas largo que va adentro: lo que entra en un paquete de ethernet comun con todo lo
/// que se le agrega, tambien por IPv6. Es el numero de siempre de WireGuard.
pub const MTU: usize = 1420;
const WAITING: usize = 8;

/// Lo que quiere salir y todavia no se cifro.
pub struct Outbox {
    packets: [[u8; PLAIN]; WAITING],
    lengths: [usize; WAITING],
    count: usize,
}

impl Outbox {
    pub fn drain(&mut self, mut each: impl FnMut(&[u8])) {
        for i in 0..self.count {
            each(&self.packets[i][..self.lengths[i]]);
        }
        self.count = 0;
    }
}

/// La "placa" de adentro: lo que se acaba de descifrar, y donde dejar lo que hay que cifrar.
struct Pipe<'a> {
    incoming: Option<&'a [u8]>,
    outbox: &'a mut Outbox,
}
struct In<'a>(&'a [u8]);
struct Out<'a>(&'a mut Outbox);

impl RxToken for In<'_> {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(self.0)
    }
}
impl TxToken for Out<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let at = self.0.count;
        let r = f(&mut self.0.packets[at][..len]);
        self.0.lengths[at] = len;
        self.0.count += 1;
        r
    }
}
impl Device for Pipe<'_> {
    type RxToken<'a>
        = In<'a>
    where
        Self: 'a;
    type TxToken<'a>
        = Out<'a>
    where
        Self: 'a;

    fn receive(&mut self, _: Instant) -> Option<(In<'_>, Out<'_>)> {
        if self.outbox.count == WAITING {
            return None;
        }
        Some((In(self.incoming.take()?), Out(self.outbox)))
    }
    fn transmit(&mut self, _: Instant) -> Option<Out<'_>> {
        (self.outbox.count < WAITING).then_some(Out(self.outbox))
    }
    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = MTU;
        caps
    }
}

/// El lugar que necesita.
pub struct Room {
    sockets: [SocketStorage<'static>; 1],
    outbox: Outbox,
}

impl Room {
    /// # Safety
    ///
    /// `at` son `size_of::<Room>()` bytes en cero, alineados y de nadie mas.
    pub unsafe fn place(at: *mut Self) -> &'static mut Self {
        (&raw mut (*at).sockets).write([SocketStorage::EMPTY; 1]);
        &mut *at
    }
}

pub struct Inside {
    iface: Interface,
    sockets: SocketSet<'static>,
    outbox: &'static mut Outbox,
}

impl Inside {
    pub fn new(door: &Door, seed: u64, now: Instant, room: &'static mut Room) -> Self {
        let mut config = Config::new(HardwareAddress::Ip);
        config.random_seed = seed;
        let outbox = &mut room.outbox;
        let mut iface =
            Interface::new(config, &mut Pipe { incoming: None, outbox: &mut *outbox }, now);
        iface.update_ip_addrs(|list| {
            let _ = list.push(door.inside);
        });
        Self { iface, sockets: SocketSet::new(&mut room.sockets[..]), outbox }
    }

    /// Le entrega algo que mando `from`. Si dice venir de otro, se tira: la clave dice
    /// quien es, y la direccion la puede escribir cualquiera.
    pub fn receive(&mut self, now: Instant, from: IpAddress, packet: &[u8]) -> bool {
        if source_of(packet) != Some(from) {
            return false;
        }
        let mut pipe = Pipe { incoming: Some(packet), outbox: &mut *self.outbox };
        self.iface.poll_ingress_single(now, &mut pipe, &mut self.sockets);
        true
    }

    /// Lo que la red de adentro tenga para decir por su cuenta, y sacar todo lo que espera.
    pub fn send(&mut self, now: Instant, each: impl FnMut(&[u8])) {
        let mut pipe = Pipe { incoming: None, outbox: &mut *self.outbox };
        self.iface.poll_maintenance(now);
        self.iface.poll_egress(now, &mut pipe, &mut self.sockets);
        self.outbox.drain(each);
    }
}

pub fn source_of(packet: &[u8]) -> Option<IpAddress> {
    address_at(packet, 12, 8)
}

pub fn destination_of(packet: &[u8]) -> Option<IpAddress> {
    address_at(packet, 16, 24)
}

fn address_at(packet: &[u8], v4: usize, v6: usize) -> Option<IpAddress> {
    match packet.first()? >> 4 {
        4 => {
            let four: [u8; 4] = packet.get(v4..v4 + 4)?.try_into().ok()?;
            Some(IpAddress::Ipv4(four.into()))
        }
        6 => {
            let six: [u8; 16] = packet.get(v6..v6 + 16)?.try_into().ok()?;
            Some(IpAddress::Ipv6(six.into()))
        }
        _ => None,
    }
}
