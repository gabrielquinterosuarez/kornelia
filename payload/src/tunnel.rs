//! La puerta: WireGuard, del lado que **responde** (D31).
//!
//! # Que hace y que no
//!
//! La negociacion de claves la hace `snow`. Lo de aca es lo que la rodea: el formato de
//! los paquetes, a quien se le cree, y hasta cuando.
//!
//! Solo responde: nunca empieza una conexion. El que se conecta es el agente, y no tener
//! la otra mitad es codigo que no hay que defender.
//!
//! # A quien no le contesta
//!
//! A nadie que no este en la lista, ni para decirle que no. Los dos filtros van en orden
//! de lo que cuestan: primero una suma que solo puede hacer quien **conoce la clave
//! publica de la maquina**, que es barata, y recien despues las cuentas caras. Asi el que
//! manda basura no consigue hacerla trabajar.
//!
//! # Lo que falta, a proposito
//!
//! WireGuard tiene un mecanismo para cuando lo inundan de conexiones bien armadas (las
//! *cookies*). Aca hay un tope por segundo. Quien conozca la clave publica puede gastar
//! ese tope y demorar que otro entre; no entrar.

use crate::random::Random;
use alloc::boxed::Box;
use blake2::digest::{consts::U16, Digest, KeyInit, Mac};
use blake2::{Blake2s256, Blake2sMac};
use snow::params::{CipherChoice, DHChoice, HashChoice};
use snow::resolvers::{BoxedCryptoResolver, CryptoResolver, DefaultResolver};
use snow::types::{Cipher, Dh, Hash};
use snow::StatelessTransportState;
use x25519_dalek::{PublicKey, StaticSecret};

const PATTERN: &str = "Noise_IKpsk2_25519_ChaChaPoly_BLAKE2s";
const IDENTIFIER: &[u8] = b"WireGuard v1 zx2c4 Jason@zx2c4.com";

const KNOCK: u32 = 1;
const ANSWER: u32 = 2;
const DATA: u32 = 4;
const KNOCK_BYTES: usize = 148;
pub const ANSWER_BYTES: usize = 92;
/// Lo que ocupa la cabecera de un paquete de datos.
const HEADER: usize = 16;
/// Y lo que ocupa la firma.
const TAG: usize = 16;
/// Cuanto agranda un paquete, con el relleno que esconde su largo exacto.
pub const OVERHEAD: usize = HEADER + TAG + 15;

/// Los plazos, en milisegundos. Son los de WireGuard: si un lado usara otros, una punta
/// daria por buena una conexion que la otra ya olvido.
const EXPIRES: u64 = 180_000;
const KEEPALIVE: u64 = 10_000;
/// Cuantos paquetes con una misma clave, por las dudas de que el plazo no alcance.
const MESSAGES: u64 = 1 << 60;
/// Cada cuanto, como mucho, se hace la cuenta cara de una conexion nueva, en promedio, y
/// cuantas pueden venir juntas.
const KNOCK_EVERY: u64 = 20;
const KNOCKS_TOGETHER: u64 = 20;

/// Cuantos pueden tener clave.
pub const PEERS: usize = 8;

/// Alguien autorizado.
#[derive(Clone)]
pub struct Peer<A> {
    /// Su clave publica.
    pub key: [u8; 32],
    /// Una clave compartida ademas de las otras, o ceros.
    pub shared: [u8; 32],
    /// Que direccion usa adentro del tunel. No se le acepta otra: si no, uno se podria
    /// hacer pasar por otro de la lista.
    pub inside: A,
}

struct Known<A, E> {
    peer: Peer<A>,
    /// Con que empieza la suma de lo que se le manda.
    mac_key: [u8; 32],
    /// Cuando dijo que era la ultima vez que golpeo. Una fecha igual o anterior es
    /// alguien repitiendo un paquete viejo.
    last_knock: [u8; 12],
    /// Las claves: ver `CURRENT`, `PREVIOUS` y `NEXT`.
    sessions: [Option<Session>; 3],
    /// Desde donde habla. Solo lo cambia un paquete que se pudo abrir.
    from: Option<E>,
    /// Desde cuando se le debe una senal de vida.
    owes_since: Option<u64>,
}

