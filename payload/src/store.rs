//! Donde se guarda lo que tiene que sobrevivir a un reinicio (D34).
//!
//! Es **un archivo** adentro del pendrive, `KORNELIA.DAT`, que deja hecho el instalador. Un
//! archivo y no una particion: asi preparar un pendrive sigue siendo copiar archivos, y
//! desde cualquier computadora se lo puede ver, copiar o borrar.
//!
//! Aca se averigua en que sectores cayo —leyendo la tabla de particiones y el FAT— y despues
//! se escribe directo en ellos. Del FAT no se cambia nada, ni la fecha: el archivo ya mide
//! lo que mide. Y **lo unico que se puede escribir es adentro de el**: `Store::place` es el
//! unico camino de un bloque a un sector, y no sabe de otros sectores.
//!
//! Que un disco tenga un archivo con ese nombre no alcanza. Adentro tiene que empezar con la
//! marca, y medir lo que la marca dice.

/// De a cuanto se guarda. Es lo que le conviene a cualquier disco de hoy.
pub const BLOCK: usize = 4096;
/// Con que empieza el archivo. Ocupa el primer bloque, que no se cuenta ni se escribe.
///
/// ```text
///   0  "KORNELIA-STORAGE"
///  16  version, 32 bits
///  20  cuanto mide un bloque, 32 bits
///  24  cuantos bloques hay para guardar, 64 bits
///  32  un numero al azar que lo distingue de otros, 16 bytes
/// ```
pub const MAGIC: [u8; 16] = *b"KORNELIA-STORAGE";
pub const VERSION: u32 = 1;
/// Como figura en un directorio de FAT: ocho y tres, sin punto.
const NAME: [u8; 11] = *b"KORNELIADAT";
/// En cuantos pedazos puede estar. En un pendrive recien preparado esta en uno solo.
const PIECES: usize = 64;
/// El sector mas grande que se acepta.
const SECTOR: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Why {
    /// No se pudo leer.
    Unreadable = 1,
    /// No tiene ningun FAT, o ninguno trae el archivo.
    NoFile = 2,
    /// El archivo esta, y no empieza con la marca o no mide lo que dice.
    NotOurs = 3,
    /// Esta en demasiados pedazos. Se arregla copiandolo de nuevo a un pendrive vacio.
    Scattered = 4,
    /// El FAT se contradice. Escribir ahi podria pisar otra cosa.
    Damaged = 5,
}

/// Un tramo seguido de sectores del disco.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Piece {
    first: u64,
    count: u64,
}

pub struct Store {
    pieces: [Piece; PIECES],
    used: usize,
    sector: u32,
    /// Cuantos bloques hay para guardar.
    pub blocks: u64,
    pub id: [u8; 16],
}

/// Un disco del que se lee de a un sector.
pub trait Disk {
    /// Cuanto mide un sector, y cuantos hay.
    fn shape(&self) -> (u32, u64);
    /// Llena `out`, que mide justo un sector.
    fn read(&mut self, sector: u64, out: &mut [u8]) -> Option<()>;
}

fn u16_at(b: &[u8], at: usize) -> u64 {
    u16::from_le_bytes([b[at], b[at + 1]]) as u64
}
fn u32_at(b: &[u8], at: usize) -> u64 {
    u16_at(b, at) | u16_at(b, at + 2) << 16
}
fn u64_at(b: &[u8], at: usize) -> u64 {
    u32_at(b, at) | u32_at(b, at + 4) << 32
}

/// El ultimo sector leido, para no pedir el mismo muchas veces seguidas.
struct Reader<'a, D: Disk> {
    disk: &'a mut D,
    size: usize,
    total: u64,
    have: Option<u64>,
    bytes: [u8; SECTOR],
}

