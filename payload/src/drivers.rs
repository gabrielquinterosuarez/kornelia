//! El paquete de drivers: que placas se saben manejar, y con que (D33).
//!
//! Va pegado atras del programa y lo arma `drivers/build.py`, que documenta el formato. Aca
//! solo se lee: buscar la placa en las fichas y entregar los bytes de su driver.

const MAGIC: [u8; 8] = *b"KORNPACK";
const VERSION: u32 = 1;
const HEADER: usize = 24;
const ENTRY: usize = 32;

#[derive(Clone, Copy)]
pub struct Pack<'a> {
    bytes: &'a [u8],
    drivers: usize,
    cards: &'a [u32],
}

#[derive(Debug, PartialEq, Eq)]
pub struct Driver<'a> {
    pub name: [u8; 16],
    pub image: &'a [u8],
}

fn word(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

impl<'a> Pack<'a> {
    /// Cuanto mide el que empieza ahi, si ahi hay uno.
    pub fn bytes_at(header: &[u8]) -> Option<usize> {
        if header.get(..8)? != MAGIC || word(header, 8)? != VERSION {
            return None;
        }
        Some(word(header, 20)? as usize)
    }

    pub fn read(bytes: &'a [u8]) -> Option<Self> {
        let bytes = bytes.get(..Self::bytes_at(bytes)?)?;
        let drivers = word(bytes, 12)? as usize;
        let count = word(bytes, 16)? as usize;
        let at = HEADER.checked_add(drivers.checked_mul(ENTRY)?)?;
        let cards = bytes.get(at..at.checked_add(count.checked_mul(4)?)?)?;
        // SAFETY: cualquier combinacion de bits es un entero. Si no quedara alineado, las
        // puntas no salen vacias y se rechaza.
        let (before, cards, after) = unsafe { cards.align_to::<u32>() };
        if !before.is_empty() || !after.is_empty() {
            return None;
        }
        Some(Self { bytes, drivers, cards })
    }

    /// Todas las placas que alguno maneja: dispositivo arriba y fabricante abajo.
    pub fn cards(&self) -> &'a [u32] {
        self.cards
    }

    pub fn for_card(&self, card: u32) -> Option<Driver<'a>> {
        for i in 0..self.drivers {
            let (first, count) = (self.field(i, 2)?, self.field(i, 3)?);
            if self.cards.get(first..first.checked_add(count)?)?.contains(&card) {
                return self.driver(i);
            }
        }
        None
    }

    /// El que se llama asi. Es como se busca el de USB, que no va por modelo.
    pub fn named(&self, name: &str) -> Option<Driver<'a>> {
        (0..self.drivers).filter_map(|i| self.driver(i)).find(|d| {
            let (this, rest) = d.name.split_at(name.len().min(16));
            this == name.as_bytes() && rest.iter().all(|b| *b == 0)
        })
    }

    fn field(&self, driver: usize, n: usize) -> Option<usize> {
        Some(word(self.bytes, HEADER + driver * ENTRY + 16 + n * 4)? as usize)
    }

    fn driver(&self, i: usize) -> Option<Driver<'a>> {
        let (entry, at) = (HEADER + i * ENTRY, self.field(i, 0)?);
        Some(Driver {
            name: self.bytes.get(entry..entry + 16)?.try_into().ok()?,
            image: self.bytes.get(at..at.checked_add(self.field(i, 1)?)?)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    /// Dos drivers: uno de dos placas y uno de una.
    fn pack() -> Vec<u32> {
        let mut b = MAGIC.to_vec();
        for n in [1u32, 2, 3, 112] {
            b.extend(n.to_le_bytes());
        }
        for (name, at, len, first, count) in
            [(b"first___________", 100u32, 4u32, 0u32, 2u32), (b"second__________", 104, 8, 2, 1)]
        {
            b.extend(name);
            for n in [at, len, first, count] {
                b.extend(n.to_le_bytes());
            }
        }
        for card in [0x100E_8086u32, 0x10D3_8086, 0x8168_10EC] {
            b.extend(card.to_le_bytes());
        }
        b.extend(b"AAAABBBBBBBB");
        b.chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect()
    }

    fn bytes(words: &[u32]) -> &[u8] {
        // SAFETY: son los mismos bytes.
        unsafe { core::slice::from_raw_parts(words.as_ptr() as *const u8, words.len() * 4) }
    }

    #[test]
    fn each_card_gets_its_own_driver() {
        let words = pack();
        let p = Pack::read(bytes(&words)).unwrap();
        assert_eq!(p.cards().len(), 3);
        assert_eq!(p.for_card(0x10D3_8086).unwrap().image, b"AAAA");
        assert_eq!(p.for_card(0x8168_10EC).unwrap().image, b"BBBBBBBB");
        assert_eq!(p.for_card(0x1234_5678), None);
        assert_eq!(p.named("second__________").unwrap().image, b"BBBBBBBB");
        assert_eq!(p.named("second"), None);
        assert_eq!(p.named(""), None);
    }

    #[test]
    fn a_broken_pack_is_refused_and_never_read_past_its_end() {
        let good = pack();
        assert!(Pack::read(b"").is_none());
        assert!(Pack::read(&bytes(&good)[..100]).is_none());
        // Cualquier numero cambiado por uno enorme: puede no encontrar, no salirse.
        for i in 0..good.len() {
            for bad in [0, u32::MAX, 0x7FFF_FFFF, 113] {
                let mut words = good.clone();
                words[i] = bad;
                if let Some(p) = Pack::read(bytes(&words)) {
                    for card in [0x100E_8086, 0x8168_10EC, bad] {
                        let _ = p.for_card(card);
                    }
                    let _ = p.named("nobody");
                }
            }
        }
    }
}
