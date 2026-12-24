//! Deja una copia del programa atendiendo en un nucleo propio.
//!
//! El programa arranca en el nucleo que atiende el protocolo, sin privilegio y **de
//! prestado**: mientras no termine, el kernel no escucha el cable (D29). Asi que ahi no
//! se puede quedar. Lo que hace es pedir todo lo que va a hacer falta —la placa, la
//! memoria, un nucleo—, copiarse a un lugar suyo, mandar la copia a correr, e irse.
//!
//! **Despues ya no se puede pedir nada.** La ventanilla por la que se le piden verbos al
//! kernel se cierra cuando esto termina, asi que la copia tiene que tener todo.

use crate::{driver, heap, panel, resident, start, status};
use payload::drivers::Pack;
use payload::random::Random;
use payload::settings::Door;
use verbs::kernel::Channel;
use verbs::{kernel, pcie};

/// Que fue lo que no se pudo. Es lo que se ve desde afuera.
pub enum Failed {
    NoClock,
    NoPcie,
    /// No hay ninguna placa que alguno de los drivers maneje. Si hay otra, dice cual: es lo
    /// que hace falta para saber que driver falta.
    NoCard(u32),
    /// Todos los nucleos estan ocupados, o hay uno solo.
    NoCore,
    NoMemory,
    /// El IOMMU no dejo declarar la memoria de la placa.
    NoPermission,
    NotCopied,
    NotStarted,
    /// El kernel no adopto el buzon.
    NoMailbox,
    /// El programa vino sin el paquete de drivers, o esta roto.
    NoDrivers,
}

impl Failed {
    pub fn code(&self) -> u64 {
        match *self {
            Failed::NoClock => 0xBAE1,
            Failed::NoPcie => 0xBAE2,
            // El kernel lo muestra en pantalla en hexadecimal, asi que se lee de corrido:
            // 816810ecbae3 es la placa 10ec:8168.
            Failed::NoCard(model) => (model as u64) << 16 | 0xBAE3,
            Failed::NoCore => 0xBAE4,
            Failed::NoMemory => 0xBAE5,
            Failed::NoPermission => 0xBAE6,
            Failed::NotCopied => 0xBAE7,
            Failed::NotStarted => 0xBAE8,
            Failed::NoMailbox => 0xBAE9,
            Failed::NoDrivers => 0xBAEA,
        }
    }
}

const PAGE: u64 = 4096;
/// Cuanto lleva cada anillo del buzon. Alcanza para el pedido mas largo que acepta el
/// kernel, que es lo que importa: uno que no entra no se puede mandar nunca.
const CAPACITY: u32 = 64 * 1024;