impl<D: Disk> Reader<'_, D> {
    fn sector(&mut self, which: u64) -> Result<&[u8], Why> {
        if which >= self.total {
            return Err(Why::Damaged);
        }
        if self.have != Some(which) {
            self.have = None;
            let out = &mut self.bytes[..self.size];
            self.disk.read(which, out).ok_or(Why::Unreadable)?;
            self.have = Some(which);
        }
        Ok(&self.bytes[..self.size])
    }
}

/// Un FAT, ya entendido. Todo en sectores del disco.
#[derive(Clone, Copy, Debug)]
struct Fat {
    table: u64,
    table_sectors: u64,
    /// El directorio raiz: en FAT16 es un lugar fijo, y en FAT32 un archivo mas.
    root: u64,
    root_sectors: u64,
    root_cluster: u64,
    data: u64,
    per_cluster: u64,
    clusters: u64,
    wide: bool,
}

impl Fat {
    /// El que empieza en ese sector, si ahi hay uno que se entienda. `None` es que no.
    fn read(b: &[u8], start: u64, total: u64) -> Option<Self> {
        let jumps = b[0] == 0xEB && b[2] == 0x90 || b[0] == 0xE9;
        let per_cluster = b[13] as u64;
        let (reserved, copies, entries) = (u16_at(b, 14), b[16] as u64, u16_at(b, 17));
        if !jumps
            || u16_at(b, 11) != b.len() as u64
            || !per_cluster.is_power_of_two()
            || reserved == 0
            || !(1..=2).contains(&copies)
        {
            return None;
        }
        let one_of = |short: u64, long: u64| if short != 0 { short } else { long };
        let sectors = one_of(u16_at(b, 19), u32_at(b, 32));
        let table_sectors = one_of(u16_at(b, 22), u32_at(b, 36));
        let root_sectors = (entries * 32).div_ceil(b.len() as u64);
        let root = start + reserved + copies * table_sectors;
        let data = root + root_sectors;
        let end = start.checked_add(sectors)?;
        if table_sectors == 0 || end > total || data >= end {
            return None;
        }
        let clusters = (end - data) / per_cluster;
        // Cual de los tres es lo dice cuantos hay, y nada mas. El de 12 bits es de los
        // disquetes: ahi no entra lo que se quiere guardar.
        if clusters < 4085 {
            return None;
        }
        let wide = clusters >= 65525;
        let entry = if wide { 4 } else { 2 };
        // Que la tabla alcance para todos.
        if (clusters + 2) * entry > table_sectors * b.len() as u64 || wide != (entries == 0) {
            return None;
        }
        Some(Self {
            table: start + reserved,
            table_sectors,
            root,
            root_sectors,
            root_cluster: if wide { u32_at(b, 44) } else { 0 },
            data,
            per_cluster,
            clusters,
            wide,
        })
    }

    fn is_cluster(&self, n: u64) -> bool {
        (2..self.clusters + 2).contains(&n)
    }

    fn sector_of(&self, cluster: u64) -> u64 {
        self.data + (cluster - 2) * self.per_cluster
    }

    /// El que sigue. `None` es que ese era el ultimo.
    fn next<D: Disk>(&self, r: &mut Reader<'_, D>, cluster: u64) -> Result<Option<u64>, Why> {
        let at = cluster * if self.wide { 4 } else { 2 };
        let (sector, off) = (at / r.size as u64, (at % r.size as u64) as usize);
        if sector >= self.table_sectors {
            return Err(Why::Damaged);
        }
        let b = r.sector(self.table + sector)?;
        // En el ancho, los cuatro bits de arriba no son del numero.
        let (n, last) = match self.wide {
            true => (u32_at(b, off) & 0x0FFF_FFFF, 0x0FFF_FFF8),
            false => (u16_at(b, off), 0xFFF8),
        };
        match n {
            n if n >= last => Ok(None),
            n if self.is_cluster(n) => Ok(Some(n)),
            _ => Err(Why::Damaged),
        }
    }

