//! La red de adentro del tunel.
//!
//! Es otra red, con sus direcciones, que existe solo entre la maquina y los que tienen
//! clave. Lo que llega hasta aca ya se sabe de quien es.
//!
//! Lleva la pila de red entera por segunda vez y no es un exceso: adentro del tunel tambien
//! se pierden paquetes, y eso lo resuelve TCP, que necesita una abajo.
//!
//! Por TCP habla el agente con el kernel: lo que llega va al buzon de `listen` (D28) y lo
//! que el kernel contesta vuelve por la misma conexion. **Una conversacion por vez**: si
//! llega otro, el anterior se corta. Hay un solo agente (D13), y el que vuelve despues de
//! irse sin avisar no tiene que esperar a que se venza la conexion vieja (D14).

use crate::relay::{Relay, Verdict};
use crate::settings::Door;
use crate::tunnel::PLAIN;
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet, SocketStorage};
use smoltcp::socket::tcp;
use smoltcp::time::Duration;
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::time::Instant;
use smoltcp::wire::{HardwareAddress, IpAddress};

/// Lo mas largo que va adentro: lo que entra en un paquete de ethernet comun con todo lo
/// que se le agrega, tambien por IPv6. Es el numero de siempre de WireGuard.
pub const MTU: usize = 1420;
const WAITING: usize = 8;
/// Cuantas conexiones se atienden a la vez, aunque se hable con una sola.
///
/// Una para el que esta, otra para el que llega —asi no espera a que se vaya el anterior—,
/// y una mas: al que se corta se le avisa en la vuelta siguiente, y recien despues su lugar
/// vuelve a escuchar. Sin la tercera, el que llegaba justo en ese momento encontraba la
/// puerta cerrada.
const LINES: usize = 3;
/// Lo que puede esperar en cada direccion de una conversacion.
const STREAM: usize = 16 * 1024;
/// Cada cuanto se pregunta si sigue del otro lado alguien que no dice nada, y cuanto se
/// le espera. Sin esto un agente que se fue sin avisar ocuparia el lugar para siempre.
const KEEP_ALIVE: Duration = Duration::from_secs(10);
const GIVE_UP: Duration = Duration::from_secs(45);

/// El kernel, visto desde aca: un buzon de bytes y un timbre.
pub trait Kernel {
    /// Deja todos los que entren, y dice cuantos.
    fn ask(&mut self, bytes: &[u8]) -> usize;
    /// Trae los que haya, hasta llenar `out`.
    fn answers(&mut self, out: &mut [u8]) -> usize;
    /// Tira todo lo que haya para leer.
    fn forget_answers(&mut self);
    /// Le avisa que hay algo.
    fn ring(&mut self);
}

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
    sockets: [SocketStorage<'static>; LINES],
    outbox: Outbox,
    streams: [[u8; STREAM]; 2 * LINES],
    answers: [u8; 2048],
}

impl Room {
    /// # Safety
    ///
    /// `at` son `size_of::<Room>()` bytes en cero, alineados y de nadie mas.
    pub unsafe fn place(at: *mut Self) -> &'static mut Self {
        (&raw mut (*at).sockets).write([SocketStorage::EMPTY; LINES]);
        &mut *at
    }
}

pub struct Inside {
    iface: Interface,
    sockets: SocketSet<'static>,
    outbox: &'static mut Outbox,
    lines: [SocketHandle; LINES],
    /// Cual es la conversacion de ahora.
    talking: Option<usize>,
    relay: Relay,
    /// Si ya se tiro lo que habia quedado en el buzon de antes de arrancar.
    started: bool,
    answers: &'static mut [u8; 2048],
    port: u16,
    /// Cuantas conversaciones hubo.
    pub conversations: u64,
}

