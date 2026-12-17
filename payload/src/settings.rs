//! El hueco donde el instalador escribe las claves y la red (D31).
//!
//! El programa se compila **una vez** y sale igual para todos. Lo que cambia de
//! una maquina a otra —que claves entran, que direccion tiene— va en este hueco,
//! que esta siempre en el mismo lugar del archivo: instalar es escribir unos bytes
//! ahi, no compilar. Por eso el instalador puede ser un script o una pagina.
//!
//! El largo del archivo no cambia, y nada de lo demas se mueve.
//!
//! ```text
//!   0  "KORNELIA-CONFIG\0"
//!  16  version, 32 bits
//!  20  cuantos bytes hay escritos; cero es "todavia no lo configuro nadie"
//!  24  lo escrito
//! ```

use crate::tunnel::{self, Peer, PEERS};
use smoltcp::wire::{IpAddress, IpCidr};
use verbs::cbor::Reader;

/// En que byte del archivo esta. Lo hace cumplir `payload.ld`.
pub const OFFSET: usize = 4096;
/// Cuanto mide entero.
pub const ROOM: usize = 4096;
/// Con que se reconoce. El que escribe **tiene** que comprobarlo antes.
pub const MAGIC: [u8; 16] = *b"KORNELIA-CONFIG\0";
pub const VERSION: u32 = 1;
const HEADER: usize = 24;

/// El hueco como sale de compilar: con la marca, y vacio.
pub const EMPTY: [u8; ROOM] = {
    let mut slot = [0; ROOM];
    let mut i = 0;
    while i < MAGIC.len() {
        slot[i] = MAGIC[i];
        i += 1;
    }
    let version = VERSION.to_le_bytes();
    let mut i = 0;
    while i < version.len() {
        slot[16 + i] = version[i];
        i += 1;
    }
    slot
};

#[derive(Debug, PartialEq, Eq)]
pub enum Settings<'a> {
    /// No lo configuro nadie. **Sin esto la red no se abre**: una maquina sin
    /// clave es una maquina de cualquiera.
    Missing,
    /// Hay algo escrito que esta version no entiende. Tampoco se abre, y se
    /// distingue de lo anterior porque el arreglo es otro.
    Unreadable,
    Written(&'a [u8]),
}

pub fn read(slot: &[u8]) -> Settings<'_> {
    if slot.len() < HEADER || slot[..16] != MAGIC {
        return Settings::Unreadable;
    }
    let word = |at: usize| u32::from_le_bytes([slot[at], slot[at + 1], slot[at + 2], slot[at + 3]]);
    if word(16) != VERSION {
        return Settings::Unreadable;
    }
    match word(20) as usize {
        0 => Settings::Missing,
        used => match slot[HEADER..].get(..used) {
            Some(written) => Settings::Written(written),
            None => Settings::Unreadable,
        },
    }
}

/// Que direccion IPv4 usar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum V4 {
    Off,
    /// La que reparta la red.
    Dhcp,
    Fixed { address: [u8; 4], prefix: u8, router: Option<[u8; 4]> },
}

/// Y que direccion IPv6.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum V6 {
    Off,
    /// El router anuncia la primera mitad y la otra la pone la placa (SLAAC).
    Auto,
    Fixed { address: [u8; 16], prefix: u8, router: Option<[u8; 16]> },
}

/// Lo que el instalador decidio sobre la red.
///
/// Viaja en CBOR, como todo aca: `{"v4": ..., "v6": ..., "port": ...}`. Donde dice
/// `...` va `"off"`, `"auto"`, o un mapa con `address`, `prefix` y, si hay, `router`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Network {
    pub v4: V4,
    pub v6: V6,
    pub port: u16,
}

