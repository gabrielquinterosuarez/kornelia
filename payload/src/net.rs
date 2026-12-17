//! La red: conseguir una direccion y escuchar un puerto.
//!
//! No sabe de ninguna placa —la recibe— y por eso se prueba en la maquina de
//! desarrollo, atacandola.
//!
//! Lo que llega al puerto va al tunel, y solo lo que se pudo abrir con la clave de alguien
//! de la lista sigue adentro. A los demas no se les contesta nada.

use crate::inside::{self, destination_of, Inside, Kernel};
use crate::random::Random;
use crate::settings::{Door, Network, V4, V6};
use crate::tunnel::{Got, Tunnel, OVERHEAD, PLAIN};
use smoltcp::iface::{
    Config, Interface, PollIngressSingleResult, SocketHandle, SocketSet, SocketStorage,
};
use smoltcp::phy::Device;
use smoltcp::socket::{dhcpv4, udp};
use smoltcp::time::Instant;
use smoltcp::wire::{
    EthernetAddress, HardwareAddress, IpAddress, IpCidr, Ipv4Address, Ipv4Cidr, Ipv6Address, Ipv6Cidr,
};

/// Cuantos datagramas pueden esperar a que se los lea, y cuanto lugar ocupan.
const WAITING: usize = 16;
const BYTES: usize = 16 * 1024;

/// Cuantos paquetes se leen por vuelta.
const PER_STEP: usize = 8;

/// Cada cuanto se mira si hay claves vencidas o senales de vida que mandar.
const CHORES: u64 = 250;

/// El lugar que necesita. Lo pone el que llama, porque mide mas que una pila chica.
pub struct Room {
    sockets: [SocketStorage<'static>; 2],
    heard: [udp::PacketMetadata; WAITING],
    heard_bytes: [u8; BYTES],
    said: [udp::PacketMetadata; WAITING],
    said_bytes: [u8; BYTES],
    inside: inside::Room,
    /// Un paquete como llego, y uno abierto o por mandar.
    closed: [u8; CLOSED],
    open: [u8; CLOSED],
}

/// El datagrama mas largo que tiene sentido. Uno mas largo no es de WireGuard.
const CLOSED: usize = PLAIN + OVERHEAD;

impl Room {
    /// Lo arma en su lugar. Entero y de una vez no: es grande, y pasaria por la pila.
    ///
    /// # Safety
    ///
    /// `at` son `size_of::<Room>()` bytes alineados y de nadie mas.
    pub unsafe fn place(at: *mut Self) -> &'static mut Self {
        core::ptr::write_bytes(at, 0, 1);
        (&raw mut (*at).sockets).write([SocketStorage::EMPTY; 2]);
        (&raw mut (*at).heard).write([udp::PacketMetadata::EMPTY; WAITING]);
        (&raw mut (*at).said).write([udp::PacketMetadata::EMPTY; WAITING]);
        inside::Room::place(&raw mut (*at).inside);
        &mut *at
    }
}

/// Con que direcciones quedo la maquina. Ceros es ninguna.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Addresses {
    pub v4: [u8; 4],
    pub v4_prefix: u8,
    /// La que se alcanza desde afuera de esta red.
    pub v6: [u8; 16],
    pub v6_prefix: u8,
    /// Y la que solo vale adentro de este cable, que sale de la MAC.
    pub local: [u8; 16],
}

/// Donde esta alguien: desde que direccion habla, y a cual de las nuestras. La segunda
/// tambien importa: si se le contestara desde otra, en el camino no lo dejarian pasar.
type Where = udp::UdpMetadata;

pub struct Net {
    iface: Interface,
    sockets: SocketSet<'static>,
    dhcp: Option<SocketHandle>,
    port: SocketHandle,
    tunnel: Tunnel<IpAddress, Where>,
    inside: Inside,
    closed: &'static mut [u8; CLOSED],
    open: &'static mut [u8; CLOSED],
    next_chores: u64,
    /// Cuantos datagramas llegaron al puerto.
    pub heard: u64,
    /// Y cuantos eran de alguien con clave.
    pub trusted: u64,
}