    /// Donde empieza el archivo y cuanto mide.
    fn find<D: Disk>(&self, r: &mut Reader<'_, D>) -> Result<(u64, u64), Why> {
        let mut cluster = self.root_cluster;
        let (mut from, mut count) = (self.root, self.root_sectors);
        // Tope: un directorio que se muerde la cola no termina nunca.
        for _ in 0..4096 {
            if self.wide {
                if !self.is_cluster(cluster) {
                    return Err(Why::Damaged);
                }
                (from, count) = (self.sector_of(cluster), self.per_cluster);
            }
            for sector in from..from + count {
                for e in r.sector(sector)?.chunks_exact(32) {
                    if e[0] == 0 {
                        return Err(Why::NoFile);
                    }
                    // Ni una carpeta, ni la etiqueta, ni un pedazo de nombre largo.
                    if e[..11] == NAME && e[11] & 0x18 == 0 {
                        let high = if self.wide { u16_at(e, 20) } else { 0 };
                        return Ok((high << 16 | u16_at(e, 26), u32_at(e, 28)));
                    }
                }
            }
            if !self.wide {
                break;
            }
            match self.next(r, cluster)? {
                Some(next) => cluster = next,
                None => break,
            }
        }
        Err(Why::NoFile)
    }
}

/// Busca el archivo en ese disco.
pub fn find(disk: &mut impl Disk) -> Result<Store, Why> {
    let (size, total) = disk.shape();
    if !(512..=SECTOR as u32).contains(&size) || !size.is_power_of_two() {
        return Err(Why::Unreadable);
    }
    let mut r = Reader { disk, size: size as usize, total, have: None, bytes: [0; SECTOR] };

    // Un pendrive puede no tener particiones: el FAT empieza en el primer sector. Si las
    // tiene, ese sector dice donde.
    if let Some(fat) = Fat::read(r.sector(0)?, 0, total) {
        return open(&mut r, &fat);
    }
    let mut starts = [0u64; 128];
    let mut known = 0;
    let first = r.sector(0)?;
    if first[510..512] != [0x55, 0xAA] {
        return Err(Why::NoFile);
    }
    let mut gpt = false;
    for e in first[446..510].chunks_exact(16) {
        // Una de estas quiere decir que la tabla de verdad es la otra.
        gpt |= e[4] == 0xEE;
        if e[4] != 0 && known < 4 {
            starts[known] = u32_at(e, 8);
            known += 1;
        }
    }
    if gpt {
        known = 0;
        let head = r.sector(1)?;
        if head[..8] != *b"EFI PART" {
            return Err(Why::Damaged);
        }
        let (at, count, each) = (u64_at(head, 72), u32_at(head, 80), u32_at(head, 84) as usize);
        if !(128..=size as usize).contains(&each) || !each.is_power_of_two() {
            return Err(Why::Damaged);
        }
        let per_sector = size as u64 / each as u64;
        for i in 0..count.min(starts.len() as u64) {
            let b = r.sector(at.checked_add(i / per_sector).ok_or(Why::Damaged)?)?;
            let e = &b[(i % per_sector) as usize * each..][..each];
            if e[..16] != [0; 16] {
                starts[known] = u64_at(e, 32);
                known += 1;
            }
        }
    }

    // La primera que lo tenga. Si ninguna, lo que mas dice de por que no.
    let mut why = Why::NoFile;
    for &start in &starts[..known] {
        if start == 0 || start >= total {
            continue;
        }
        let Some(fat) = Fat::read(r.sector(start)?, start, total) else { continue };
        match open(&mut r, &fat) {
            Ok(store) => return Ok(store),
            Err(Why::NoFile) => {}
            Err(other) => why = other,
        }
    }
    Err(why)
}