/// `None` si falta algo o algo no tiene sentido. **No se completa nada**: una
/// direccion mal escrita que se reemplaza sola por otra cosa deja a la maquina en un
/// lugar donde nadie la busca.
pub fn network(written: &[u8]) -> Option<Network> {
    let look = |key: &str| {
        let mut r = Reader::new(written);
        r.find(key)?;
        Some(r.rest())
    };
    let v4 = match choice(look("v4")?)? {
        Choice::Off => V4::Off,
        Choice::Auto => V4::Dhcp,
        Choice::Fixed { address, prefix, router } => {
            let address: [u8; 4] = address.try_into().ok()?;
            let router = router.map(<[u8; 4]>::try_from).transpose().ok()?;
            let usable = |a: &[u8; 4]| a[0] != 0 && a[0] != 127 && a[0] < 224;
            if prefix > 32 || !usable(&address) || router.is_some_and(|r| !usable(&r)) {
                return None;
            }
            V4::Fixed { address, prefix, router }
        }
    };
    let v6 = match choice(look("v6")?)? {
        Choice::Off => V6::Off,
        Choice::Auto => V6::Auto,
        Choice::Fixed { address, prefix, router } => {
            let address: [u8; 16] = address.try_into().ok()?;
            let router = router.map(<[u8; 16]>::try_from).transpose().ok()?;
            // Multicast, la vacia y la propia no son direcciones de nadie.
            let usable = |a: &[u8; 16]| a[0] != 0xFF && a[..15] != [0; 15];
            if prefix > 128 || !usable(&address) || router.is_some_and(|r| !usable(&r)) {
                return None;
            }
            V6::Fixed { address, prefix, router }
        }
    };
    let port = u16::try_from(Reader::new(look("port")?).uint()?).ok()?;
    if port == 0 || (v4 == V4::Off && v6 == V6::Off) {
        return None;
    }
    Some(Network { v4, v6, port })
}

/// Quien puede entrar, y con que clave se lo reconoce.
///
/// `{"secret": ..., "seed": ..., "inside": {"address", "prefix"}, "peers": [{"key",
/// "inside", "shared"}]}`, al lado de lo de la red. `shared` puede no estar.
pub struct Door {
    /// La clave privada de la maquina.
    pub secret: [u8; 32],
    /// Numeros que puso el instalador, distintos en cada instalacion.
    pub seed: [u8; 32],
    /// Que direccion tiene la maquina adentro del tunel.
    pub inside: IpCidr,
    pub peers: heapless::Vec<Peer<IpAddress>, PEERS>,
}

/// `None` si falta algo o algo no tiene sentido. **Sin nadie autorizado tambien**: una
/// puerta que no puede abrir nadie no se distingue de una que se olvidaron de configurar.
pub fn door(written: &[u8]) -> Option<Door> {
    let look = |key: &str| {
        let mut r = Reader::new(written);
        r.find(key)?;
        Some(r)
    };
    let secret: [u8; 32] = look("secret")?.bytes()?.try_into().ok()?;
    let seed: [u8; 32] = look("seed")?.bytes()?.try_into().ok()?;
    // Una clave en cero es un hueco que nadie lleno, no una clave.
    if secret == [0; 32] || seed == [0; 32] {
        return None;
    }
    let inside = look("inside")?;
    let within = |key: &str| {
        let mut r = Reader::new(inside.rest());
        r.find(key)?;
        Some(r)
    };
    let address = one_address(within("address")?.bytes()?)?;
    let prefix = u8::try_from(within("prefix")?.uint()?).ok()?;
    let longest = if matches!(address, IpAddress::Ipv4(_)) { 32 } else { 128 };
    if prefix > longest {
        return None;
    }
    let inside = IpCidr::new(address, prefix);

    let mut list = look("peers")?;
    let mut peers = heapless::Vec::<Peer<IpAddress>, PEERS>::new();
    for _ in 0..list.array()? {
        let within = |key: &str| {
            let mut r = Reader::new(list.rest());
            r.find(key)?;
            r.bytes()
        };
        let key: [u8; 32] = within("key")?.try_into().ok()?;
        let at = one_address(within("inside")?)?;
        let shared = match within("shared") {
            Some(shared) => shared.try_into().ok()?,
            None => [0; 32],
        };
        // Cada uno con su clave y su direccion, y que se lo alcance desde la de la maquina:
        // con dos iguales no se sabria a quien contestarle.
        let repeated = |p: &Peer<IpAddress>| p.key == key || p.inside == at;
        if key == [0; 32]
            || key == tunnel::public_of(&secret)
            || at == address
            || !inside.contains_addr(&at)
            || peers.iter().any(repeated)
        {
            return None;
        }
        peers.push(Peer { key, shared, inside: at }).ok()?;
        list.skip()?;
    }
    (!peers.is_empty()).then_some(Door { secret, seed, inside, peers })
}