/// Devuelve donde va a ir contando como le va.
pub fn launch(base: u64, door: &Door) -> Result<u64, Failed> {
    let mut k = kernel::Session::<8192>::new();
    k.learn_the_clock();
    if k.hz() == 0 {
        // DHCP y los vecinos son plazos: sin tiempo no hay red.
        return Err(Failed::NoClock);
    }
    // Los drivers van pegados atras del programa, en la pagina siguiente. Cuanto miden lo
    // dice la cabecera.
    let image = start::image_bytes();
    let pack_at = (base + image.next_multiple_of(PAGE)) as *const u8;
    // SAFETY: `build-payload.sh` siempre pega un paquete, y si no fuera asi ahi hay memoria
    // de este mismo reclamo, que no va a tener la marca.
    let pack = unsafe {
        let header = core::slice::from_raw_parts(pack_at, 24);
        let bytes = Pack::bytes_at(header).ok_or(Failed::NoDrivers)?;
        Pack::read(core::slice::from_raw_parts(pack_at, bytes)).ok_or(Failed::NoDrivers)?
    };

    let bus = k.pcie().ok_or(Failed::NoPcie)?;
    let wanted = pcie::Wanted { class: driver::CLASS, models: pack.cards() };
    let Some(card) = pcie::find(&mut k, &bus, &wanted) else {
        let any = pcie::Wanted { class: driver::CLASS, models: &[] };
        let other = pcie::find(&mut k, &bus, &any).map_or(0, |found| found.model);
        return Err(Failed::NoCard(other));
    };
    let chosen = pack.for_card(card.model).ok_or(Failed::NoCard(card.model))?;
    let core = k.claim_core().ok_or(Failed::NoCore)?;
    // Lo que se reclama de aca en mas no se devuelve si algo falla: queda a la vista en
    // `describe claims`, que es mejor pista que nada.
    let config = k.claim_at(card.config, PAGE).ok_or(Failed::NoCard(card.model))?;
    let windows = pcie::windows(&mut k, config.handle).ok_or(Failed::NoCard(card.model))?;
    let mut bar_bytes = [0; 6];
    for (window, bytes) in windows.iter().zip(&mut bar_bytes) {
        *bytes = window.bytes;
        if window.ports || window.start == 0 || window.bytes == 0 {
            continue;
        }
        // De a paginas enteras. Dos ventanas chicas pueden caer en la misma, y ahi la
        // segunda ya esta: por eso que una no se pueda no es una falla.
        let from = window.start & !(PAGE - 1);
        let to = (window.start + window.bytes).next_multiple_of(PAGE);
        let _ = k.claim_at(from, to - from);
    }

    // Debajo de los 4 GiB si se puede: hay placas que no saben nombrar mas arriba.
    let shared = match k.claim_private_below(driver::SHARED, PAGE, 1 << 32) {
        Some(claim) => claim,
        None => k.claim_private(driver::SHARED, PAGE).ok_or(Failed::NoMemory)?,
    };
    k.dma_allow(card.bdf, shared.handle).ok_or(Failed::NoPermission)?;

    // El buzon por el que se le van a pasar los pedidos al kernel (D28). Se arma con lo que
    // el kernel publica, y se entrega ahora: despues la ventanilla esta cerrada.
    let channel = k.channel().ok_or(Failed::NoMailbox)?;
    let rings = channel.layout[Channel::RINGS] as u64;
    let mailbox = k.claim_private(rings + 2 * CAPACITY as u64, PAGE).ok_or(Failed::NoMemory)?;
    let mut head = [0u8; 64];
    let mut put = |which: usize, value: u32| {
        let at = channel.layout[which] as usize;
        head[at..at + 4].copy_from_slice(&value.to_le_bytes());
    };
    put(0, channel.magic);
    put(1, channel.version);
    put(Channel::CAPACITY, CAPACITY);
    k.write::<256>(mailbox.handle, 0, &head[..rings as usize]).ok_or(Failed::NoMailbox)?;
    k.listen(mailbox.handle).ok_or(Failed::NoMailbox)?;

    // La copia: el programa, y a continuacion lo que cuenta y su lugar de trabajo.
    let status_at = image.next_multiple_of(PAGE);
    let room = status_at
        + PAGE
        + (size_of::<resident::Room>() as u64).next_multiple_of(PAGE)
        + heap::BYTES as u64;
    // Y atras, el driver: como vino, donde va a andar, y su memoria.
    let driver_at = room.next_multiple_of(PAGE);
    let driver_bytes = chosen.image.len() as u64;
    let live_at = driver_at + driver_bytes.next_multiple_of(PAGE);
    let private_at = live_at + driver_bytes.next_multiple_of(PAGE);
    let room = private_at + driver::PRIVATE;
    let home = k.claim_private(room, PAGE).ok_or(Failed::NoMemory)?;

    // Por el kernel y no copiando a mano: ese lugar es para correr con privilegio, y el
    // que no lo tiene no llega.
    // SAFETY: es el propio programa, entero en memoria.
    let program = unsafe { core::slice::from_raw_parts(base as *const u8, image as usize) };
    for (to, what) in [(0, program), (driver_at, chosen.image)] {
        let mut at = to;
        for piece in what.chunks(PAGE as usize) {
            k.write::<4200>(home.handle, at, piece).ok_or(Failed::NotCopied)?;
            at += piece.len() as u64;
        }
    }
    let mut first: status::Status = unsafe { core::mem::zeroed() };
    first.magic = status::MAGIC;
    first.model = card.model;
    first.driver = chosen.name;
    first.driver_at = home.start + driver_at;
    first.driver_bytes = driver_bytes;
    first.driver_live = home.start + live_at;
    first.card = driver::Card {
        config: card.config,
        shared: shared.start,
        shared_bytes: driver::SHARED,
        private: home.start + private_at,
        private_bytes: driver::PRIVATE,
        hz: k.hz(),
        bar_bytes,
        busdevfn: card.bdf as u32,
        dropped: 0,
        mac: [0; 6],
        reserved: [0; 2],
    };
    first.hz = k.hz();
    first.mailbox = mailbox.start;
    first.capacity = CAPACITY as u64;
    first.channel = channel;
    if let Some((base, width, height, stride)) = k.screen() {
        first.screen = panel::Screen { base, width, height, stride, reserved: 0 };
    }
    // El azar, estirado a una semilla. Lo del instalador se mezcla y no cuenta: es lo
    // mismo en todos los arranques.
    let mut random = Random::new(door.seed);
    let mut firmware = [0; 64];
    if k.randomness(&mut firmware).is_some() {
        random.stir(&firmware);
        first.seeded = 1;
    }
    first.seed = random.array();
    // SAFETY: es un `repr(C)` de enteros, sin huecos sin inicializar: arranco en cero.
    let bytes = unsafe {
        core::slice::from_raw_parts(
            &raw const first as *const u8,
            size_of::<status::Status>(),
        )
    };
    k.write::<1024>(home.handle, status_at, bytes).ok_or(Failed::NotCopied)?;

    k.start_on(core, home.handle, start::resident_offset()).ok_or(Failed::NotStarted)?;
    Ok(home.start + status_at)
}