/// La que se esta usando.
const CURRENT: usize = 0;
/// La de antes: puede quedar algun paquete viajando.
const PREVIOUS: usize = 1;
/// La que se acordo y todavia no se confirmo.
const NEXT: usize = 2;

struct Session {
    ours: u32,
    theirs: u32,
    noise: StatelessTransportState,
    born: u64,
    sent: u64,
    seen: Seen,
}

impl Session {
    fn is_alive(&self, now: u64) -> bool {
        now.saturating_sub(self.born) < EXPIRES
    }
}

/// Que paquetes ya llegaron, para no aceptar ninguno dos veces.
///
/// Van numerados, pero en una red pueden llegar desordenados: se recuerdan los ultimos, y
/// lo mas viejo que eso se tira sin averiguar.
struct Seen {
    /// Uno mas que el numero mas alto visto.
    next: u64,
    bits: [u64; Seen::WORDS],
}

impl Seen {
    const WORDS: usize = 32;
    /// Una palabra menos que el total: la mas nueva se esta llenando.
    const REACH: u64 = (Self::WORDS as u64 - 1) * 64;

    fn is_new(&self, n: u64) -> bool {
        if n >= self.next {
            return true;
        }
        self.next - n <= Self::REACH && self.bits[Self::word(n)] & 1 << (n % 64) == 0
    }

    fn mark(&mut self, n: u64) {
        if n >= self.next {
            // Las palabras que se empiezan a usar traen lo de una vuelta anterior.
            let old = self.next.wrapping_sub(1) / 64;
            let first = if self.next == 0 { 0 } else { old + 1 };
            let last = n / 64;
            for word in first.max(last.saturating_sub(Self::WORDS as u64 - 1))..=last {
                self.bits[(word % Self::WORDS as u64) as usize] = 0;
            }
            self.next = n + 1;
        }
        self.bits[Self::word(n)] |= 1 << (n % 64);
    }

    fn word(n: u64) -> usize {
        (n / 64 % Self::WORDS as u64) as usize
    }
}

/// Que hacer con un paquete que llego.
#[derive(Debug, PartialEq, Eq)]
pub enum Got {
    /// Nada, ni decirlo.
    Nothing,
    /// Mandarle esto de vuelta al mismo lugar: son los primeros bytes de `out`.
    Answer(usize),
    /// Es de ese, y lo que mando esta en `out`. Cero es solo una senal de vida.
    Inside { peer: usize, bytes: usize },
}

pub struct Tunnel<A, E> {
    secret: [u8; 32],
    /// Con que tiene que venir hecha la suma de quien golpea.
    mac_key: [u8; 32],
    peers: heapless::Vec<Known<A, E>, PEERS>,
    random: Random,
    /// Hasta cuando esta gastado el tope de conexiones nuevas.
    knocks_until: u64,
}

impl<A, E: Copy> Tunnel<A, E> {
    pub fn new(secret: [u8; 32], random: Random) -> Self {
        let public = public_of(&secret);
        Self {
            secret,
            mac_key: mac_key(&public),
            peers: heapless::Vec::new(),
            random,
            knocks_until: 0,
        }
    }

    /// Autoriza a alguien. `false` si no entran mas o ya estaba.
    pub fn allow(&mut self, peer: Peer<A>) -> bool {
        if self.peers.iter().any(|p| p.peer.key == peer.key) {
            return false;
        }
        let mac_key = mac_key(&peer.key);
        self.peers
            .push(Known {
                peer,
                mac_key,
                last_knock: [0; 12],
                sessions: [None, None, None],
                from: None,
                owes_since: None,
            })
            .is_ok()
    }

    pub fn peers(&self) -> impl Iterator<Item = &Peer<A>> {
        self.peers.iter().map(|p| &p.peer)
    }

    /// Si hay por donde hablarle a ese.
    pub fn is_open(&self, peer: usize, now: u64) -> bool {
        self.peers.get(peer).is_some_and(|p| {
            p.from.is_some() && p.sessions[CURRENT].as_ref().is_some_and(|s| s.is_alive(now))
        })
    }