fn one_address(bytes: &[u8]) -> Option<IpAddress> {
    let one = match *bytes {
        [a, b, c, d] => IpAddress::v4(a, b, c, d),
        _ => IpAddress::Ipv6(<[u8; 16]>::try_from(bytes).ok()?.into()),
    };
    one.is_unicast().then_some(one)
}

enum Choice<'a> {
    Off,
    Auto,
    Fixed { address: &'a [u8], prefix: u8, router: Option<&'a [u8]> },
}

fn choice(value: &[u8]) -> Option<Choice<'_>> {
    match Reader::new(value).text() {
        Some(b"off") => return Some(Choice::Off),
        Some(b"auto") => return Some(Choice::Auto),
        Some(_) => return None,
        None => {}
    }
    let look = |key: &str| {
        let mut r = Reader::new(value);
        r.find(key)?;
        Some(r)
    };
    let router = match look("router") {
        Some(mut r) => Some(r.bytes()?),
        None => None,
    };
    Some(Choice::Fixed {
        address: look("address")?.bytes()?,
        prefix: u8::try_from(look("prefix")?.uint()?).ok()?,
        router,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use verbs::cbor::Writer;

    #[test]
    fn an_untouched_slot_is_not_a_configured_one() {
        assert_eq!(read(&EMPTY), Settings::Missing);
    }

    #[test]
    fn what_the_installer_writes_is_what_is_read() {
        let mut slot = EMPTY;
        slot[20] = 3;
        slot[24..27].copy_from_slice(b"key");
        assert_eq!(read(&slot), Settings::Written(b"key"));
        // Justo lleno todavia vale; un byte mas ya se sale.
        slot[20..24].copy_from_slice(&((ROOM - HEADER) as u32).to_le_bytes());
        assert!(matches!(read(&slot), Settings::Written(w) if w.len() == ROOM - HEADER));
        slot[20..24].copy_from_slice(&((ROOM - HEADER + 1) as u32).to_le_bytes());
        assert_eq!(read(&slot), Settings::Unreadable);
        slot[20..24].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(read(&slot), Settings::Unreadable);
    }

    #[test]
    fn a_slot_that_is_not_understood_is_not_an_empty_one() {
        let mut other_version = EMPTY;
        other_version[16] = 2;
        assert_eq!(read(&other_version), Settings::Unreadable);
        let mut no_magic = EMPTY;
        no_magic[0] = 0;
        assert_eq!(read(&no_magic), Settings::Unreadable);
        assert_eq!(read(&[]), Settings::Unreadable);
    }

    fn written(build: impl FnOnce(&mut Writer<256>)) -> std::vec::Vec<u8> {
        let mut w = Writer::<256>::new();
        build(&mut w);
        w.done().unwrap().to_vec()
    }

    #[test]
    fn both_automatic() {
        let got = network(&written(|w| {
            w.map(3);
            w.text("v4");
            w.text("auto");
            w.text("v6");
            w.text("auto");
            w.text("port");
            w.uint(51820);
        }));
        assert_eq!(got, Some(Network { v4: V4::Dhcp, v6: V6::Auto, port: 51820 }));
    }

    fn fixed_v4(address: &[u8], prefix: u64) -> Option<Network> {
        network(&written(|w| {
            w.map(3);
            w.text("port");
            w.uint(1);
            w.text("v6");
            w.text("off");
            w.text("v4");
            w.map(3);
            w.text("prefix");
            w.uint(prefix);
            w.text("address");
            w.blob(address);
            w.text("router");
            w.blob(&[10, 0, 0, 1]);
        }))
    }

    #[test]
    fn a_fixed_address_that_makes_no_sense_is_refused() {
        let good = V4::Fixed { address: [10, 0, 0, 7], prefix: 24, router: Some([10, 0, 0, 1]) };
        assert_eq!(fixed_v4(&[10, 0, 0, 7], 24).unwrap().v4, good);
        assert_eq!(fixed_v4(&[10, 0, 0, 7], 33), None);
        assert_eq!(fixed_v4(&[10, 0, 0, 7], 256 + 24), None);
        assert_eq!(fixed_v4(&[224, 0, 0, 1], 24), None);
        assert_eq!(fixed_v4(&[0, 0, 0, 0], 24), None);
        assert_eq!(fixed_v4(&[10, 0, 0], 24), None);
    }

    fn guarded(peers: &[([u8; 32], [u8; 4])]) -> Option<Door> {
        let mut w = Writer::<1024>::new();
        w.map(4);
        w.text("secret");
        w.blob(&[1; 32]);
        w.text("seed");
        w.blob(&[2; 32]);
        w.text("peers");
        w.array(peers.len() as u64);
        for (key, inside) in peers {
            w.map(2);
            w.text("key");
            w.blob(key);
            w.text("inside");
            w.blob(inside);
        }
        w.text("inside");
        w.map(2);
        w.text("address");
        w.blob(&[10, 7, 0, 1]);
        w.text("prefix");
        w.uint(24);
        door(w.done().unwrap())
    }

    #[test]
    fn a_door_needs_someone_who_can_open_it() {
        let two = guarded(&[([3; 32], [10, 7, 0, 2]), ([4; 32], [10, 7, 0, 3])]).unwrap();
        assert_eq!(two.peers.len(), 2);
        assert_eq!(two.peers[1].key, [4; 32]);
        assert_eq!(two.peers[1].inside, IpAddress::v4(10, 7, 0, 3));
        assert!(guarded(&[]).is_none());
        // Dos con la misma clave o la misma direccion, uno con la de la maquina, uno de
        // otra red, y una clave sin llenar.
        assert!(guarded(&[([3; 32], [10, 7, 0, 2]), ([3; 32], [10, 7, 0, 3])]).is_none());
        assert!(guarded(&[([3; 32], [10, 7, 0, 2]), ([4; 32], [10, 7, 0, 2])]).is_none());
        assert!(guarded(&[([3; 32], [10, 7, 0, 1])]).is_none());
        assert!(guarded(&[([3; 32], [10, 8, 0, 2])]).is_none());
        assert!(guarded(&[([0; 32], [10, 7, 0, 2])]).is_none());
        assert!(guarded(&[([3; 32], [10, 7, 0, 2]); 9]).is_none());
        assert!(door(b"").is_none());
    }

    #[test]
    fn nothing_is_filled_in_for_whoever_wrote_it() {
        // Sin puerto, y con las dos apagadas: en ninguno de los dos casos hay red.
        assert_eq!(network(&written(|w| {
            w.map(2);
            w.text("v4");
            w.text("auto");
            w.text("v6");
            w.text("auto");
        })), None);
        assert_eq!(network(&written(|w| {
            w.map(3);
            w.text("v4");
            w.text("off");
            w.text("v6");
            w.text("off");
            w.text("port");
            w.uint(1);
        })), None);
        assert_eq!(network(b""), None);
        assert_eq!(network(b"prueba"), None);
    }
}
