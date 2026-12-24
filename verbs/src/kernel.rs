//! Como el blob le pide cosas a la maquina.
//!
//! Es el equivalente de `ask_verb` del cliente: arma un pedido, lo pasa por la
//! ventanilla y deja un lector sobre la respuesta. Del otro lado es **el mismo
//! `dispatch` de los once verbos** que atiende el cable, con un origen mas
//! (D17), asi que lo que se puede pedir desde aca es exactamente lo que se puede
//! pedir desde afuera. Ni mas —el blob no tiene privilegios especiales— ni
//! menos.

use crate::cbor::{Reader, Writer};
use crate::gate;

/// Cuanto ocupa el pedido mas grande que arma este blob.
const REQUEST_ROOM: usize = 128;
/// Y cuanto lugar se deja para una respuesta, si no se pide otro. `describe` puede
/// devolver mucho, pero el blob solo pide sus secciones chicas.
pub const REPLY_ROOM: usize = 512;

/// Un reclamo de memoria, como lo devuelve `mem.claim`.
#[derive(Clone, Copy)]
pub struct Claim {
    /// Con que se lo nombra despues. Nunca se reusa (D14).
    pub handle: u64,
    /// Donde quedo, en fisicas.
    pub start: u64,
}

/// Donde se configura PCIe, y que buses cubre.
pub struct Bus {
    /// La direccion del primero. Cada uno ocupa un MiB.
    pub base: u64,
    pub first: u64,
    pub last: u64,
}

/// El canal del blob hacia el kernel.
pub struct Session<const R: usize = REPLY_ROOM> {
    next_id: u64,
    /// Cuantas veces por segundo sube el contador de la maquina. Cero si no lo
    /// dice.
    hz: u64,
    /// Sin inicializar **a proposito**: lo llena el kernel. Ponerlo en cero
    /// haria que el compilador llame a `memset`, que es una entrada en la GOT, y
    /// eso en un blob no puede existir (ver `blob.ld`).
    reply: core::mem::MaybeUninit<[u8; R]>,
}

impl<const R: usize> Session<R> {
    pub fn new() -> Self {
        Self { next_id: 0x0B10, hz: 0, reply: core::mem::MaybeUninit::uninit() }
    }

    /// Averigua a que ritmo sube el reloj, para poder esperar en tiempo.
    ///
    /// Va aparte de `new` y no adentro: si `new` usara lo que esta armando y
    /// despues lo devolviera, el compilador lo copiaria con un `memcpy`, que en un
    /// blob no puede existir (ver `blob.ld`).
    pub fn learn_the_clock(&mut self) {
        self.hz = self.clock_hz().unwrap_or(0);
    }

    /// A que ritmo sube el contador. El contador lo lee el blob solo, que es una
    /// instruccion; el ritmo lo sabe el kernel.
    fn clock_hz(&mut self) -> Option<u64> {
        let id = self.id();
        let mut w = Writer::<REQUEST_ROOM>::new();
        w.array(3);
        w.uint(id);
        w.text("describe");
        w.map(1);
        w.text("what");
        w.array(1);
        w.text("clock");
        let mut r = self.send(w.done()?)?;
        r.find("clock")?;
        r.find("hz")?;
        r.uint()
    }

    /// Cuanto es esperar esos milisegundos.
    ///
    /// En tiempo y no en vueltas: las mismas vueltas son un segundo en una maquina
    /// y veinte milisegundos en otra, y un disco que sale de dormir no entiende de
    /// vueltas.
    pub fn patience(&self, ms: u64) -> Patience {
        Patience { until: gate::ticks() + self.hz / 1000 * ms, timed: self.hz != 0, spins: 0 }
    }

    /// Un identificador distinto para cada pedido. El kernel lo devuelve tal
    /// cual, que es como se reconoce a que pregunta contesta una respuesta.
    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Manda un pedido ya armado y deja el lector **sobre el payload**.
    ///
    /// Devuelve `None` si el kernel no contesto o si contesto que no. Que el
    /// error no diga cual es no es descuido: el blob no tiene por donde
    /// contarlo, y lo que importa afuera es que no siguio adelante como si
    /// hubiera andado.
    fn send(&mut self, request: &[u8]) -> Option<Reader<'_>> {
        let room = self.reply.as_mut_ptr() as *mut u8;
        // SAFETY: `room` son R bytes nuestros, y el pedido vive
        // mientras dure la llamada.
        let used =
            unsafe { gate::service(request.as_ptr(), request.len(), room, R) };
        if used == 0 || used > R {
            return None;
        }
        // SAFETY: el kernel dejo `used` bytes ahi, asi que esa parte ya no esta
        // sin inicializar.
        let bytes = unsafe { core::slice::from_raw_parts(room as *const u8, used) };