    /// Mira un paquete que llego. `out` tiene que ser por lo menos tan largo como el.
    pub fn receive(&mut self, now: u64, from: E, packet: &[u8], out: &mut [u8]) -> Got {
        let answer = match word(packet, 0) {
            Some(KNOCK) => self.knock(now, packet, out).map(Got::Answer),
            Some(DATA) => self.data(now, from, packet, out),
            _ => None,
        };
        answer.unwrap_or(Got::Nothing)
    }

    /// Alguien quiere conectarse.
    fn knock(&mut self, now: u64, packet: &[u8], out: &mut [u8]) -> Option<usize> {
        if packet.len() != KNOCK_BYTES || out.len() < ANSWER_BYTES {
            return None;
        }
        check_mac(&self.mac_key, &packet[..116], &packet[116..132])?;

        // Hasta aca fue barato. Cada una de las que siguen gasta un pedazo del tope.
        let spent = self.knocks_until.max(now) + KNOCK_EVERY;
        if spent > now + KNOCK_EVERY * KNOCKS_TOGETHER {
            return None;
        }
        self.knocks_until = spent;

        let seed = self.random.array();
        let mut noise =
            snow::Builder::with_resolver(PATTERN.parse().ok()?, Box::new(Resolver(seed)))
                .local_private_key(&self.secret)
                .ok()?
                .prologue(IDENTIFIER)
                .ok()?
                .build_responder()
                .ok()?;
        let mut when = [0; 12];
        if noise.read_message(&packet[8..116], &mut when).ok()? != when.len() {
            return None;
        }
        // Recien aca se sabe quien dice ser, y que lo es.
        let who = noise.get_remote_static()?;
        let at = self.peers.iter().position(|p| p.peer.key == who)?;
        if when <= self.peers[at].last_knock {
            return None;
        }
        noise.set_psk(2, &self.peers[at].peer.shared).ok()?;

        let ours = self.fresh_index();
        let theirs = word(packet, 4)?;
        let answer = &mut out[..ANSWER_BYTES];
        answer.fill(0);
        answer[..4].copy_from_slice(&ANSWER.to_le_bytes());
        answer[4..8].copy_from_slice(&ours.to_le_bytes());
        answer[8..12].copy_from_slice(&theirs.to_le_bytes());
        if noise.write_message(&[], &mut answer[12..60]).ok()? != 48 {
            return None;
        }
        let known = &mut self.peers[at];
        let mac = mac(&known.mac_key, &answer[..60]);
        answer[60..76].copy_from_slice(&mac);

        known.last_knock = when;
        // Queda en espera y la que habia sigue andando: hasta que no mande algo con la
        // clave nueva, esto lo pudo haber mandado alguien que guardo un paquete viejo.
        known.sessions[NEXT] = Some(Session {
            ours,
            theirs,
            noise: noise.into_stateless_transport_mode().ok()?,
            born: now,
            sent: 0,
            seen: Seen { next: 0, bits: [0; Seen::WORDS] },
        });
        Some(ANSWER_BYTES)
    }

    /// Alguien conectado mando algo.
    fn data(&mut self, now: u64, from: E, packet: &[u8], out: &mut [u8]) -> Option<Got> {
        if packet.len() < HEADER + TAG || out.len() < packet.len() {
            return None;
        }
        let index = word(packet, 4)?;
        let number = u64::from_le_bytes(packet[8..16].try_into().ok()?);
        if number >= MESSAGES {
            return None;
        }
        for (at, known) in self.peers.iter_mut().enumerate() {
            let Some(which) =
                known.sessions.iter().position(|s| s.as_ref().is_some_and(|s| s.ours == index))
            else {
                continue;
            };
            let session = known.sessions[which].as_mut()?;
            if !session.is_alive(now) || !session.seen.is_new(number) {
                return None;
            }
            let bytes = session.noise.read_message(number, &packet[HEADER..], out).ok()?;
            // Se anota **despues** de abrirlo: si no, cualquiera podria gastar numeros.
            session.seen.mark(number);
            known.from = Some(from);
            if which == NEXT {
                // Lo mando con la clave nueva, asi que la tiene. Ahora si.
                known.sessions[PREVIOUS] = known.sessions[CURRENT].take();
                known.sessions[CURRENT] = known.sessions[NEXT].take();
            }
            if bytes > 0 {
                known.owes_since.get_or_insert(now);
            }
            return Some(Got::Inside { peer: at, bytes });
        }
        None
    }

