//! Lo que el programa cuenta de si mismo.
//!
//! Corre en un nucleo propio y no tiene por donde hablar, asi que deja escrito en su
//! memoria como va. Se lee desde afuera con `mem.read`, sin molestarlo: la direccion la
//! deja el blob al terminar. Y ahi mismo se le puede decir que pare.
//!
//! El orden es parte del acuerdo: `client.py` lo lee por posicion.

/// `KORNENET`, de a ocho bytes en little-endian.
pub const MAGIC: u64 = u64::from_le_bytes(*b"KORNENET");

#[derive(Clone, Copy)]
#[repr(u32)]
pub enum State {
    /// Configurando la placa.
    Starting = 1,
    /// Andando. Con que direccion, lo dicen las direcciones.
    Running = 2,
    /// Paro porque se lo pidieron.
    Stopped = 3,
    /// Ningun driver pudo con lo que hay. Con que numero, `card_error`.
    CardBroken = 4,
    /// No hay de donde sacar numeros impredecibles, asi que no se abre (D32).
    NoRandomness = 6,
    /// Entro en panico demasiadas veces seguidas y se rindio.
    GaveUp = 5,
    /// Anda, y no hay por donde salir a la red. Espera un adaptador USB.
    NoCard = 7,
}

#[repr(C)]
pub struct Status {
    pub magic: u64,
    pub state: u32,
    /// Lo unico que escribe el de afuera. Uno es "para"; dos es "entra en panico", que
    /// es como se prueba que se levanta.
    pub stop: u32,
    pub link: u32,
    /// Cuantas veces entro en panico y volvio a empezar.
    pub panics: u32,
    pub mac: [u8; 6],
    pub v4_prefix: u8,
    pub v6_prefix: u8,
    pub v4: [u8; 4],
    pub port: u32,
    pub v6: [u8; 16],
    pub local: [u8; 16],
    pub received: u64,
    pub sent: u64,
    pub dropped: u64,
    /// Cuantos datagramas llegaron al puerto.
    pub heard: u64,
    /// Y cuantos eran de alguien con clave.
    pub trusted: u64,
    /// Cuantos estan conectados ahora.
    pub connected: u64,
    /// Cuantas conversaciones con el kernel hubo por la red.
    pub conversations: u64,
    /// Sube en cada vuelta: si no se mueve, esta trabado.
    pub turns: u64,
    /// Que placa se usa —dispositivo arriba y fabricante abajo— y con que driver. Si es un
    /// adaptador USB, es el controlador del que cuelga.
    pub model: u32,
    /// Con que numero dijo el driver que no pudo.
    pub card_error: i32,
    pub driver: [u8; 16],
    /// Donde pedirle que guarde o que traiga algo.
    pub desk: crate::keeper::Desk,
    // Lo que sigue se lo deja `launch.rs` antes de arrancar.
    pub slots: [crate::cards::Slot; crate::cards::SLOTS],
    /// Una placa que hay y que ningun driver maneja. Cero es que no hay.
    pub unknown: u32,
    pub reserved: u32,
    pub hz: u64,
    /// Si `seed` salio de algo impredecible. Cero es que falta, y lo tiene que poner el
    /// procesador.
    pub seeded: u64,
    /// De donde sale todo el azar. El residente la cambia por otra apenas la lee: si
    /// vuelve a empezar con la misma, repetiria las claves que ya uso.
    pub seed: [u8; 32],
    /// El buzon que se le entrego al kernel (D28), y cuanto lleva cada anillo.
    pub mailbox: u64,
    pub capacity: u64,
    pub channel: verbs::kernel::Channel,
    /// Donde mostrarle a una persona a que direccion conectarse.
    pub screen: crate::panel::Screen,
}

// Le toca una pagina (`launch.rs`).
const _: () = assert!(size_of::<Status>() <= 4096);