        // Toda respuesta es `[id, ok, payload]`.
        let mut r = Reader::new(bytes);
        r.array()?;
        r.uint()?;
        if !r.bool()? {
            return None;
        }
        Some(r)
    }

    /// Donde se configura PCIe, que es lo primero que necesita cualquier driver.
    ///
    /// El kernel publica **donde preguntar**, no que hay conectado: quien
    /// recorre el bus es el agente (D4, P4).
    pub fn pcie(&mut self) -> Option<Bus> {
        let id = self.id();
        let mut w = Writer::<REQUEST_ROOM>::new();
        w.array(3);
        w.uint(id);
        w.text("describe");
        w.map(1);
        w.text("what");
        w.array(1);
        w.text("pcie");
        let mut r = self.send(w.done()?)?;
        r.find("pcie")?;
        // Tres busquedas sobre el mismo mapa, cada una desde el principio: `find`
        // avanza, y en que orden vienen no es asunto de quien lee.
        let map = r.rest();
        let look = |name: &str| {
            let mut r = Reader::new(map);
            r.find(name)?;
            r.uint()
        };
        Some(Bus { base: look("base")?, first: look("bus_start")?, last: look("bus_end")? })
    }

    /// Reclama un rango exacto de direcciones. Asi se pide MMIO.
    pub fn claim_at(&mut self, at: u64, bytes: u64) -> Option<Claim> {
        let id = self.id();
        let mut w = Writer::<REQUEST_ROOM>::new();
        w.array(3);
        w.uint(id);
        w.text("mem.claim");
        w.map(2);
        w.text("at");
        w.uint(at);
        w.text("bytes");
        w.uint(bytes);
        self.claim_reply(w.done()?)
    }

    /// Reclama memoria por tamano, y la deja alcanzable sin privilegio.
    ///
    /// `user` va en true porque el blob corre `supervised` (D29): sin ese bit el
    /// silicio no lo deja ni leer lo que reclamo.
    pub fn claim(&mut self, bytes: u64, align: u64) -> Option<Claim> {
        let id = self.id();
        let mut w = Writer::<REQUEST_ROOM>::new();
        w.array(3);
        w.uint(id);
        w.text("mem.claim");
        w.map(3);
        w.text("bytes");
        w.uint(bytes);
        w.text("align");
        w.uint(align);
        w.text("user");
        w.bool(true);
        self.claim_reply(w.done()?)
    }

    /// La parte comun de los dos: mandar y sacar handle y direccion.
    fn claim_reply(&mut self, request: &[u8]) -> Option<Claim> {
        let mut r = self.send(request)?;
        // Se lee dos veces desde el principio del mapa porque `find` avanza: son
        // dos busquedas independientes sobre la misma respuesta.
        let mut again = Reader::new(r.rest());
        r.find("handle")?;
        let handle = r.uint()?;
        again.find("start")?;
        let start = again.uint()?;
        Some(Claim { handle, start })
    }

    /// Lee un registro con el ancho **exacto** que el aparato pide.
    ///
    /// El ancho no es un detalle: un registro de dispositivo que solo acepta
    /// lecturas de 32 bits, leido de a un byte, devuelve ceros en x86_64 y mata
    /// el bus en aarch64. El mismo pedido: en una arquitectura miente, en la
    /// otra mata.
    pub fn read_reg(&mut self, handle: u64, off: u64, width: u64) -> Option<u64> {
        let id = self.id();
        let mut w = Writer::<REQUEST_ROOM>::new();
        w.array(3);
        w.uint(id);
        w.text("mem.read");
        w.map(4);
        w.text("handle");
        w.uint(handle);
        w.text("off");
        w.uint(off);
        w.text("len");
        w.uint(width);
        w.text("width");
        w.uint(width);
        let mut r = self.send(w.done()?)?;
        r.find("bytes")?;
        let got = r.bytes()?;
        if got.len() as u64 != width {
            return None;
        }
        let mut value: u64 = 0;
        // Little-endian, de a un byte: armarlo asi evita depender de que el
        // largo sea uno de los que `from_le_bytes` sabe.
        for (i, b) in got.iter().enumerate() {
            value |= (*b as u64) << (8 * i);
        }
        Some(value)
    }

    /// Atajo para lo mas comun: un registro de 32 bits.
    pub fn read_u32(&mut self, handle: u64, off: u64) -> Option<u32> {
        self.read_reg(handle, off, 4).map(|v| v as u32)
    }

    /// Escribe un registro con el ancho exacto que el aparato pide.
    ///
    /// Partir una escritura de 64 bits en dos de 32 no es lo mismo: hay
    /// registros que solo se toman enteros, y el aparato se queda con media
    /// direccion sin avisar.
    pub fn write_reg(&mut self, handle: u64, off: u64, value: u64, width: u64) -> Option<()> {
        let id = self.id();
        let mut w = Writer::<REQUEST_ROOM>::new();
        w.array(3);
        w.uint(id);
        w.text("mem.write");
        w.map(4);
        w.text("handle");
        w.uint(handle);
        w.text("off");
        w.uint(off);
        w.text("width");
        w.uint(width);
        w.text("bytes");
        let bytes = value.to_le_bytes();
        w.blob(&bytes[..width as usize]);
        self.send(w.done()?).map(|_| ())
    }

    /// Le declara al IOMMU que ese aparato puede alcanzar esa memoria (D8).
    ///
    /// Sin esto el aparato **no llega**: el IOMMU arranca encendido y vacio, y
    /// un DMA no declarado se ve exactamente igual que un aparato que no
    /// contesta.
    pub fn dma_allow(&mut self, device: u64, handle: u64) -> Option<()> {
        let id = self.id();
        let mut w = Writer::<REQUEST_ROOM>::new();
        w.array(3);
        w.uint(id);
        w.text("dma.allow");
        w.map(2);
        w.text("device");
        w.uint(device);
        w.text("handle");
        w.uint(handle);
        self.send(w.done()?).map(|_| ())
    }

    /// Escribe dos bytes en un reclamo. Alcanza para prender un aparato del bus.
    pub fn write_u16(&mut self, handle: u64, off: u64, value: u16) -> Option<()> {
        let id = self.id();
        let mut w = Writer::<REQUEST_ROOM>::new();
        w.array(3);
        w.uint(id);
        w.text("mem.write");
        w.map(3);
        w.text("handle");
        w.uint(handle);
        w.text("off");
        w.uint(off);
        w.text("bytes");
        w.blob(&value.to_le_bytes());
        self.send(w.done()?).map(|_| ())
    }

    /// Devuelve lo reclamado. Lo que el agente toma, el agente devuelve.
    pub fn release(&mut self, handle: u64) -> Option<()> {
        let id = self.id();
        let mut w = Writer::<REQUEST_ROOM>::new();
        w.array(3);
        w.uint(id);
        w.text("release");
        w.map(1);
        w.text("handle");
        w.uint(handle);
        self.send(w.done()?).map(|_| ())
    }

    /// Reclama memoria **sin** dejarla alcanzable sin privilegio: es lo que pide
    /// `exec raw`, que corre en un nucleo propio con el privilegio entero.
    pub fn claim_private(&mut self, bytes: u64, align: u64) -> Option<Claim> {
        let id = self.id();
        let mut w = Writer::<REQUEST_ROOM>::new();
        w.array(3);
        w.uint(id);
        w.text("mem.claim");
        w.map(2);
        w.text("bytes");
        w.uint(bytes);
        w.text("align");
        w.uint(align);
        self.claim_reply(w.done()?)
    }

    /// Lo mismo, debajo de una direccion. Hay aparatos que solo saben escribir 32 bits de
    /// direccion, y lo que quede mas arriba no lo alcanzan.
    pub fn claim_private_below(&mut self, bytes: u64, align: u64, below: u64) -> Option<Claim> {
        let id = self.id();
        let mut w = Writer::<REQUEST_ROOM>::new();
        w.array(3);
        w.uint(id);
        w.text("mem.claim");
        w.map(3);
        w.text("bytes");
        w.uint(bytes);
        w.text("align");
        w.uint(align);
        w.text("below");
        w.uint(below);
        self.claim_reply(w.done()?)
    }

    /// Escribe en un reclamo. En uno privado es el unico camino: el que corre sin
    /// privilegio no lo alcanza, y el kernel si.
    ///
    /// `N` es cuanto lugar se arma para el pedido: los datos, y unos 64 bytes mas.
    pub fn write<const N: usize>(&mut self, handle: u64, off: u64, data: &[u8]) -> Option<()> {
        let id = self.id();
        let mut w = Writer::<N>::new();
        w.array(3);
        w.uint(id);
        w.text("mem.write");
        w.map(3);
        w.text("handle");
        w.uint(handle);
        w.text("off");
        w.uint(off);
        w.text("bytes");
        w.blob(data);
        self.send(w.done()?).map(|_| ())
    }

    /// Reclama un nucleo cualquiera de los que haya libres.
    ///
    /// Se prueban en orden y se sigue con el proximo si uno no se puede: el que esta
    /// atendiendo este pedido tambien figura en la lista, y ese nunca se puede.
    pub fn claim_core(&mut self) -> Option<u64> {
        let mut which = 0;
        loop {
            let name = self.core_at(which)?;
            let id = self.id();
            let mut w = Writer::<REQUEST_ROOM>::new();
            w.array(3);
            w.uint(id);
            w.text("core.claim");
            w.map(1);
            w.text("id");
            w.uint(name);
            if let Some(mut r) = self.send(w.done()?) {
                r.find("handle")?;
                return r.uint();
            }
            which += 1;
        }
    }

    /// Como nombra la maquina al nucleo que esta en ese lugar de su lista.
    fn core_at(&mut self, which: u64) -> Option<u64> {
        let id = self.id();
        let mut w = Writer::<REQUEST_ROOM>::new();
        w.array(3);
        w.uint(id);
        w.text("describe");
        w.map(1);
        w.text("what");
        w.array(1);
        w.text("cpus");
        let mut r = self.send(w.done()?)?;
        r.find("cpus")?;
        if which >= r.array()? {
            return None;
        }
        for _ in 0..which {
            r.skip()?;
        }
        r.find("id")?;
        r.uint()
    }

    /// Manda a correr eso en un nucleo reclamado, con el privilegio entero, y no
    /// espera a que termine.
    pub fn start_on(&mut self, core: u64, handle: u64, off: u64) -> Option<()> {
        let id = self.id();
        let mut w = Writer::<REQUEST_ROOM>::new();
        w.array(3);
        w.uint(id);
        w.text("exec");
        w.map(5);
        w.text("handle");
        w.uint(handle);
        w.text("off");
        w.uint(off);
        w.text("mode");
        w.text("raw");
        w.text("core");
        w.uint(core);
        w.text("wait");
        w.bool(false);
        self.send(w.done()?).map(|_| ())
    }

    /// Los numeros impredecibles que trajo el firmware, si trajo. **Se entregan una sola
    /// vez**: el que los pide los gasta (D32).
    pub fn randomness(&mut self, out: &mut [u8; 64]) -> Option<()> {
        let id = self.id();
        let mut w = Writer::<REQUEST_ROOM>::new();
        w.array(3);
        w.uint(id);
        w.text("describe");
        w.map(1);
        w.text("what");
        w.array(1);
        w.text("randomness");
        let mut r = self.send(w.done()?)?;
        r.find("randomness")?;
        let got = r.bytes()?;
        if got.len() != out.len() {
            return None;
        }
        out.copy_from_slice(got);
        // Que no quede otra copia en el lugar de las respuestas.
        let room = self.reply.as_mut_ptr() as *mut u8;
        for i in 0..R {
            // SAFETY: son R bytes nuestros, y lo prestado ya se copio.
            unsafe { room.add(i).write_volatile(0) };
        }
        Some(())
    }

    /// El acuerdo del buzon de `listen`, como lo publica el kernel (D28).
    pub fn channel(&mut self) -> Option<Channel> {
        let id = self.id();
        let mut w = Writer::<REQUEST_ROOM>::new();
        w.array(3);
        w.uint(id);
        w.text("describe");
        w.map(1);
        w.text("what");
        w.array(1);
        w.text("channel");
        let r = self.send(w.done()?)?;
        let section = r.rest();
        let in_section = |key: &str| {
            let mut r = Reader::new(section);
            r.find("channel")?;
            r.find(key)?;
            Some(r)
        };
        let mut out = Channel {
            magic: in_section("magic")?.uint()? as u32,
            version: in_section("version")?.uint()? as u32,
            layout: [0; 8],
            bell: [(0, 0, 0); 2],
            bells: 0,
            bell_by_register: false,
        };
        let layout = in_section("layout")?.rest();
        for (i, name) in Channel::FIELDS.iter().enumerate() {
            let mut r = Reader::new(layout);
            r.find(name)?;
            out.layout[i] = r.uint()? as u32;
        }
        let bell = in_section("doorbell")?;
        let bell = bell.rest();
        let mut how = Reader::new(bell);
        how.find("how")?;
        out.bell_by_register = how.text()? == b"msr";
        let mut writes = Reader::new(bell);
        writes.find("writes")?;
        let count = writes.array()?;
        if count as usize > out.bell.len() {
            return None;
        }
        for i in 0..count as usize {
            writes.array()?;
            out.bell[i] = (writes.uint()?, writes.uint()?, writes.uint()? as u8);
        }
        out.bells = count as u32;
        Some(out)
    }

    /// Le entrega al kernel un buzon armado en ese reclamo, como segundo canal.
    pub fn listen(&mut self, handle: u64) -> Option<()> {
        let id = self.id();
        let mut w = Writer::<REQUEST_ROOM>::new();
        w.array(3);
        w.uint(id);
        w.text("listen");
        w.map(1);
        w.text("handle");
        w.uint(handle);
        self.send(w.done()?).map(|_| ())
    }

    /// Donde esta la pantalla: direccion, ancho, alto y paso entre filas. `None` si la
    /// maquina no tiene.
    pub fn screen(&mut self) -> Option<(u64, u32, u32, u32)> {
        let id = self.id();
        let mut w = Writer::<REQUEST_ROOM>::new();
        w.array(3);
        w.uint(id);
        w.text("describe");
        w.map(1);
        w.text("what");
        w.array(1);
        w.text("screen");
        let mut r = self.send(w.done()?)?;
        r.find("screen")?;
        let map = r.rest();
        let look = |name: &str| {
            let mut r = Reader::new(map);
            r.find(name)?;
            r.uint()
        };
        Some((look("base")?, look("width")? as u32, look("height")? as u32, look("stride")? as u32))
    }

    /// A que ritmo sube el contador de la maquina. Cero si no lo dice.
    pub fn hz(&self) -> u64 {
        self.hz
    }
}