    /// Cierra un paquete para ese y dice a donde mandarlo. Vacio es una senal de vida.
    ///
    /// `None` si no esta conectado: esta punta no puede ir a buscarlo.
    pub fn send(
        &mut self,
        now: u64,
        peer: usize,
        inside: &[u8],
        out: &mut [u8],
    ) -> Option<(usize, E)> {
        let known = self.peers.get_mut(peer)?;
        let to = known.from?;
        let session = known.sessions[CURRENT].as_mut()?;
        if !session.is_alive(now) || session.sent >= MESSAGES {
            return None;
        }
        // Se rellena a un multiplo de 16 para no contar el largo exacto de lo que va.
        let padded = inside.len().next_multiple_of(16);
        let total = HEADER + padded + TAG;
        if out.len() < total || padded > PLAIN {
            return None;
        }
        let mut plain = [0; PLAIN];
        plain[..inside.len()].copy_from_slice(inside);
        out[..4].copy_from_slice(&DATA.to_le_bytes());
        out[4..8].copy_from_slice(&session.theirs.to_le_bytes());
        out[8..16].copy_from_slice(&session.sent.to_le_bytes());
        // Se gasta el numero antes de usarlo: dos paquetes con el mismo numero y la misma
        // clave dejan leer los dos.
        let number = session.sent;
        session.sent += 1;
        session.noise.write_message(number, &plain[..padded], &mut out[HEADER..total]).ok()?;
        known.owes_since = None;
        Some((total, to))
    }

    /// A quien hay que darle una senal de vida: mando algo hace rato y no se le contesto
    /// nada. Sin eso la otra punta cree que se corto, y vuelve a empezar.
    pub fn owed(&self, now: u64) -> Option<usize> {
        self.peers.iter().position(|p| p.owes_since.is_some_and(|t| now - t >= KEEPALIVE))
    }

    /// Tira las claves vencidas. Que no esten es mejor que no usarlas.
    pub fn forget_old(&mut self, now: u64) {
        for known in &mut self.peers {
            for slot in &mut known.sessions {
                if slot.as_ref().is_some_and(|s| !s.is_alive(now)) {
                    *slot = None;
                }
            }
            if known.sessions[CURRENT].is_none() {
                known.owes_since = None;
            }
        }
    }

    /// Un nombre para la conexion, que no este usando otra.
    fn fresh_index(&mut self) -> u32 {
        loop {
            let index = u32::from_le_bytes(self.random.array());
            let mut all = self.peers.iter().flat_map(|p| p.sessions.iter().flatten());
            let used = all.any(|s| s.ours == index);
            if !used {
                return index;
            }
        }
    }
}

/// Lo mas largo que puede ir adentro.
pub const PLAIN: usize = 1440;

pub fn public_of(secret: &[u8; 32]) -> [u8; 32] {
    PublicKey::from(&StaticSecret::from(*secret)).to_bytes()
}

fn word(packet: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(packet.get(at..at + 4)?.try_into().ok()?))
}

fn mac_key(public: &[u8; 32]) -> [u8; 32] {
    let mut hash = Blake2s256::new();
    hash.update(b"mac1----");
    hash.update(public);
    hash.finalize().into()
}

fn keyed(key: &[u8; 32], over: &[u8]) -> Blake2sMac<U16> {
    let mut mac = <Blake2sMac<U16> as KeyInit>::new_from_slice(key).expect("32 bytes fit");
    mac.update(over);
    mac
}

fn mac(key: &[u8; 32], over: &[u8]) -> [u8; 16] {
    keyed(key, over).finalize().into_bytes().into()
}

/// Comparada en tiempo parejo: si tardara mas cuanto mas se parece, se podria ir
/// adivinando de a un byte.
fn check_mac(key: &[u8; 32], over: &[u8], got: &[u8]) -> Option<()> {
    keyed(key, over).verify_slice(got).ok()
}

/// Los cifrados de siempre, y el azar de aca: `snow` iria a pedirselo al sistema
/// operativo, y no hay.
struct Resolver([u8; 32]);

