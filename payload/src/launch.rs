//! Deja una copia del programa atendiendo en un nucleo propio.
//!
//! El programa arranca en el nucleo que atiende el protocolo, sin privilegio y **de
//! prestado**: mientras no termine, el kernel no escucha el cable (D29). Asi que ahi no
//! se puede quedar. Lo que hace es pedir todo lo que va a hacer falta —la placa, la
//! memoria, un nucleo—, copiarse a un lugar suyo, mandar la copia a correr, e irse.
//!
//! **Despues ya no se puede pedir nada.** La ventanilla por la que se le piden verbos al
//! kernel se cierra cuando esto termina, asi que la copia tiene que tener todo.

use crate::{e1000, heap, resident, start, status};
use payload::random::Random;
use payload::settings::Door;
use verbs::kernel::Channel;
use verbs::{kernel, pcie};

/// Que fue lo que no se pudo. Es lo que se ve desde afuera.
#[repr(u64)]
pub enum Failed {
    NoClock = 0xBAE1,
    NoPcie = 0xBAE2,
    /// No hay ninguna placa de las que sabe manejar.
    NoCard = 0xBAE3,
    /// Todos los nucleos estan ocupados, o hay uno solo.
    NoCore = 0xBAE4,
    NoMemory = 0xBAE5,
    /// El IOMMU no dejo declarar la memoria de la placa.
    NoPermission = 0xBAE6,
    /// El kernel no adopto el buzon.
    NoMailbox = 0xBAE9,
    NotCopied = 0xBAE7,
    NotStarted = 0xBAE8,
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
    let bus = k.pcie().ok_or(Failed::NoPcie)?;
    let wanted = pcie::Wanted { class: e1000::CLASS, models: e1000::MODELS };
    let card = pcie::find(&mut k, &bus, &wanted).ok_or(Failed::NoCard)?;
    let core = k.claim_core().ok_or(Failed::NoCore)?;
    // Lo que se reclama de aca en mas no se devuelve si algo falla: queda a la vista en
    // `describe claims`, que es mejor pista que nada.
    k.claim_at(card.window, e1000::WINDOW).ok_or(Failed::NoCard)?;

    let shared_bytes = (size_of::<e1000::Shared>() as u64).next_multiple_of(PAGE);
    let shared = k.claim_private(shared_bytes, PAGE).ok_or(Failed::NoMemory)?;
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
    let image = start::image_bytes();
    let status_at = image.next_multiple_of(PAGE);
    let room = status_at
        + PAGE
        + (size_of::<resident::Room>() as u64).next_multiple_of(PAGE)
        + heap::BYTES as u64;
    let home = k.claim_private(room, PAGE).ok_or(Failed::NoMemory)?;

    // Por el kernel y no copiando a mano: ese lugar es para correr con privilegio, y el
    // que no lo tiene no llega.
    let mut at = 0;
    while at < image {
        let len = (image - at).min(PAGE);
        // SAFETY: es el propio programa, entero en memoria.
        let piece = unsafe { core::slice::from_raw_parts((base + at) as *const u8, len as usize) };
        k.write::<4200>(home.handle, at, piece).ok_or(Failed::NotCopied)?;
        at += len;
    }
    let mut first: status::Status = unsafe { core::mem::zeroed() };
    first.magic = status::MAGIC;
    first.window = card.window;
    first.shared = shared.start;
    first.hz = k.hz();
    first.mailbox = mailbox.start;
    first.capacity = CAPACITY as u64;
    first.channel = channel;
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
    k.write::<512>(home.handle, status_at, bytes).ok_or(Failed::NotCopied)?;

    k.start_on(core, home.handle, start::resident_offset()).ok_or(Failed::NotStarted)?;
    Ok(home.start + status_at)
}