impl Net {
    /// `None` si la lista de autorizados no entra.
    pub fn new<D: Device>(
        device: &mut D,
        mac: [u8; 6],
        mut random: Random,
        now: Instant,
        wanted: &Network,
        door: Door,
        room: &'static mut Room,
    ) -> Option<Self> {
        let mac = HardwareAddress::Ethernet(EthernetAddress(mac));
        let mut config = Config::new(mac);
        config.random_seed = u64::from_le_bytes(random.array());
        config.slaac = wanted.v6 == V6::Auto;
        let mut iface = Interface::new(config, device, now);

        let local = Ipv6Cidr::from_link_prefix(
            &Ipv6Cidr::new(Ipv6Address::new(0xFE80, 0, 0, 0, 0, 0, 0, 0), 64),
            mac,
        );
        iface.update_ip_addrs(|list| {
            // La local va siempre que haya IPv6: desde ella se le pregunta a los
            // vecinos, y sin ella la biblioteca no puede ni pedir un router.
            if let (Some(local), true) = (local, wanted.v6 != V6::Off) {
                let _ = list.push(IpCidr::Ipv6(local));
            }
            if let V4::Fixed { address, prefix, .. } = wanted.v4 {
                let _ = list.push(IpCidr::Ipv4(Ipv4Cidr::new(address.into(), prefix)));
            }
            if let V6::Fixed { address, prefix, .. } = wanted.v6 {
                let _ = list.push(IpCidr::Ipv6(Ipv6Cidr::new(address.into(), prefix)));
            }
        });
        if let V4::Fixed { router: Some(router), .. } = wanted.v4 {
            let _ = iface.routes_mut().add_default_ipv4_route(router.into());
        }
        if let V6::Fixed { router: Some(router), .. } = wanted.v6 {
            let _ = iface.routes_mut().add_default_ipv6_route(router.into());
        }

        let mut sockets = SocketSet::new(&mut room.sockets[..]);
        let mut port = udp::Socket::new(
            udp::PacketBuffer::new(&mut room.heard[..], &mut room.heard_bytes[..]),
            udp::PacketBuffer::new(&mut room.said[..], &mut room.said_bytes[..]),
        );
        // Solo falla con el puerto cero o ya abierto, y no es ninguno de los dos.
        let _ = port.bind(wanted.port);
        let port = sockets.add(port);
        let dhcp = (wanted.v4 == V4::Dhcp).then(|| sockets.add(dhcpv4::Socket::new()));
        let inner_seed = u64::from_le_bytes(random.array());
        let inside = Inside::new(&door, wanted.port, inner_seed, now, &mut room.inside);
        let mut tunnel = Tunnel::new(door.secret, random);
        for peer in door.peers {
            if !tunnel.allow(peer) {
                return None;
            }
        }
        Some(Self {
            iface,
            sockets,
            dhcp,
            port,
            tunnel,
            inside,
            closed: &mut room.closed,
            open: &mut room.open,
            next_chores: 0,
            heard: 0,
            trusted: 0,
        })
    }

    /// Una vuelta: lee lo que llego, contesta lo que haya que contestar, y mira si
    /// cambio la direccion.
    pub fn step<D: Device>(&mut self, device: &mut D, now: Instant, kernel: &mut impl Kernel) {
        // De a uno y con tope, en vez de `poll`: ese sigue mientras haya algo, asi que
        // a quien mande sin parar le alcanzaria para que no se haga nada mas. Y lee
        // el puerto recien al final, con lo que no entro ya perdido.
        self.iface.poll_maintenance(now);
        for _ in 0..PER_STEP {
            let got = self.iface.poll_ingress_single(now, device, &mut self.sockets);
            self.read_port(now);
            if got == PollIngressSingleResult::None {
                break;
            }
        }
        self.inside.serve(now, kernel);
        self.say_what_is_inside(now);
        self.chores(now);
        self.iface.poll_egress(now, device, &mut self.sockets);

        if let Some(dhcp) = self.dhcp {
            match self.sockets.get_mut::<dhcpv4::Socket>(dhcp).poll() {
                None => {}
                Some(dhcpv4::Event::Configured(lease)) => {
                    let (address, router) = (lease.address, lease.router);
                    self.move_to(Some(address), router);
                }
                Some(dhcpv4::Event::Deconfigured) => self.move_to(None, None),
            }
        }
    }