/// El archivo, seguido de punta a punta.
fn open<D: Disk>(r: &mut Reader<'_, D>, fat: &Fat) -> Result<Store, Why> {
    let (mut cluster, bytes) = fat.find(r)?;
    let sector = r.size as u32;
    let (cluster_bytes, block) = (fat.per_cluster * sector as u64, BLOCK as u64);
    if bytes < 2 * block || bytes % block != 0 {
        return Err(Why::NotOurs);
    }
    let mut store =
        Store { pieces: [Piece::default(); PIECES], used: 0, sector, blocks: 0, id: [0; 16] };
    let mut left = bytes.div_ceil(cluster_bytes);
    // Que haya mas que clusters en el disco es una cadena que da vueltas.
    if left > fat.clusters || !fat.is_cluster(cluster) {
        return Err(Why::Damaged);
    }
    loop {
        store.add(fat.sector_of(cluster), fat.per_cluster)?;
        left -= 1;
        match (fat.next(r, cluster)?, left) {
            (None, 0) => break,
            (Some(next), 1..) => cluster = next,
            // Mide mas o menos de lo que dice el directorio.
            _ => return Err(Why::Damaged),
        }
    }
    store.no_overlaps()?;

    let head = r.sector(store.pieces[0].first)?;
    let blocks = bytes / block - 1;
    if head[..16] != MAGIC
        || u32_at(head, 16) != VERSION as u64
        || u32_at(head, 20) != block
        || u64_at(head, 24) != blocks
    {
        return Err(Why::NotOurs);
    }
    store.blocks = blocks;
    store.id.copy_from_slice(&head[32..48]);
    Ok(store)
}

impl Store {
    fn add(&mut self, first: u64, count: u64) -> Result<(), Why> {
        if let Some(last) = self.used.checked_sub(1).map(|i| &mut self.pieces[i]) {
            if last.first + last.count == first {
                last.count += count;
                return Ok(());
            }
        }
        let piece = self.pieces.get_mut(self.used).ok_or(Why::Scattered)?;
        *piece = Piece { first, count };
        self.used += 1;
        Ok(())
    }

    /// Si dos tramos se pisan, la cadena paso dos veces por el mismo lugar.
    fn no_overlaps(&self) -> Result<(), Why> {
        let all = &self.pieces[..self.used];
        for (i, a) in all.iter().enumerate() {
            for b in &all[..i] {
                if a.first < b.first + b.count && b.first < a.first + a.count {
                    return Err(Why::Damaged);
                }
            }
        }
        Ok(())
    }

    /// En que sectores del disco estan esos bytes, y cuantos de ellos seguidos.
    ///
    /// `done` es cuantos ya se hicieron. Devuelve el primer sector y cuantos sectores; el
    /// que llama sigue preguntando hasta terminar. `None` si se sale del archivo.
    pub fn place(&self, block: u64, count: u32, done: u64) -> Option<(u64, u32)> {
        let end = block.checked_add(count as u64)?;
        if count == 0 || end > self.blocks {
            return None;
        }
        let per_block = BLOCK as u64 / self.sector as u64;
        // El primer bloque del archivo es la marca.
        let mut at = (block + 1) * per_block + done / self.sector as u64;
        let left = (count as u64 * per_block).checked_sub(done / self.sector as u64)?;
        if left == 0 {
            return None;
        }
        for piece in &self.pieces[..self.used] {
            if at < piece.count {
                return Some((piece.first + at, left.min(piece.count - at) as u32));
            }
            at -= piece.count;
        }
        None
    }