impl CryptoResolver for Resolver {
    fn resolve_rng(&self) -> Option<Box<dyn snow::types::Random>> {
        Some(Box::new(ForSnow(Random::new(self.0))))
    }
    fn resolve_dh(&self, choice: &DHChoice) -> Option<Box<dyn Dh>> {
        DefaultResolver.resolve_dh(choice)
    }
    fn resolve_hash(&self, choice: &HashChoice) -> Option<Box<dyn Hash>> {
        DefaultResolver.resolve_hash(choice)
    }
    fn resolve_cipher(&self, choice: &CipherChoice) -> Option<Box<dyn Cipher>> {
        DefaultResolver.resolve_cipher(choice)
    }
}
const _: fn(Resolver) -> BoxedCryptoResolver = |r| Box::new(r);

struct ForSnow(Random);

impl snow::types::Random for ForSnow {
    fn try_fill_bytes(&mut self, out: &mut [u8]) -> Result<(), snow::Error> {
        self.0.fill(out);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use boringtun::noise::{Tunn, TunnResult};
    use std::vec::Vec;

    const US: [u8; 32] = [0x11; 32];
    const THEM: [u8; 32] = [0x22; 32];
    const STRANGER: [u8; 32] = [0x33; 32];
    /// Un paquete IPv4 de 20 bytes, que es lo minimo que la otra punta deja pasar.
    const PACKET: [u8; 20] =
        [0x45, 0, 0, 20, 0, 0, 0, 0, 64, 59, 0, 0, 10, 7, 0, 2, 10, 7, 0, 1];

    fn ours(shared: [u8; 32]) -> Tunnel<(), u8> {
        let mut t = Tunnel::new(US, Random::new([9; 32]));
        assert!(t.allow(Peer { key: public_of(&THEM), shared, inside: () }));
        t
    }

    /// La otra punta, que es la de Cloudflare.
    fn theirs(secret: [u8; 32], shared: Option<[u8; 32]>) -> Tunn {
        Tunn::new(
            boringtun::x25519::StaticSecret::from(secret),
            boringtun::x25519::PublicKey::from(public_of(&US)),
            shared,
            None,
            7,
            None,
        )
    }

    fn knock(t: &mut Tunn) -> Vec<u8> {
        let mut out = [0; 2048];
        match t.format_handshake_initiation(&mut out, true) {
            TunnResult::WriteToNetwork(p) => p.to_vec(),
            _ => panic!("no golpeo"),
        }
    }

    /// Golpea, y le pasa la respuesta. Devuelve lo primero que manda con la clave nueva.
    fn connect(us: &mut Tunnel<(), u8>, them: &mut Tunn, now: u64) -> Vec<u8> {
        let mut out = [0; 2048];
        let Got::Answer(n) = us.receive(now, 1, &knock(them), &mut out) else {
            panic!("no contesto")
        };
        let mut room = [0; 2048];
        match them.decapsulate(None, &out[..n], &mut room) {
            TunnResult::WriteToNetwork(p) => p.to_vec(),
            other => panic!("no entendio la respuesta: {other:?}"),
        }
    }

    fn seal(them: &mut Tunn, inside: &[u8]) -> Vec<u8> {
        let mut out = [0; 2048];
        match them.encapsulate(inside, &mut out) {
            TunnResult::WriteToNetwork(p) => p.to_vec(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_other_implementation_gets_in_and_both_ways_work() {
        for shared in [None, Some([5; 32])] {
            let mut us = ours(shared.unwrap_or([0; 32]));
            let mut them = theirs(THEM, shared);
            let mut out = [0; 2048];
            let first = connect(&mut us, &mut them, 0);
            // Todavia no se sabe si tiene la clave: no hay por donde hablarle.
            assert!(!us.is_open(0, 0));
            assert_eq!(us.receive(1, 1, &first, &mut out), Got::Inside { peer: 0, bytes: 0 });
            assert!(us.is_open(0, 1));

            let sealed = seal(&mut them, &PACKET);
            assert_eq!(us.receive(2, 1, &sealed, &mut out), Got::Inside { peer: 0, bytes: 20 });
            assert_eq!(out[..20], PACKET);
            // Y de vuelta, a donde hablo por ultima vez.
            let (n, to) = us.send(3, 0, &PACKET, &mut out).unwrap();
            assert_eq!(to, 1);
            let mut room = [0; 2048];
            match them.decapsulate(None, &out[..n], &mut room) {
                TunnResult::WriteToTunnelV4(p, _) => assert_eq!(p, PACKET),
                other => panic!("{other:?}"),
            };
        }
    }

    #[test]
    fn whoever_is_not_on_the_list_hears_nothing() {
        let mut us = ours([0; 32]);
        let mut out = [0; 2048];
        // Con otra clave, aunque sepa la publica de la maquina.
        let stranger = knock(&mut theirs(STRANGER, None));
        assert_eq!(us.receive(0, 1, &stranger, &mut out), Got::Nothing);
        // Con la clave buena, pero sin saber cual es la de la maquina: se cae en la suma.
        let mut blind = knock(&mut theirs(THEM, None));
        blind[116] ^= 1;
        assert_eq!(us.receive(0, 1, &blind, &mut out), Got::Nothing);
        // Y sin la clave compartida **entra en apariencia**, pero no puede decir nada: lo
        // que no abre la respuesta no sabe la clave que salio.
        let mut us = ours([5; 32]);
        let mut them = theirs(THEM, None);
        let Got::Answer(n) = us.receive(0, 1, &knock(&mut them), &mut out) else { panic!() };
        let mut room = [0; 2048];
        assert!(matches!(them.decapsulate(None, &out[..n], &mut room), TunnResult::Err(_)));
        assert!(!us.is_open(0, 0));
    }

    #[test]
    fn nothing_is_accepted_twice() {
        let mut us = ours([0; 32]);
        let mut them = theirs(THEM, None);
        let mut out = [0; 2048];
        let hello = knock(&mut them);
        assert!(matches!(us.receive(0, 1, &hello, &mut out), Got::Answer(_)));
        assert_eq!(us.receive(5, 1, &hello, &mut out), Got::Nothing);

        std::thread::sleep(std::time::Duration::from_millis(30));
        let first = connect(&mut us, &mut them, 100);
        us.receive(100, 1, &first, &mut out);
        let a = seal(&mut them, &PACKET);
        let b = seal(&mut them, &PACKET);
        // Desordenados si, repetidos no.
        let good = Got::Inside { peer: 0, bytes: 20 };
        assert_eq!(us.receive(101, 1, &b, &mut out), good);
        assert_eq!(us.receive(101, 1, &a, &mut out), good);
        assert_eq!(us.receive(101, 1, &a, &mut out), Got::Nothing);
        assert_eq!(us.receive(101, 1, &b, &mut out), Got::Nothing);
    }

    #[test]
    fn a_touched_packet_changes_nothing() {
        let mut us = ours([0; 32]);
        let mut them = theirs(THEM, None);
        let mut out = [0; 2048];
        let first = connect(&mut us, &mut them, 0);
        us.receive(0, 1, &first, &mut out);
        let good = seal(&mut them, &PACKET);
        for at in 0..good.len() {
            let mut bad = good.clone();
            bad[at] ^= 0x40;
            // Viene de otro lado: si lo aceptara, se llevaria las respuestas.
            assert_eq!(us.receive(1, 99, &bad, &mut out), Got::Nothing, "byte {at}");
        }
        // Ninguno gasto el numero del bueno, ni cambio a donde se contesta.
        assert_eq!(us.send(1, 0, &PACKET, &mut out).unwrap().1, 1);
        assert_eq!(us.receive(1, 1, &good, &mut out), Got::Inside { peer: 0, bytes: 20 });
    }

    /// Un golpe guardado de antes no puede cortar la conexion que esta andando.
    #[test]
    fn a_new_knock_does_not_cut_what_is_working() {
        let mut us = ours([0; 32]);
        let mut them = theirs(THEM, None);
        let mut out = [0; 2048];
        let first = connect(&mut us, &mut them, 0);
        us.receive(0, 1, &first, &mut out);
        std::thread::sleep(std::time::Duration::from_millis(30));
        let again = knock(&mut them);
        assert!(matches!(us.receive(100, 66, &again, &mut out), Got::Answer(_)));
        // Lo nuevo sin confirmar; lo viejo sigue, y hacia el mismo lugar.
        assert_eq!(us.send(101, 0, &PACKET, &mut out).unwrap().1, 1);
    }

    #[test]
    fn keys_do_not_last_forever() {
        let mut us = ours([0; 32]);
        let mut them = theirs(THEM, None);
        let mut out = [0; 2048];
        let first = connect(&mut us, &mut them, 0);
        us.receive(0, 1, &first, &mut out);
        let late = seal(&mut them, &PACKET);
        assert!(us.send(EXPIRES - 1, 0, &PACKET, &mut out).is_some());
        assert!(us.send(EXPIRES, 0, &PACKET, &mut out).is_none());
        assert_eq!(us.receive(EXPIRES, 1, &late, &mut out), Got::Nothing);
        us.forget_old(EXPIRES);
        assert!(us.peers[0].sessions[CURRENT].is_none());
    }

    #[test]
    fn whoever_spoke_gets_a_sign_of_life() {
        let mut us = ours([0; 32]);
        let mut them = theirs(THEM, None);
        let mut out = [0; 2048];
        let first = connect(&mut us, &mut them, 0);
        us.receive(0, 1, &first, &mut out);
        // Una senal de vida no se contesta con otra: seria para siempre.
        assert_eq!(us.owed(60_000), None);
        let said = seal(&mut them, &PACKET);
        us.receive(1000, 1, &said, &mut out);
        assert_eq!(us.owed(10_999), None);
        assert_eq!(us.owed(11_000), Some(0));
        let (n, _) = us.send(11_000, 0, &[], &mut out).unwrap();
        assert_eq!(n, 32);
        assert_eq!(us.owed(60_000), None);
    }

    #[test]
    fn a_flood_of_knocks_has_a_ceiling() {
        let mut us = ours([0; 32]);
        let mut out = [0; 2048];
        let mut stranger = theirs(STRANGER, None);
        for _ in 0..KNOCKS_TOGETHER {
            us.receive(0, 1, &knock(&mut stranger), &mut out);
        }
        // Gastado: ni el que tiene clave pasa. Y a los 20 ms hay lugar de nuevo.
        let hello = knock(&mut theirs(THEM, None));
        assert_eq!(us.receive(0, 1, &hello, &mut out), Got::Nothing);
        assert!(matches!(us.receive(KNOCK_EVERY, 1, &hello, &mut out), Got::Answer(_)));
    }

    /// Contra una lista que no olvida nada, con numeros que saltan de todas las formas.
    #[test]
    fn the_window_agrees_with_a_list_that_forgets_nothing() {
        let mut state = 88172645463325252u64;
        let mut roll = move |below: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % below
        };
        for start in [0, 5, MESSAGES - 100_000] {
            let mut seen = Seen { next: 0, bits: [0; Seen::WORDS] };
            let mut all = std::collections::HashSet::new();
            let mut top = start;
            for _ in 0..200_000 {
                let n = match roll(10) {
                    0 => top + roll(5000),
                    1..=5 => top + roll(3),
                    _ => top.saturating_sub(roll(3000)),
                };
                let fits = seen.next <= n || seen.next - n <= Seen::REACH;
                assert_eq!(seen.is_new(n), fits && !all.contains(&n), "{n} de {}", seen.next);
                if seen.is_new(n) {
                    seen.mark(n);
                    all.insert(n);
                }
                top = top.max(n);
            }
        }
    }

    #[test]
    fn broken_packets_do_not_break_it() {
        let mut state = 0x1234_5678_9ABC_DEF1u64;
        let mut roll = move |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % below as u64) as usize
        };
        let mut us = ours([0; 32]);
        let mut them = theirs(THEM, None);
        let mut out = [0; 2048];
        let first = connect(&mut us, &mut them, 0);
        us.receive(0, 1, &first, &mut out);
        let seeds = [knock(&mut them), first, seal(&mut them, &PACKET)];
        for i in 0..100_000u64 {
            let mut p = seeds[roll(3)].clone();
            for _ in 0..roll(4) {
                let at = roll(p.len());
                p[at] = roll(256) as u8;
            }
            p.truncate(p.len() - roll(2) * roll(p.len()));
            us.receive(i, 1, &p, &mut out);
        }
    }
}