    fn read_port(&mut self, now: Instant) {
        let ms = now.total_millis() as u64;
        loop {
            let port = self.sockets.get_mut::<udp::Socket>(self.port);
            let Ok((packet, from)) = port.recv() else { return };
            self.heard += 1;
            let Some(closed) = self.closed.get_mut(..packet.len()) else { continue };
            closed.copy_from_slice(packet);
            match self.tunnel.receive(ms, from, closed, &mut self.open[..]) {
                Got::Nothing => {}
                Got::Answer(n) => {
                    // Si no hay lugar se pierde, y el otro vuelve a probar.
                    let _ = port.send_slice(&self.open[..n], from);
                }
                Got::Inside { peer, bytes } => {
                    self.trusted += 1;
                    if bytes > 0 {
                        let who = self.tunnel.peers().nth(peer).map(|p| p.inside);
                        if let Some(who) = who {
                            self.inside.receive(now, who, &self.open[..bytes]);
                            self.say_what_is_inside(now);
                        }
                    }
                }
            }
        }
    }

    /// Cifra lo que la red de adentro quiera mandar, cada cosa para quien es.
    fn say_what_is_inside(&mut self, now: Instant) {
        let ms = now.total_millis() as u64;
        let Self { inside, tunnel, sockets, port, closed, .. } = self;
        let port = sockets.get_mut::<udp::Socket>(*port);
        inside.send(now, |packet| {
            let to = destination_of(packet);
            let Some(peer) = tunnel.peers().position(|p| Some(p.inside) == to) else { return };
            if let Some((n, to)) = tunnel.send(ms, peer, packet, &mut closed[..]) {
                let _ = port.send_slice(&closed[..n], to);
            }
        });
    }

    /// Lo que hay que hacer aunque no llegue nada.
    fn chores(&mut self, now: Instant) {
        let ms = now.total_millis() as u64;
        if ms < self.next_chores {
            return;
        }
        self.next_chores = ms + CHORES;
        self.tunnel.forget_old(ms);
        while let Some(peer) = self.tunnel.owed(ms) {
            let Some((n, to)) = self.tunnel.send(ms, peer, &[], &mut self.closed[..]) else {
                return;
            };
            let port = self.sockets.get_mut::<udp::Socket>(self.port);
            let _ = port.send_slice(&self.closed[..n], to);
        }
    }

    /// Cuantas conversaciones con el kernel hubo.
    pub fn conversations(&self) -> u64 {
        self.inside.conversations
    }

    /// Cuantos estan conectados ahora.
    pub fn connected(&self, now: Instant) -> u32 {
        let ms = now.total_millis() as u64;
        let all = self.tunnel.peers().count();
        (0..all).filter(|i| self.tunnel.is_open(*i, ms)).count() as u32
    }

    /// Cambia la direccion IPv4 por la que se consiguio, o por ninguna.
    fn move_to(&mut self, address: Option<Ipv4Cidr>, router: Option<Ipv4Address>) {
        self.iface.update_ip_addrs(|list| {
            list.retain(|one| !matches!(one, IpCidr::Ipv4(_)));
            if let Some(address) = address {
                let _ = list.push(IpCidr::Ipv4(address));
            }
        });
        self.iface.routes_mut().remove_default_ipv4_route();
        if let Some(router) = router {
            let _ = self.iface.routes_mut().add_default_ipv4_route(router);
        }
    }