    pub fn sector(&self) -> u32 {
        self.sector
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec;
    use std::vec::Vec;

    struct Image {
        sector: usize,
        bytes: Vec<u8>,
        reads: usize,
    }
    impl Disk for Image {
        fn shape(&self) -> (u32, u64) {
            (self.sector as u32, (self.bytes.len() / self.sector) as u64)
        }
        fn read(&mut self, sector: u64, out: &mut [u8]) -> Option<()> {
            self.reads += 1;
            assert!(self.reads < 100_000, "no termina nunca");
            let at = sector as usize * self.sector;
            out.copy_from_slice(self.bytes.get(at..at + self.sector)?);
            Some(())
        }
    }

    const ID: [u8; 16] = [7; 16];

    fn put(b: &mut [u8], at: usize, what: &[u8]) {
        b[at..at + what.len()].copy_from_slice(what);
    }

    /// Un FAT con el archivo en esos clusters. `wide` es FAT32.
    struct Made {
        fat: Vec<u8>,
        table: usize,
        root: usize,
        data: usize,
        cluster: usize,
    }
    fn fat(sector: usize, wide: bool, chain: &[usize], blocks: u64) -> Made {
        let (per_cluster, clusters): (usize, usize) = (if sector == 4096 { 1 } else { 2 }, if wide { 66000 } else { 5000 });
        let (reserved, entry) = (32, if wide { 4 } else { 2 });
        let table_sectors = ((clusters + 2) * entry as usize).div_ceil(sector);
        let entries = if wide { 0 } else { 512 };
        let root = reserved + 2 * table_sectors;
        let data = root + (entries * 32usize).div_ceil(sector);
        let total = data + clusters * per_cluster;
        let mut b = vec![0; total * sector];
        put(&mut b, 0, &[0xEB, 0x58, 0x90]);
        put(&mut b, 11, &(sector as u16).to_le_bytes());
        b[13] = per_cluster as u8;
        put(&mut b, 14, &(reserved as u16).to_le_bytes());
        b[16] = 2;
        put(&mut b, 17, &(entries as u16).to_le_bytes());
        put(&mut b, 32, &(total as u32).to_le_bytes());
        if wide {
            put(&mut b, 36, &(table_sectors as u32).to_le_bytes());
            put(&mut b, 44, &2u32.to_le_bytes());
        } else {
            put(&mut b, 22, &(table_sectors as u16).to_le_bytes());
        }
        put(&mut b, 510, &[0x55, 0xAA]);
        let cluster = per_cluster * sector;
        let mut made = Made { fat: b, table: reserved * sector, root: 0, data: data * sector, cluster };
        made.root = if wide { made.data } else { root * sector };
        if wide {
            made.link(true, 2, 0x0FFF_FFFF);
        }
        for (i, &c) in chain.iter().enumerate() {
            let next = chain.get(i + 1).map_or(if wide { 0x0FFF_FFFF } else { 0xFFFF }, |&n| n as u32);
            made.link(wide, c, next);
        }
        // Antes, lo que suele haber: la etiqueta, y un archivo borrado con el mismo nombre.
        put(&mut made.fat, made.root, b"KORNELIADAT\x08");
        put(&mut made.fat, made.root + 32, b"\xE5ORNELIADAT\x20");
        let e = made.root + 64;
        put(&mut made.fat, e, b"KORNELIADAT\x20");
        put(&mut made.fat, e + 20, &((chain[0] >> 16) as u16).to_le_bytes());
        put(&mut made.fat, e + 26, &(chain[0] as u16).to_le_bytes());
        put(&mut made.fat, e + 28, &((blocks as u32 + 1) * BLOCK as u32).to_le_bytes());
        let head = made.at(chain[0]);
        put(&mut made.fat, head, &MAGIC);
        put(&mut made.fat, head + 16, &VERSION.to_le_bytes());
        put(&mut made.fat, head + 20, &(BLOCK as u32).to_le_bytes());
        put(&mut made.fat, head + 24, &blocks.to_le_bytes());
        put(&mut made.fat, head + 32, &ID);
        made
    }
    impl Made {
        fn at(&self, cluster: usize) -> usize {
            self.data + (cluster - 2) * self.cluster
        }
        fn link(&mut self, wide: bool, cluster: usize, next: u32) {
            let next = next.to_le_bytes();
            let n = if wide { 4 } else { 2 };
            put(&mut self.fat, self.table + cluster * n, &next[..n]);
        }
    }

    /// Clusters de 1 KiB: cuatro por bloque.
    fn run(from: usize, blocks: usize) -> Vec<usize> {
        (from..from + 4 * blocks).collect()
    }

    fn look(sector: usize, bytes: Vec<u8>) -> Result<Store, Why> {
        find(&mut Image { sector, bytes, reads: 0 })
    }

    #[test]
    fn it_is_found_in_every_way_a_stick_can_be_laid_out() {
        for wide in [false, true] {
            let plain = fat(512, wide, &run(10, 9), 8);
            let at = plain.at(10) as u64 / 512;
            let store = look(512, plain.fat.clone()).unwrap();
            assert_eq!((store.blocks, store.id, store.used), (8, ID, 1));
            assert_eq!(store.place(0, 1, 0), Some((at + 8, 8)));

            // Con tabla vieja: la segunda particion, detras de una que no se entiende.
            let mut disk = vec![0; 2048 * 512];
            put(&mut disk, 446 + 4, &[0x83, 0, 0, 0, 9, 0, 0, 0]);
            put(&mut disk, 462 + 4, &[0x0C, 0, 0, 0, 0, 8, 0, 0]);
            put(&mut disk, 510, &[0x55, 0xAA]);
            disk.extend(&plain.fat);
            assert_eq!(look(512, disk).unwrap().place(0, 1, 0), Some((2048 + at + 8, 8)));

            // Y con la nueva.
            let mut disk = vec![0; 2048 * 512];
            put(&mut disk, 446 + 4, &[0xEE, 0, 0, 0, 1, 0, 0, 0]);
            put(&mut disk, 510, &[0x55, 0xAA]);
            put(&mut disk, 512, b"EFI PART");
            put(&mut disk, 512 + 72, &2u64.to_le_bytes());
            put(&mut disk, 512 + 80, &128u32.to_le_bytes());
            put(&mut disk, 512 + 84, &128u32.to_le_bytes());
            put(&mut disk, 1024 + 5 * 128, &[1; 16]);
            put(&mut disk, 1024 + 5 * 128 + 32, &2048u64.to_le_bytes());
            disk.extend(&plain.fat);
            assert_eq!(look(512, disk).unwrap().place(0, 1, 0), Some((2048 + at + 8, 8)));
        }
        // Sectores grandes: un bloque es uno solo.
        let big = fat(4096, false, &(10..19).collect::<Vec<_>>(), 8);
        let at = big.at(10) as u64 / 4096;
        assert_eq!(look(4096, big.fat).unwrap().place(2, 3, 4096), Some((at + 4, 2)));
    }

    /// Lo que mas importa de este archivo: escribir todo lo que se deja escribir, y que no
    /// cambie ni un byte que no sea del archivo.
    #[test]
    fn nothing_outside_the_file_can_be_touched() {
        // En tres pedazos que cortan bloques por la mitad, y desordenados.
        let chain: Vec<usize> = (900..906).chain(100..121).chain(3000..3009).collect();
        let made = fat(512, false, &chain, 8);
        let store = look(512, made.fat.clone()).unwrap();
        assert_eq!(store.used, 3);
        let mut disk = made.fat.clone();
        for block in 0..8 {
            for count in 1..=(8 - block as u32) {
                let (total, mut done) = (count as u64 * BLOCK as u64, 0);
                while done < total {
                    let (sector, n) = store.place(block, count, done).unwrap();
                    let at = sector as usize * 512;
                    for b in &mut disk[at..at + n as usize * 512] {
                        *b = 0xAA;
                    }
                    done += n as u64 * 512;
                }
                assert_eq!(done, total);
            }
        }
        let mut ours = vec![false; disk.len()];
        for (i, &c) in chain.iter().enumerate() {
            // Los cuatro primeros son la marca.
            ours[made.at(c)..made.at(c) + 1024].fill(i >= 4);
        }
        for (at, ours) in ours.iter().enumerate() {
            assert_eq!(disk[at], if *ours { 0xAA } else { made.fat[at] }, "byte {at}");
        }
    }

    #[test]
    fn a_request_that_leaves_the_file_goes_nowhere() {
        let store = look(512, fat(512, false, &run(10, 9), 8).fat).unwrap();
        for (block, count, done) in
            [(8, 1, 0), (7, 2, 0), (0, 9, 0), (0, 0, 0), (u64::MAX, 1, 0), (u64::MAX, 2, 0), (0, 1, 4096), (0, 1, 8192)]
        {
            assert_eq!(store.place(block, count, done), None, "{block} {count} {done}");
        }
    }

    #[test]
    fn what_is_not_ours_or_does_not_add_up_is_refused() {
        let good = || fat(512, false, &run(10, 9), 8);
        let broken = |change: &dyn Fn(&mut Made)| {
            let mut made = good();
            change(&mut made);
            look(512, made.fat).err()
        };
        assert_eq!(broken(&|_| {}), None);
        // Un archivo de otro que se llama igual, o uno cortado.
        assert_eq!(broken(&|m| m.fat[m.data + 8 * 1024] ^= 1), Some(Why::NotOurs));
        assert_eq!(broken(&|m| m.fat[m.data + 8 * 1024 + 24] ^= 1), Some(Why::NotOurs));
        assert_eq!(broken(&|m| m.fat[m.root + 64 + 29] = 1), Some(Why::NotOurs));
        // Que no este.
        assert_eq!(broken(&|m| m.fat[m.root + 64] = b'X'), Some(Why::NoFile));
        assert_eq!(broken(&|m| m.fat[m.root + 64 + 11] = 0x10), Some(Why::NoFile));
        assert_eq!(look(512, vec![0; 1 << 20]).err(), Some(Why::NoFile));
        // Cadenas que se cortan, siguen de mas, vuelven atras o se van a cualquier lado.
        for next in [0, 1, 0xFFFF, 0xFFF7, 6000, 10, 20] {
            assert_eq!(broken(&|m| m.link(false, 25, next)), Some(Why::Damaged), "{next}");
        }
        assert_eq!(broken(&|m| m.link(false, 45, 46)), Some(Why::Damaged));
        // Mas pedazos de los que se pueden anotar.
        let chain: Vec<usize> = (0..36 * 4).map(|i| 10 + 2 * i).collect();
        assert_eq!(look(512, fat(512, false, &chain, 35).fat).err(), Some(Why::Scattered));
    }

    /// Un pendrive lo puede haber escrito cualquiera, y aca se le lee todo.
    #[test]
    fn a_disk_full_of_lies_does_not_break_it() {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut roll = move |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % below as u64) as usize
        };
        let mut found = 0;
        for wide in [false, true] {
            let made = fat(512, wide, &run(10, 9), 8);
            let mut image = Image { sector: 512, bytes: made.fat.clone(), reads: 0 };
            for _ in 0..20_000 {
                let mut undo = Vec::new();
                for _ in 0..1 + roll(4) {
                    let at = match roll(4) {
                        0 => roll(512),
                        1 => made.table + roll(256),
                        2 => made.root + roll(128),
                        _ => made.at(10) + roll(64),
                    };
                    undo.push((at, image.bytes[at]));
                    image.bytes[at] = [0, 0xFF, roll(256) as u8][roll(3)];
                }
                image.reads = 0;
                if let Ok(store) = find(&mut image) {
                    found += 1;
                    let end = (image.bytes.len() / 512) as u64;
                    for p in &store.pieces[..store.used] {
                        assert!(p.first + p.count <= end);
                    }
                }
                for (at, was) in undo.into_iter().rev() {
                    image.bytes[at] = was;
                }
            }
        }
        // Si ninguno pasara, romperlos no probaria nada.
        assert!(found > 100, "{found}");
    }
}