impl Inside {
    pub fn new(door: &Door, port: u16, seed: u64, now: Instant, room: &'static mut Room) -> Self {
        let mut config = Config::new(HardwareAddress::Ip);
        config.random_seed = seed;
        let outbox = &mut room.outbox;
        let mut iface =
            Interface::new(config, &mut Pipe { incoming: None, outbox: &mut *outbox }, now);
        iface.update_ip_addrs(|list| {
            let _ = list.push(door.inside);
        });
        let mut sockets = SocketSet::new(&mut room.sockets[..]);
        let [a, b, c, d, e, f] = &mut room.streams;
        let mut line = |rx: &'static mut [u8; STREAM], tx: &'static mut [u8; STREAM]| {
            let mut s = tcp::Socket::new(tcp::SocketBuffer::new(&mut rx[..]), tcp::SocketBuffer::new(&mut tx[..]));
            s.set_keep_alive(Some(KEEP_ALIVE));
            s.set_timeout(Some(GIVE_UP));
            sockets.add(s)
        };
        let lines = [line(a, b), line(c, d), line(e, f)];
        Self {
            iface,
            sockets,
            outbox,
            lines,
            talking: None,
            relay: Relay::new(now.total_millis() as u64),
            started: false,
            answers: &mut room.answers,
            port,
            conversations: 0,
        }
    }

    /// Pasa bytes entre la conversacion y el kernel, en las dos direcciones.
    pub fn serve(&mut self, now: Instant, kernel: &mut impl Kernel) {
        let ms = now.total_millis() as u64;
        for (i, line) in self.lines.iter().enumerate() {
            let s = self.sockets.get_mut::<tcp::Socket>(*line);
            if s.state() == tcp::State::Closed {
                let _ = s.listen(self.port);
            }
            // Llego alguien nuevo: el que estaba se corta. Tambien si ya se fue: lo que haya
            // dicho antes de irse se atiende igual, y si no se lo tomara quedaria ocupando el
            // lugar para siempre.
            let arrived = matches!(s.state(), tcp::State::Established | tcp::State::CloseWait);
            if arrived && self.talking != Some(i) {
                if let Some(old) = self.talking {
                    self.sockets.get_mut::<tcp::Socket>(self.lines[old]).abort();
                }
                self.talking = Some(i);
                self.relay.someone_else(ms);
                self.conversations += 1;
                break;
            }
        }
        // Se fue solo, y ya se leyo todo lo que dijo.
        if let Some(i) = self.talking {
            let s = self.sockets.get::<tcp::Socket>(self.lines[i]);
            if !s.may_recv() && !s.can_recv() {
                self.sockets.get_mut::<tcp::Socket>(self.lines[i]).abort();
                self.talking = None;
                self.relay.someone_else(ms);
            }
        }

        if !self.relay.may_ask(ms) {
            return;
        }
        if !self.started {
            // Lo que haya en el buzon es de antes de arrancar, y no se sabe de quien.
            kernel.forget_answers();
            self.started = true;
        }
        let relay = &mut self.relay;
        let talking = self.talking.map(|i| self.lines[i]);
        if let Some(line) = talking {
            let s = self.sockets.get_mut::<tcp::Socket>(line);
            let mut said = 0;
            let mut verdict = Verdict::Fine;
            while verdict == Verdict::Fine && s.can_recv() {
                let took = s.recv(|bytes| {
                    let taken = kernel.ask(bytes);
                    verdict = relay.asked_bytes(ms, &bytes[..taken]);
                    (taken, taken)
                });
                match took {
                    Ok(0) | Err(_) => break,
                    Ok(n) => said += n,
                }
            }
            if said > 0 {
                kernel.ring();
            }
            if verdict == Verdict::HangUp {
                s.abort();
                self.talking = None;
                relay.someone_else(ms);
            }
        }

        // Las respuestas. Sin nadie conectado se leen igual: son de alguien que se fue.
        loop {
            let room = match self.talking {
                Some(i) => self.sockets.get::<tcp::Socket>(self.lines[i]).send_capacity()
                    - self.sockets.get::<tcp::Socket>(self.lines[i]).send_queue(),
                None => self.answers.len(),
            };
            let n = kernel.answers(&mut self.answers[..room.min(2048)]);
            if n == 0 {
                return;
            }
            let (drop, give) = self.relay.answered_bytes(&self.answers[..n]);
            if let (Some(i), true) = (self.talking, give > 0) {
                let s = self.sockets.get_mut::<tcp::Socket>(self.lines[i]);
                let _ = s.send_slice(&self.answers[drop..drop + give]);
            }
        }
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