    pub fn addresses(&self) -> Addresses {
        let mut out = Addresses::default();
        for one in self.iface.ip_addrs() {
            match one {
                IpCidr::Ipv4(a) => (out.v4, out.v4_prefix) = (a.address().octets(), a.prefix_len()),
                IpCidr::Ipv6(a) if a.address().octets()[..2] == [0xFE, 0x80] => {
                    out.local = a.address().octets()
                }
                IpCidr::Ipv6(a) => (out.v6, out.v6_prefix) = (a.address().octets(), a.prefix_len()),
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filter;
    use crate::tunnel::{public_of, Peer};
    use boringtun::noise::{Tunn, TunnResult};
    use smoltcp::phy::{ChecksumCapabilities, DeviceCapabilities, Medium, RxToken, TxToken};
    use std::boxed::Box;
    use std::collections::VecDeque;
    use std::vec::Vec;

    const MAC: [u8; 6] = [0x52, 0x54, 0, 0x12, 0x34, 0x56];
    const ROUTER: [u8; 6] = [2, 0, 0, 0, 0, 1];
    const OUR_EUI: [u8; 8] = [0x50, 0x54, 0, 0xFF, 0xFE, 0x12, 0x34, 0x56];

    /// Un kernel al que no le entra nada.
    struct Nobody;
    impl Kernel for Nobody {
        fn ask(&mut self, _: &[u8]) -> usize {
            0
        }
        fn answers(&mut self, _: &mut [u8]) -> usize {
            0
        }
        fn forget_answers(&mut self) {}
        fn ring(&mut self) {}
    }

    const US: [u8; 32] = [0x11; 32];
    const THEM: [u8; 32] = [0x22; 32];

    /// Una placa que son dos colas.
    #[derive(Default)]
    struct Cable {
        to_us: VecDeque<Vec<u8>>,
        from_us: VecDeque<Vec<u8>>,
    }
    struct In(Vec<u8>);
    struct Out<'a>(&'a mut VecDeque<Vec<u8>>);
    impl RxToken for In {
        fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
            f(&self.0)
        }
    }
    impl TxToken for Out<'_> {
        fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
            let mut frame = std::vec![0; len];
            let r = f(&mut frame);
            self.0.push_back(frame);
            r
        }
    }
    impl Device for Cable {
        type RxToken<'a> = In;
        type TxToken<'a> = Out<'a>;
        fn receive(&mut self, _: Instant) -> Option<(In, Out<'_>)> {
            while let Some(frame) = self.to_us.pop_front() {
                if filter::is_safe(&frame) {
                    return Some((In(frame), Out(&mut self.from_us)));
                }
            }
            None
        }
        fn transmit(&mut self, _: Instant) -> Option<Out<'_>> {
            Some(Out(&mut self.from_us))
        }
        fn capabilities(&self) -> DeviceCapabilities {
            let mut caps = DeviceCapabilities::default();
            caps.medium = Medium::Ethernet;
            caps.max_transmission_unit = 1514;
            // Sin mirar sumas: un paquete roto al azar casi nunca la tiene bien, y se
            // quedaria en la puerta sin probar nada de lo de adentro.
            caps.checksum = ChecksumCapabilities::ignored();
            caps
        }
    }

    fn machine(v4: V4, v6: V6) -> (Net, Cable) {
        let mut cable = Cable::default();
        // SAFETY: el lugar es nuevo, y no se devuelve nunca.
        let room = unsafe { Room::place(Box::into_raw(Box::<Room>::new_uninit()) as *mut Room) };
        let wanted = Network { v4, v6, port: 5555 };
        let mut peers = heapless::Vec::new();
        let inside = IpAddress::v4(10, 7, 0, 2);
        let _ = peers.push(Peer { key: public_of(&THEM), shared: [0; 32], inside });
        let door = Door {
            secret: US,
            seed: [2; 32],
            inside: IpCidr::new(IpAddress::v4(10, 7, 0, 1), 24),
            peers,
        };
        let random = Random::new([1; 32]);
        let net = Net::new(&mut cable, MAC, random, Instant::from_millis(0), &wanted, door, room);
        (net.unwrap(), cable)
    }

    fn sum(parts: &[&[u8]]) -> u16 {
        let all: Vec<u8> = parts.concat();
        let mut total: u32 = all
            .chunks(2)
            .map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)]) as u32)
            .sum();
        while total > 0xFFFF {
            total = (total & 0xFFFF) + (total >> 16);
        }
        !(total as u16)
    }

    /// Un anuncio de router con ese prefijo.
    fn advert(prefix: [u8; 16], prefix_len: u8) -> Vec<u8> {
        let mut icmp = std::vec![134, 0, 0, 0, 64, 0, 0x07, 0x08, 0, 0, 0, 0, 0, 0, 0, 0];
        icmp.extend([3, 4, prefix_len, 0xC0, 0, 0, 0x0E, 0x10, 0, 0, 0x0E, 0x10, 0, 0, 0, 0]);
        icmp.extend(prefix);
        let mut from = [0; 16];
        (from[0], from[1], from[15]) = (0xFE, 0x80, 1);
        let mut to = [0; 16];
        (to[0], to[1], to[15]) = (0xFF, 2, 1);
        let c = sum(&[&from, &to, &(icmp.len() as u32).to_be_bytes(), &[0, 0, 0, 58], &icmp]);
        icmp[2..4].copy_from_slice(&c.to_be_bytes());

        let mut frame = std::vec![0x33, 0x33, 0, 0, 0, 1];
        frame.extend(ROUTER);
        frame.extend([0x86, 0xDD, 0x60, 0, 0, 0]);
        frame.extend((icmp.len() as u16).to_be_bytes());
        frame.extend([58, 255]);
        frame.extend(from);
        frame.extend(to);
        frame.extend(icmp);
        frame
    }

    const PREFIX: [u8; 16] = [0x20, 1, 0xD, 0xB8, 0, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0, 0];

    fn steps(net: &mut Net, cable: &mut Cable, from_ms: i64) {
        for i in 0..20 {
            net.step(cable, Instant::from_millis(from_ms + i * 10), &mut Nobody);
        }
    }

    #[test]
    fn the_router_gives_half_the_address_and_the_card_the_other() {
        let (mut net, mut cable) = machine(V4::Off, V6::Auto);
        steps(&mut net, &mut cable, 0);
        // Tiene que haber pedido un router sin que nadie le hable.
        assert!(cable.from_us.iter().any(|f| f[12..14] == [0x86, 0xDD] && f[54] == 133));
        cable.to_us.push_back(advert(PREFIX, 64));
        steps(&mut net, &mut cable, 1000);
        let got = net.addresses();
        assert_eq!(got.v6[..8], PREFIX[..8]);
        assert_eq!(got.v6[8..], OUR_EUI);
        assert_eq!(got.v6_prefix, 64);
        assert_eq!(got.local[..2], [0xFE, 0x80]);
        assert_eq!(got.local[8..], OUR_EUI);
    }

    /// Los dos paquetes que tiraban el programa. Sin `filter`, esto entra en panico.
    #[test]
    fn a_false_router_cannot_take_it_down() {
        let (mut net, mut cable) = machine(V4::Off, V6::Auto);
        steps(&mut net, &mut cable, 0);
        let mut group = PREFIX;
        group[0] = 0xFF;
        cable.to_us.push_back(advert(group, 64));
        cable.to_us.push_back(advert(PREFIX, 200));
        steps(&mut net, &mut cable, 1000);
        assert_eq!(net.addresses().v6, [0; 16]);
        // Y lo bueno que venga despues sigue entrando.
        cable.to_us.push_back(advert(PREFIX, 64));
        steps(&mut net, &mut cable, 2000);
        assert_eq!(net.addresses().v6[..8], PREFIX[..8]);
    }

    fn arp(target: [u8; 4]) -> Vec<u8> {
        let mut frame = std::vec![0xFF; 6];
        frame.extend(ROUTER);
        frame.extend([8, 6, 0, 1, 8, 0, 6, 4, 0, 1]);
        frame.extend(ROUTER);
        frame.extend([10, 0, 0, 1]);
        frame.extend([0; 6]);
        frame.extend(target);
        frame
    }

    const FIXED: V4 = V4::Fixed { address: [10, 0, 0, 7], prefix: 24, router: None };

    #[test]
    fn a_fixed_address_answers_for_itself_and_for_nobody_else() {
        let (mut net, mut cable) = machine(FIXED, V6::Off);
        steps(&mut net, &mut cable, 0);
        // Sin IPv6 no tiene que decir ni una palabra por su cuenta.
        assert!(cable.from_us.is_empty());
        cable.to_us.push_back(arp([10, 0, 0, 8]));
        steps(&mut net, &mut cable, 1000);
        assert!(cable.from_us.is_empty());
        cable.to_us.push_back(arp([10, 0, 0, 7]));
        steps(&mut net, &mut cable, 2000);
        let reply = cable.from_us.pop_front().expect("no contesto el ARP");
        assert_eq!(reply[..6], ROUTER);
        assert_eq!(reply[22..28], MAC);
    }

    fn udp(inside: &[u8]) -> Vec<u8> {
        let mut frame = MAC.to_vec();
        frame.extend(ROUTER);
        frame.extend([8, 0, 0x45, 0]);
        frame.extend((28 + inside.len() as u16).to_be_bytes());
        frame.extend([0, 0, 0, 0, 64, 17, 0, 0, 10, 0, 0, 1, 10, 0, 0, 7, 0x30, 0x39]);
        frame.extend(5555u16.to_be_bytes());
        frame.extend((8 + inside.len() as u16).to_be_bytes());
        frame.extend([0, 0]);
        frame.extend(inside);
        let c = sum(&[&frame[14..34]]);
        frame[24..26].copy_from_slice(&c.to_be_bytes());
        frame
    }

    /// Un ping de adentro, de ese para la maquina.
    fn ping(from: [u8; 4]) -> Vec<u8> {
        let mut icmp = std::vec![8, 0, 0, 0, 1, 2, 0, 1];
        icmp.extend(b"are you there?");
        let c = sum(&[&icmp]);
        icmp[2..4].copy_from_slice(&c.to_be_bytes());
        let mut p = std::vec![0x45, 0, 0, 20 + icmp.len() as u8, 0, 0, 0, 0, 64, 1, 0, 0];
        p.extend(from);
        p.extend([10, 7, 0, 1]);
        let c = sum(&[&p]);
        p[10..12].copy_from_slice(&c.to_be_bytes());
        p.extend(icmp);
        p
    }

    /// De punta a punta: la otra implementacion se conecta por la placa, y lo que vuelve
    /// por la placa es la respuesta cifrada a un ping que iba adentro.
    #[test]
    fn someone_with_a_key_reaches_the_inside() {
        let (mut net, mut cable) = machine(FIXED, V6::Off);
        cable.to_us.push_back(arp([10, 0, 0, 7]));
        steps(&mut net, &mut cable, 0);
        cable.from_us.clear();
        let mut them = Tunn::new(
            boringtun::x25519::StaticSecret::from(THEM),
            boringtun::x25519::PublicKey::from(public_of(&US)),
            None,
            None,
            7,
            None,
        );
        let mut out = [0; 2048];
        // El primer paquete hace que golpee; el ping queda esperando a que le abran.
        let TunnResult::WriteToNetwork(p) = them.encapsulate(&ping([10, 7, 0, 2]), &mut out)
        else {
            panic!()
        };
        cable.to_us.push_back(udp(p));
        steps(&mut net, &mut cable, 1000);
        assert_eq!(net.connected(Instant::from_millis(1200)), 0);
        let answer = cable.from_us.pop_front().expect("no le contesto a quien tiene clave");
        let mut result = them.decapsulate(None, &answer[42..], &mut out);
        while let TunnResult::WriteToNetwork(p) = result {
            cable.to_us.push_back(udp(p));
            result = them.decapsulate(None, &[], &mut out);
        }
        steps(&mut net, &mut cable, 2000);
        assert_eq!(net.connected(Instant::from_millis(2200)), 1);
        let reply = cable.from_us.pop_front().expect("no contesto el ping");
        match them.decapsulate(None, &reply[42..], &mut out) {
            TunnResult::WriteToTunnelV4(p, from) => {
                assert_eq!(from.octets(), [10, 7, 0, 1]);
                assert_eq!(p[20], 0);
                assert_eq!(p[28..], *b"are you there?");
            }
            other => panic!("{other:?}"),
        }
        // Con clave, pero diciendo ser otro de adentro: se tira.
        let TunnResult::WriteToNetwork(p) = them.encapsulate(&ping([10, 7, 0, 9]), &mut out)
        else {
            panic!()
        };
        cable.to_us.push_back(udp(p));
        let before = net.trusted;
        steps(&mut net, &mut cable, 3000);
        assert_eq!(net.trusted, before + 1);
        assert!(cable.from_us.is_empty());
    }

    fn datagram(to_port: u16) -> Vec<u8> {
        let mut frame = MAC.to_vec();
        frame.extend(ROUTER);
        frame.extend([8, 0, 0x45, 0, 0, 33, 0, 0, 0, 0, 64, 17, 0, 0]);
        frame.extend([10, 0, 0, 1, 10, 0, 0, 7, 0x30, 0x39]);
        frame.extend(to_port.to_be_bytes());
        frame.extend([0, 13, 0, 0]);
        frame.extend(b"hello");
        let c = sum(&[&frame[14..34]]);
        frame[24..26].copy_from_slice(&c.to_be_bytes());
        frame
    }

    #[test]
    fn whoever_knocks_is_counted_and_gets_no_answer() {
        let (mut net, mut cable) = machine(FIXED, V6::Off);
        cable.to_us.push_back(arp([10, 0, 0, 7]));
        steps(&mut net, &mut cable, 0);
        cable.from_us.clear();
        for _ in 0..40 {
            cable.to_us.push_back(datagram(5555));
        }
        steps(&mut net, &mut cable, 1000);
        assert_eq!(net.heard, 40);
        assert!(cable.from_us.is_empty());
    }

    /// Paquetes validos, rotos al azar de a pocos bytes. No se comprueba que entiende:
    /// se comprueba que sigue en pie.
    #[test]
    fn broken_packets_do_not_break_it() {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut roll = move |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % below as u64) as usize
        };
        let (mut net, mut cable) = machine(V4::Dhcp, V6::Auto);
        let mut now = 0;
        let mut seeds = std::vec![
            advert(PREFIX, 64),
            arp([10, 0, 0, 7]),
            datagram(5555),
            datagram(68),
        ];
        // Lo que dice ella misma tambien sirve de molde: ahi esta su pedido de DHCP, con
        // el numero que espera en la respuesta.
        steps(&mut net, &mut cable, 0);
        for mut said in cable.from_us.drain(..).collect::<Vec<_>>() {
            if said[12..14] == [8, 0] && said[23] == 17 {
                // Dado vuelta: de ser un pedido a ser una oferta, y despues un "es tuya".
                said[..6].copy_from_slice(&MAC);
                said[34..38].copy_from_slice(&[0, 67, 0, 68]);
                said[42] = 2;
                said[58..62].copy_from_slice(&[10, 0, 0, 9]);
                for kind in [2, 5] {
                    let mut offer = said.clone();
                    offer.truncate(282);
                    offer.extend([53, 1, kind, 54, 4, 10, 0, 0, 1, 1, 4, 255, 255, 255, 0]);
                    offer.extend([51, 4, 0, 0, 14, 16, 3, 4, 10, 0, 0, 1, 255]);
                    let ip_len = (offer.len() - 14) as u16;
                    offer[16..18].copy_from_slice(&ip_len.to_be_bytes());
                    offer[38..40].copy_from_slice(&(ip_len - 20).to_be_bytes());
                    seeds.push(offer);
                }
            }
            seeds.push(said);
        }
        // Que los moldes sirvan se comprueba: si ninguno entrara, romperlos no probaria
        // nada y esto pasaria igual.
        let (mut leased, mut routed) = (false, false);
        let rounds = std::env::var("ROUNDS").ok().and_then(|r| r.parse().ok()).unwrap_or(200_000);
        for _ in 0..rounds {
            let mut frame = seeds[roll(seeds.len())].clone();
            for _ in 0..roll(4) {
                let at = roll(frame.len());
                frame[at] = match roll(4) {
                    0 => 0,
                    1 => 0xFF,
                    _ => roll(256) as u8,
                };
            }
            if roll(10) == 0 {
                frame.truncate(roll(frame.len()));
            }
            cable.to_us.push_back(frame);
            now += roll(50) as i64;
            net.step(&mut cable, Instant::from_millis(now), &mut Nobody);
            cable.from_us.clear();
            let got = net.addresses();
            leased |= got.v4 != [0; 4];
            routed |= got.v6 != [0; 16];
        }
        assert!(leased && routed, "leased={leased} routed={routed}");
    }

    /// El residente corre en una pila de 64 KiB, y esto pasa por ahi.
    #[test]
    fn it_fits_in_the_stack_it_has() {
        assert!(size_of::<Net>() < 16 * 1024, "Net mide {}", size_of::<Net>());
    }
}