/// El acuerdo del buzon, sin nada horneado (D28, P4).
#[derive(Clone, Copy)]
#[repr(C)]
pub struct Channel {
    pub magic: u32,
    pub version: u32,
    /// Donde va cada campo, en el orden de `FIELDS`.
    pub layout: [u32; 8],
    /// Las escrituras que tocan el timbre: donde, que, y de cuantos bytes.
    pub bell: [(u64, u64, u8); 2],
    pub bells: u32,
    /// Si esas escrituras son a registros del procesador y no a memoria.
    pub bell_by_register: bool,
}

impl Channel {
    pub const FIELDS: [&'static str; 8] = [
        "magic",
        "version",
        "capacity",
        "request_head",
        "request_tail",
        "response_head",
        "response_tail",
        "rings",
    ];
    pub const CAPACITY: usize = 2;
    pub const REQUEST_HEAD: usize = 3;
    pub const REQUEST_TAIL: usize = 4;
    pub const RESPONSE_HEAD: usize = 5;
    pub const RESPONSE_TAIL: usize = 6;
    pub const RINGS: usize = 7;
}

/// Una espera que se termina.
pub struct Patience {
    until: u64,
    timed: bool,
    spins: u32,
}

impl Patience {
    /// Si ya se espero lo que se iba a esperar.
    pub fn is_over(&mut self) -> bool {
        self.spins = self.spins.wrapping_add(1);
        if self.timed {
            gate::ticks() >= self.until
        } else {
            // La maquina que no dice a que ritmo sube su reloj: un tope
            // cualquiera, para no quedarse para siempre.
            self.spins > 200_000_000
        }
    }
}
