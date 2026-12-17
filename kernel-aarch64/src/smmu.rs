//! El IOMMU de ARM (SMMUv3), que es quien hace cumplir `dma.allow` (D8).
//!
//! # Que problema resuelve
//!
//! El mismo que el VT-d de x86_64, y por eso conviene leer primero
//! `kernel-x86_64/src/iommu.rs`: un aparato que hace DMA escribe en la RAM por
//! su cuenta, sin pasar por el CPU y sin mirar las tablas de paginas, asi que un
//! puntero mal puesto no da fault — da memoria distinta, en silencio.
//!
//! # En que NO se parece al de Intel
//!
//! Aca esta la razon de D22. Los dos hacen lo mismo y no se parecen en nada:
//!
//! - **Al VT-d se le habla por registros; al SMMUv3 por colas en memoria.** Para
//!   decirle "olvidate de lo que tenias cacheado" hay que dejarle un comando en
//!   un anillo y tocarle el registro que dice hasta donde escribimos. No hay una
//!   escritura que invalide: hay un productor y un consumidor.
//! - **La tabla que lo indexa no es por bus sino por aparato.** El silicio ve
//!   llegar un `StreamID` —en PCIe es el mismo numero que usa el bus, bus,
//!   dispositivo y funcion juntos— y con el entra a la **tabla de streams**.
//!   Cada entrada son 64 bytes y describe la traduccion completa de ese aparato.
//! - **Se prefiere la traduccion de etapa 2**, la que existe para virtualizar. No
//!   es porque haya maquinas virtuales: es la unica de las dos etapas cuya entrada
//!   de stream lleva **directo** la raiz de las tablas del aparato, sin un
//!   descriptor de contexto en el medio. Si la maquina no la trae —las dos son
//!   opcionales— se usa la 1, con ese descriptor.
//!
//! # Como queda armado
//!
//! ```text
//!   STRTAB_BASE -> tabla de streams -> tabla de streams -> tablas de traduccion
//!                  (nivel 1)           (nivel 2, 64          (4 niveles, como
//!                                       aparatos)             las de paginas)
//!
//!   CMDQ_BASE   -> anillo de comandos   (invalidar, sincronizar)
//!   EVENTQ_BASE -> anillo de eventos    (lo que el silicio nego, anotado)
//! ```
//!
//! # Puede haber varios
//!
//! Una maquina grande trae uno por raiz de bus, y **cada uno nombra a los aparatos a
//! su manera**: el mismo numero es uno en este y otro en aquel. Asi que de cada
//! aparato hay que saber dos cosas, cual de todos le toca y con que numero lo ve
//! llegar, y las dos las dice la maquina (`acpi::route`). Con cada uno va todo lo
//! suyo: su tabla, sus anillos, y su forma, porque tampoco tienen por que ser
//! iguales.
//!
//! La tabla de streams va en dos niveles por la misma razon por la que el VT-d
//! arma una tabla de contexto por bus: en una sola pieza habria que reservar
//! 64 bytes por cada aparato que la maquina pueda nombrar —megabytes— para una
//! maquina que suele tener tres.

use kernel_core::acpi::{self, Hardware, Iommu, Route};
use kernel_core::memory::Kind;

// --- Registros, como desplazamiento desde la base --------------------------
const IDR0: u64 = 0x00;
const IDR1: u64 = 0x04;
const IDR5: u64 = 0x14;
const CR0: u64 = 0x20;
const CR0ACK: u64 = 0x24;
const CR1: u64 = 0x28;
const CR2: u64 = 0x2C;
const GERROR: u64 = 0x60;
const GERRORN: u64 = 0x64;
const STRTAB_BASE: u64 = 0x80;
const STRTAB_BASE_CFG: u64 = 0x88;
const CMDQ_BASE: u64 = 0x90;
const CMDQ_PROD: u64 = 0x98;
const CMDQ_CONS: u64 = 0x9C;
const EVENTQ_BASE: u64 = 0xA0;

/// Los punteros de la cola de eventos viven en la **segunda pagina** del bloque
/// de registros, y no es un capricho del que escribio el manual: asi se le puede
/// dar la cola de eventos a otro nivel de privilegio sin darle el resto del
/// SMMU. Buscarlos en la primera pagina es leer basura.
const EVENTQ_PROD: u64 = 0x1_00A8;
const EVENTQ_CONS: u64 = 0x1_00AC;

/// Bit 0 de CR0: encender la traduccion.
const CR0_SMMUEN: u32 = 1 << 0;
/// Bit 2: hacerle caso a la cola de eventos.
const CR0_EVENTQEN: u32 = 1 << 2;
/// Bit 3: hacerle caso a la cola de comandos.
const CR0_CMDQEN: u32 = 1 << 3;

// --- Comandos ---------------------------------------------------------------
/// Olvidate de la entrada de stream de este aparato.
const CMD_CFGI_STE: u64 = 0x03;
/// Olvidate de un rango de entradas de stream. Con `range = 31`, de todas.
const CMD_CFGI_STE_RANGE: u64 = 0x04;
/// Olvidate del contexto de este aparato, que es lo que se usa en etapa 1.
const CMD_CFGI_CD_ALL: u64 = 0x06;
/// Olvidate de las traducciones de este dominio.
const CMD_TLBI_S12_VMALL: u64 = 0x28;
/// Olvidate de todas las traducciones.
const CMD_TLBI_NSNH_ALL: u64 = 0x30;
/// Avisame cuando terminaste lo anterior.
const CMD_SYNC: u64 = 0x46;

// --- Lo que se le reserva ---------------------------------------------------
/// Cuantos aparatos entran en una tabla de streams de nivel 2. Sesenta y cuatro
/// entradas de 64 bytes son exactamente una pagina, y 6 es uno de los tres
/// valores que el silicio acepta para partir el numero de aparato.
const SPLIT: u32 = 6;

/// Hasta cuantos bits de numero de aparato se cubren. En PCIe el numero tiene 16,
/// pero el que ve el SMMU puede estar corrido: en una maquina con varias raices, las
/// de mas alla arrancan mas arriba. El tope real sale de lo que diga la maquina.
const MAX_SID_BITS: u32 = 20;
/// Y cuantos si no dice nada: el bus entero.
const BUS_BITS: u32 = 16;

/// Cuantas paginas de 4 KiB hay para repartir entre tablas de streams de nivel 2
/// y tablas de traduccion. Es el mismo pozo para las dos cosas porque las dos
/// son paginas: el que primero pida, primero se lleva. Las que se vacian vuelven.
const POOL: usize = 512;

/// Cuantos comandos y cuantos eventos entran en cada anillo, como potencia de 2.
const QUEUE_BITS: u32 = 6;
const QUEUE_ENTRIES: usize = 1 << QUEUE_BITS;

/// Con cuantos dominios se puede trabajar. El dominio es con que nombre recuerda
/// el silicio las traducciones, y va **uno por aparato**: con el mismo para todos
/// y tablas distintas, lo que se acordaba de uno servia para otro. El cero no
/// identifica nada, y ocho bits los tienen todos.
const MAX_VMID: u64 = 255;

/// Hasta cuantos bits de direccion se le declaran a un aparato: 44, o sea 16 TiB.
const MAX_BITS: u32 = 44;

/// La forma de las tablas de un aparato, que depende de cuantos bits de direccion
/// maneja **esta** maquina (P4).
///
/// El tamano de entrada se pide igual al de salida. Uno mas grande no es valido, y
/// uno mas chico —39 bits, que alcanzarian de sobra— en la maquina de prueba no se
/// rechazo: se reinterpreto, y la direccion que pedia el aparato se recortaba en
/// silencio.
#[derive(Clone, Copy)]
struct Shape {
    /// Cuantos bits de direccion tiene.
    bits: u32,
    /// Cuantos niveles se recorren.
    levels: u32,
    /// Cuantas paginas seguidas ocupa la raiz. Con menos de 44 bits no se puede
    /// arrancar en el nivel de mas arriba: se arranca en el siguiente, con varias
    /// tablas pegadas.
    root_pages: usize,
}

impl Shape {
    const fn new(bits: u32) -> Self {
        if bits >= 44 {
            Self { bits, levels: 4, root_pages: 1 }
        } else {
            let extra = bits.saturating_sub(39);
            Self { bits, levels: 3, root_pages: 1 << extra }
        }
    }
}

#[repr(C, align(4096))]
struct Pages([[u64; 512]; POOL]);

/// Todo esto vive adentro de la imagen del kernel, que el mapa informa como
/// memoria del kernel y por lo tanto nunca se entrega (D12). Si viviera en
/// memoria reclamable, el agente podria pedir justo las tablas que dicen lo que
/// puede tocar cada aparato.
static mut PAGES: Pages = Pages([[0; 512]; POOL]);
/// Cuales estan repartidas, un bit cada una.
static mut TAKEN: [u64; POOL / 64] = [0; POOL / 64];
/// Cuantos dominios ya se dieron.
static mut DOMAINS: u64 = 0;

/// Uno de los SMMU de la maquina, encendido.
struct Unit {
    /// Donde estan sus registros.
    base: u64,
    /// La tabla de streams de nivel 1. El silicio se come los bits de abajo de la
    /// direccion que le demos, asi que tiene que estar alineada a su tamano.
    ///
    /// **Sale del pozo, que alinea a mano, y no es un rodeo.** Un `align` mayor que
    /// la pagina es una promesa que el cargador no cumple: el linker deja el simbolo
    /// alineado adentro de la imagen, pero UEFI la carga en una direccion alineada a
    /// 4 KiB. Lo caro no es que la tabla quede desalineada — es que **el compilador
    /// le cree al `align`** y, sabiendo que los bits de abajo "son cero", simplifica
    /// la mascara con la que se arma la direccion. La tabla terminaba apuntando una
    /// pagina mas abajo y el SMMU leia ceros donde escribimos.
    streams: u64,
    /// Cuantos bits de numero de aparato cubre esa tabla.
    sid_bits: u32,
    /// Los dos anillos, que entran en la misma pagina. El de comandos lleva dos
    /// palabras por comando y el de eventos cuatro.
    commands: u64,
    events: u64,
    /// Cuantos bits de indice tiene cada uno. Puede ser menos que `QUEUE_BITS` si el
    /// silicio no los acepta tan grandes.
    command_bits: u32,
    event_bits: u32,
    /// En cual de las dos etapas traduce.
    ///
    /// La 2 es la natural para esto —la entrada del aparato lleva directo la raiz de
    /// sus tablas— y la 1 es la que usa un sistema operativo comun, con un
    /// descriptor en el medio. **Las dos son opcionales**: hay SMMUs que traen una
    /// sola. Con una alcanza, y cual es lo dice la maquina (P4).
    stage_1: bool,
    shape: Shape,
}

/// Los que estan encendidos. Todos o ninguno: ver `install`.
static mut UNITS: [Option<Unit>; acpi::MAX_IOMMUS] = [const { None }; acpi::MAX_IOMMUS];

/// Cuantos accesos nego el silicio desde el arranque. Se cuenta al vaciar la
/// cola: si no se vaciara, se llenaria y los siguientes se perderian.
static mut DENIED: u64 = 0;

fn units() -> impl Iterator<Item = &'static Unit> {
    // SAFETY: los escribe `install`, una vez, antes de que nadie pregunte.
    unsafe { &*core::ptr::addr_of!(UNITS) }.iter().flatten()
}

impl Unit {
    unsafe fn read32(&self, off: u64) -> u32 {
        core::ptr::read_volatile((self.base + off) as *const u32)
    }

    unsafe fn write32(&self, off: u64, v: u32) {
        core::ptr::write_volatile((self.base + off) as *mut u32, v);
    }

    unsafe fn write64(&self, off: u64, v: u64) {
        core::ptr::write_volatile((self.base + off) as *mut u64, v);
    }
}

/// Que lo escrito hasta aca se vea antes que lo que viene despues.
unsafe fn barrier() {
    core::arch::asm!("dsb sy", options(nomem, nostack, preserves_flags));
}

/// Empuja lo escrito en memoria hasta donde lo ve el SMMU.
///
/// Las tablas y los anillos los escribe el CPU, que tiene cache, y los lee el
/// SMMU, que puede no compartirla. En QEMU no hay caches y esto no cambia nada;
/// en silicio de verdad, sin esto el SMMU lee la version vieja de una tabla que
/// para el CPU ya estaba escrita — y el sintoma seria un permiso que no toma.
///
/// El tamano de la linea de cache no se supone: lo dice `CTR_EL0` (P4).
pub unsafe fn publish(addr: u64, bytes: usize) {
    let ctr: u64;
    core::arch::asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack));
    let line = 4u64 << ((ctr >> 16) & 0xF);

    let end = addr + bytes as u64;
    let mut a = addr & !(line - 1);
    while a < end {
        core::arch::asm!("dc civac, {}", in(reg) a, options(nostack, preserves_flags));
        a += line;
    }
    barrier();
}

/// Una pagina en blanco, del pozo.
unsafe fn take_page() -> Option<u64> {
    take_pages(1)
}

/// Varias seguidas, alineadas a su tamano entre todas.
unsafe fn take_pages(how_many: usize) -> Option<u64> {
    let taken = &mut *core::ptr::addr_of_mut!(TAKEN);
    let first = core::ptr::addr_of!(PAGES) as u64;
    let size = how_many as u64 * 4096;
    let i = (0..=POOL - how_many).find(|i| {
        (first + *i as u64 * 4096) % size == 0
            && (*i..*i + how_many).all(|k| taken[k / 64] & (1 << (k % 64)) == 0)
    })?;
    for k in i..i + how_many {
        taken[k / 64] |= 1 << (k % 64);
    }
    let p = first + i as u64 * 4096;
    core::ptr::write_bytes(p as *mut u8, 0, size as usize);
    publish(p, size as usize);
    Some(p)
}

/// Devuelve una tabla que quedo vacia. Se puede volver a repartir enseguida
/// porque quien la suelta invalida todo antes de volver.
unsafe fn give_page(addr: u64) {
    let i = ((addr - core::ptr::addr_of!(PAGES) as u64) / 4096) as usize;
    if i < POOL {
        (*core::ptr::addr_of_mut!(TAKEN))[i / 64] &= !(1 << (i % 64));
    }
}

// ---------------------------------------------------------------------------
// La cola de comandos
// ---------------------------------------------------------------------------

/// Deja un comando en el anillo y le avisa al silicio que lo mire.
///
/// El anillo tiene un indice de productor y uno de consumidor, y el bit de
/// arriba del indice dice cuantas vueltas lleva dado: sin el, un anillo lleno y
/// uno vacio se verian iguales.
unsafe fn push(u: &Unit, dw0: u64, dw1: u64) -> Result<(), &'static str> {
    let mask = (1u32 << u.command_bits) - 1;
    let wrap = 1u32 << u.command_bits;

    let prod = u.read32(CMDQ_PROD);
    // Esperar lugar: lleno es "el productor le lleva una vuelta al consumidor".
    let mut rounds = 0;
    loop {
        let cons = u.read32(CMDQ_CONS);
        if (prod & mask) != (cons & mask) || (prod & wrap) == (cons & wrap) {
            break;
        }
        rounds += 1;
        if rounds > 1_000_000 {
            return Err("the SMMU command queue does not drain");
        }
        core::hint::spin_loop();
    }

    let slot = (prod & mask) as usize * 2;
    let at = (u.commands as *mut u64).add(slot);
    *at = dw0;
    *at.add(1) = dw1;
    publish(at as u64, 16);

    // Y recien ahora avisar. Al reves, el silicio podria leer la ranura antes de
    // que este escrita.
    let next = if (prod & mask) == mask { (prod ^ wrap) & !mask } else { prod + 1 };
    u.write32(CMDQ_PROD, next);
    Ok(())
}

/// Deja un `SYNC` y espera a que el silicio lo consuma.
///
/// Es la unica forma de saber que las invalidaciones de arriba ya ocurrieron:
/// dejar el comando no es que se haya ejecutado, y creer que si es el error que
/// hace que un permiso recien dado no ande una vez de cada tantas.
unsafe fn sync(u: &Unit) -> Result<(), &'static str> {
    push(u, CMD_SYNC, 0)?;
    let prod = u.read32(CMDQ_PROD);
    let mut rounds = 0;
    while u.read32(CMDQ_CONS) != prod {
        rounds += 1;
        if rounds > 10_000_000 {
            return Err("the SMMU did not finish its commands");
        }
        core::hint::spin_loop();
    }
    Ok(())
}

/// Que se olvide de todo lo que tenia cacheado sobre un aparato.
unsafe fn invalidate(u: &Unit, sid: u32) -> Result<(), &'static str> {
    // Con el ultimo campo en cero olvida tambien el descriptor de arriba, que
    // puede haberse armado recien.
    push(u, CMD_CFGI_STE | ((sid as u64) << 32), 0)?;
    if u.stage_1 {
        push(u, CMD_CFGI_CD_ALL | ((sid as u64) << 32), 0)?;
        push(u, CMD_TLBI_NSNH_ALL, 0)?;
        return sync(u);
    }
    let vmid = *entry_for(u, sid)?.add(2) & 0xFFFF;
    push(u, CMD_TLBI_S12_VMALL | (vmid << 32), 0)?;
    sync(u)
}

// ---------------------------------------------------------------------------
// La tabla de streams
// ---------------------------------------------------------------------------

/// La entrada de 64 bytes de un aparato, armando la tabla de nivel 2 si es la
/// primera vez que aparece uno de ese grupo.
unsafe fn entry_for(u: &Unit, sid: u32) -> Result<*mut u64, &'static str> {
    if sid >= (1 << u.sid_bits) {
        return Err("this machine names no device with that number");
    }
    let top = (u.streams as *mut u64).add((sid >> SPLIT) as usize);
    let bottom = (sid & ((1 << SPLIT) - 1)) as usize;

    // Los cinco bits de abajo del descriptor son el `span`: cuantas entradas
    // tiene la tabla de abajo. En cero, no hay tabla — y un aparato que cae ahi
    // se aborta y **queda anotado**, que es justo el estado inicial que D8 pide.
    if *top & 0x1F == 0 {
        let page = take_page().ok_or("no pages left for the stream table")?;
        *top = (page & 0x000F_FFFF_FFFF_FFC0) | (SPLIT as u64 + 1);
        publish(top as u64, 8);
    }
    let table = *top & 0x000F_FFFF_FFFF_FFC0;
    Ok((table as *mut u64).add(bottom * 8))
}

/// La raiz de las tablas de traduccion de un aparato, armandolas si hace falta.
///
/// Cada aparato tiene las suyas: compartirlas seria que permitirle algo a uno se
/// lo permita al otro, y eso ya no seria lo que el agente declaro.
unsafe fn tables_for(u: &Unit, sid: u32, oas: u64) -> Result<u64, &'static str> {
    let ste = entry_for(u, sid)?;

    // Bit 0: la entrada vale. Si ya valia, sus tablas son las que ya estaban.
    if *ste & 1 != 0 {
        if u.stage_1 {
            let context = (*ste & 0x000F_FFFF_FFFF_FFC0) as *const u64;
            return Ok(*context.add(1) & 0x000F_FFFF_FFFF_FFF0);
        }
        return Ok(*ste.add(3) & 0x000F_FFFF_FFFF_FFF0);
    }

    if DOMAINS >= MAX_VMID {
        return Err("no iommu domains left");
    }
    let shape = u.shape;
    let root = take_pages(shape.root_pages).ok_or("no table pages left")?;
    DOMAINS += 1;

    if u.stage_1 {
        let Some(context) = take_page() else {
            give_page(root);
            return Err("no table pages left");
        };
        describe_context(context as *mut u64, root, oas);
        // Con un solo contexto, leido cacheando y compartido con los nucleos, y la
        // compartibilidad de cada pedido la pone quien pide.
        *ste.add(1) = 0b10 | (1 << 2) | (1 << 4) | (3 << 6) | (1 << 44);
        for i in 2..8 {
            *ste.add(i) = 0;
        }
        publish(ste as u64 + 8, 56);
        // Vale, y traduce en etapa 1 (0b101).
        *ste = 1 | (0b101 << 1) | context;
        publish(ste as u64, 8);
        return Ok(root);
    }

    // Como se recorren las tablas: cuantos bits de direccion, en que nivel se
    // empieza, y con que atributos las lee el propio SMMU.
    let vtcr = (64 - shape.bits as u64)
        // En que nivel se empieza: 2 es el de mas arriba, 1 el siguiente.
        | ((shape.levels as u64 - 2) << 6)
        | (1 << 8)      // lee las tablas cacheando
        | (1 << 10)
        | (3 << 12)     // y compartidas con los nucleos
        | (oas << 16);  // cuantos bits de direccion fisica maneja (P4)

    // Primero el resto de la entrada y despues la palabra que la hace valer: al
    // reves, el silicio podria mirarla a medio escribir.
    *ste.add(1) = 1 << 44; // que la compartibilidad la ponga quien pide
    *ste.add(2) = DOMAINS
        | (vtcr << 32)
        | (1 << 51)  // direcciones de 64 bits
        | (1 << 54)  // recorridos de tabla protegidos
        | (1 << 58); // y que anote lo que niegue: sin esto, negar seria mudo
    *ste.add(3) = root & 0x000F_FFFF_FFFF_FFF0;
    for i in 4..8 {
        *ste.add(i) = 0;
    }
    publish(ste as u64 + 8, 56);
    // Vale (bit 0) y traduce en etapa 2 (los tres bits de arriba en 0b110).
    *ste = 1 | (0b110 << 1);
    publish(ste as u64, 8);

    Ok(root)
}

/// El descriptor de contexto, que es donde la etapa 1 guarda lo que la otra lleva
/// en la entrada del aparato.
unsafe fn describe_context(cd: *mut u64, root: u64, oas: u64) {
    *cd.add(1) = root & 0x000F_FFFF_FFFF_FFF0;
    *cd.add(2) = 0;
    // Que quiere decir cada indice de atributos: el cero memoria comun, el uno
    // registros de un aparato. Los mismos que usa el CPU.
    *cd.add(3) = 0x04FF;
    publish(cd as u64, 64);
    *cd = (64 - 48)         // direcciones de 48 bits
        | (1 << 8)          // lee las tablas cacheando
        | (1 << 10)
        | (3 << 12)         // y compartidas con los nucleos
        | (1 << 30)         // la otra mitad del espacio no se usa
        | (1 << 31)         // vale
        | (oas << 32)       // cuantos bits de direccion fisica
        | (1 << 41)         // tablas de 64 bits
        | (1 << 45)         // lo que niegue, lo anota
        | (1 << 46)         // y lo aborta
        | (1 << 47)         // su numero no se comparte con los nucleos
        | (DOMAINS << 48);
    publish(cd as u64, 64);
}

// ---------------------------------------------------------------------------
// Las tablas de traduccion
// ---------------------------------------------------------------------------

/// Los dos bits de abajo en 0b11: apunta a otra tabla, o es una pagina en el
/// ultimo nivel.
const IS_TABLE: u64 = 0b11;
/// Access Flag: en cero, el primer acceso da fault en vez de andar.
const AF: u64 = 1 << 10;
/// Compartida con los nucleos.
const SHAREABLE: u64 = 0b11 << 8;
/// Lectura y escritura para el aparato.
const S2AP_RW: u64 = 0b11 << 6;
/// Memoria normal, cacheable de los dos lados.
const MEMATTR: u64 = 0b1111 << 2;
/// Registros de otro aparato: sin cachear y en orden. Es lo que hace falta para
/// que un aparato interrumpa escribiendo en el controlador de interrupciones.
const MEMATTR_DEVICE: u64 = 0b0001 << 2;

/// Lo mismo, como lo dice la etapa 1: lectura y escritura sin privilegio, que es
/// como piden los aparatos, y **de este aparato solo** — sin ese bit, la traduccion
/// vale para todos.
const S1_RW: u64 = 1 << 6 | 1 << 11;
/// Y que clase de memoria es, por indice: ver `describe_context`.
const S1_NORMAL: u64 = 0 << 2;
const S1_DEVICE: u64 = 1 << 2;

/// Mapea un rango en las tablas de un aparato, de a 4 KiB, o lo saca.
///
/// El rango viene en paginas enteras: lo exige `dma.allow`, porque el permiso no
/// se puede decir mas fino.
///
/// Si falla por la mitad, lo que se alcanzo a poner queda puesto: el que llama lo
/// saca pidiendo lo contrario.
unsafe fn map(
    u: &Unit,
    root: u64,
    start: u64,
    bytes: u64,
    allow: bool,
    attributes: u64,
) -> Result<(), &'static str> {
    let levels = u.shape.levels as usize;
    let last = (start + bytes - 1) & !0xFFF;
    let mut addr = start & !0xFFF;
    loop {
        // Por donde se bajo, para poder devolver las tablas que queden vacias.
        let mut path = [core::ptr::null_mut::<u64>(); 4];
        let mut table = root;
        let mut missing = false;
        // Los niveles de arriba son indices, y el ultimo es la hoja. El de la raiz
        // puede tener mas de 512 entradas, si son varias tablas pegadas.
        for level in (1..levels).rev() {
            let mask = if level == levels - 1 { u64::MAX } else { 0x1FF };
            let slot = (table as *mut u64).add(((addr >> (12 + 9 * level)) & mask) as usize);
            if *slot & 1 == 0 {
                if !allow {
                    missing = true;
                    break;
                }
                let next = take_page().ok_or("no table pages left")?;
                *slot = next | IS_TABLE;
                publish(slot as u64, 8);
            }
            path[level] = slot;
            table = *slot & 0x000F_FFFF_FFFF_F000;
        }
        // Al sacar, si no estaba no hay nada que hacer **en esta pagina**. Las
        // que siguen pueden estar: antes se cortaba aca.
        if !missing {
            let leaf = (table as *mut u64).add(((addr >> 12) & 0x1FF) as usize);
            // Identity map: el aparato ve las mismas direcciones que el agente
            // (D12), asi que no hay un segundo sistema de coordenadas al escribir
            // un driver.
            *leaf = if allow { addr | IS_TABLE | AF | SHAREABLE | attributes } else { 0 };
            publish(leaf as u64, 8);

            // Y las tablas que quedaron sin nada vuelven al pozo. Se mira al
            // terminar cada una, no con cada pagina.
            if !allow && (addr == last || (addr >> 12) & 0x1FF == 0x1FF) {
                for level in 1..levels {
                    let below = *path[level] & 0x000F_FFFF_FFFF_F000;
                    if (*(below as *const [u64; 512])).iter().any(|e| *e != 0) {
                        break;
                    }
                    *path[level] = 0;
                    publish(path[level] as u64, 8);
                    give_page(below);
                }
            }
        }

        if addr == last {
            break;
        }
        addr += 4096;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Encendido
// ---------------------------------------------------------------------------

/// Espera a que el silicio confirme que CR0 quedo como se pidio.
///
/// CR0 no se aplica al escribirlo: hay un registro aparte que dice que quedo
/// puesto de verdad. Un encendido que no ocurrio se ve igual que uno que si.
unsafe fn commit(u: &Unit, cr0: u32) -> Result<(), &'static str> {
    u.write32(CR0, cr0);
    let mut rounds = 0;
    // Los bits enteros, y no "que esten los que pedi": pidiendo apagar todo, eso
    // se cumple solo, y se le cambiaban las tablas a un SMMU todavia prendido.
    let mask = CR0_SMMUEN | CR0_EVENTQEN | CR0_CMDQEN;
    while u.read32(CR0ACK) & mask != cr0 & mask {
        rounds += 1;
        if rounds > 1_000_000 {
            return Err("the SMMU did not confirm its new state");
        }
        core::hint::spin_loop();
    }
    Ok(())
}

/// Enciende todos los SMMU de la maquina, con sus tablas de streams vacias (D8).
///
/// Vacias significa que **ningun aparato llega a ninguna parte**: sin descriptor de
/// nivel 1, el aparato no tiene entrada, y un pedido asi se aborta y **se anota en
/// la cola de eventos**. Es el punto de partida contra el que `dma.allow` significa
/// algo — y ademas se puede leer, que es P5 aplicado a lo que hacen los aparatos.
///
/// Todos o ninguno. Si uno no se puede, los aparatos que estan detras van sueltos, y
/// decir que nadie llega a la memoria seria mentira justo donde mas importa. Se
/// apagan los que se hayan prendido y se dice por que.
///
/// # Safety
///
/// Solo despues de `ExitBootServices`.
pub unsafe fn install(hw: &Iommu, streams: &[Route]) -> Result<(), &'static str> {
    let all = &mut *core::ptr::addr_of_mut!(UNITS);
    for (place, base) in all.iter_mut().zip(hw.units) {
        match start(*base, streams) {
            Ok(unit) => *place = Some(unit),
            Err(e) => {
                for on in all.iter_mut() {
                    if let Some(unit) = on.take() {
                        let _ = commit(&unit, 0);
                    }
                }
                return Err(e);
            }
        }
    }
    Ok(())
}

/// Enciende uno.
unsafe fn start(base: u64, streams: &[Route]) -> Result<Unit, &'static str> {
    let mut u = Unit {
        base,
        streams: 0,
        sid_bits: 0,
        commands: 0,
        events: 0,
        command_bits: 0,
        event_bits: 0,
        stage_1: false,
        shape: Shape::new(MAX_BITS),
    };

    // Antes de programarlo, preguntarle si puede hacer lo que se le va a pedir.
    // Suponerlo seria escribir registros que quiza no existen y creer que
    // anduvo (P4).
    let idr0 = u.read32(IDR0);
    u.stage_1 = match idr0 & 0b11 {
        0b00 => return Err("this SMMU translates in neither stage"),
        // El bit 0 es la etapa 2. Si esta, es la que se usa.
        bits => bits & 1 == 0,
    };
    if (idr0 >> 27) & 0b11 == 0 {
        return Err("this SMMU has no two-level stream table");
    }
    let idr1 = u.read32(IDR1);
    // El numero mas alto con el que le puede llegar alguien, en bits.
    let wanted = streams
        .iter()
        .filter(|r| r.target == base)
        .map(|r| u32::BITS - r.to.saturating_add(r.count - 1).leading_zeros())
        .max()
        .unwrap_or(BUS_BITS)
        .clamp(SPLIT + 1, MAX_SID_BITS);
    u.sid_bits = (idr1 & 0x3F).min(wanted);
    u.command_bits = QUEUE_BITS.min((idr1 >> 21) & 0x1F);
    u.event_bits = QUEUE_BITS.min((idr1 >> 16) & 0x1F);
    if u.sid_bits <= SPLIT || u.command_bits < 2 || u.event_bits < 2 {
        return Err("this SMMU is smaller than what the kernel knows how to build");
    }
    // Cuantos bits de direccion fisica maneja, y con eso la forma de las tablas.
    const WIDTHS: [u32; 8] = [32, 36, 40, 42, 44, 48, 52, 56];
    let width = WIDTHS[(u.read32(IDR5) & 0b111) as usize];
    u.shape = if u.stage_1 {
        // Aca la entrada siempre puede ser de 48 bits, maneje los que maneje la
        // salida: lo que no puede es pedir mas arriba de eso.
        Shape { bits: width.min(48), levels: 4, root_pages: 1 }
    } else {
        Shape::new(width.min(MAX_BITS))
    };

    // Un descriptor de 8 bytes por cada grupo de 64 aparatos, y una pagina para los
    // dos anillos.
    let size = 8usize << (u.sid_bits - SPLIT);
    u.streams = take_pages(size.div_ceil(4096)).ok_or("no pages left for the stream table")?;
    u.commands = take_page().ok_or("no pages left for the SMMU queues")?;
    u.events = u.commands + 2048;
    const _: () = assert!(16 * QUEUE_ENTRIES <= 2048 && 32 * QUEUE_ENTRIES <= 2048);

    // Apagado para configurarlo, y sin errores viejos colgando: el firmware
    // pudo haberlo usado para leer el disco.
    commit(&u, 0)?;
    u.write32(GERRORN, u.read32(GERROR));
    // Como lee el silicio las tablas y los anillos: cacheando y compartido con
    // los nucleos, que es lo que corresponde a memoria normal del kernel.
    u.write32(CR1, (3 << 10) | (1 << 8) | (1 << 6) | (3 << 4) | (1 << 2) | 1);
    // Que anote tambien al aparato que no tiene entrada. Es el caso de **todos**
    // al principio, y sin esto su DMA se niega sin dejar rastro.
    u.write32(CR2, 1 << 1);

    u.write64(STRTAB_BASE, u.streams);
    // En dos niveles (formato 1), partiendo el numero de aparato en `SPLIT`.
    u.write32(STRTAB_BASE_CFG, (1 << 16) | (SPLIT << 6) | u.sid_bits);

    u.write64(CMDQ_BASE, (u.commands & 0x000F_FFFF_FFFF_FFE0) | u.command_bits as u64);
    u.write32(CMDQ_PROD, 0);
    u.write32(CMDQ_CONS, 0);
    commit(&u, CR0_CMDQEN)?;

    // Recien ahora se le puede hablar. Que se olvide de toda configuracion y de
    // toda traduccion que tuviera de antes.
    push(&u, CMD_CFGI_STE_RANGE, 31)?;
    push(&u, CMD_TLBI_NSNH_ALL, 0)?;
    sync(&u)?;

    u.write64(EVENTQ_BASE, (u.events & 0x000F_FFFF_FFFF_FFE0) | u.event_bits as u64);
    u.write32(EVENTQ_PROD, 0);
    u.write32(EVENTQ_CONS, 0);
    commit(&u, CR0_CMDQEN | CR0_EVENTQEN)?;

    commit(&u, CR0_CMDQEN | CR0_EVENTQEN | CR0_SMMUEN)?;
    barrier();
    Ok(u)
}

/// Cual SMMU le toca a ese aparato, y con que numero lo ve.
fn seen_as(hw: &Hardware, device: u32) -> Result<(&'static Unit, u32), &'static str> {
    if units().next().is_none() {
        return Err("the SMMU is not on");
    }
    if hw.streams.is_empty() {
        // La maquina no dice nada. Lo unico que se puede suponer es que hay uno y
        // que no cambia los numeros; con varios, elegir seria adivinar.
        let mut all = units();
        return match (all.next(), all.next()) {
            (Some(u), None) => Ok((u, device)),
            _ => Err("the machine does not say which SMMU that device goes through"),
        };
    }
    // Uno que no pasa por ninguno llega a toda la memoria, y no hay permiso que darle
    // ni que sacarle. Contestar que si seria prometer que alguien lo hace cumplir.
    let (base, sid) =
        acpi::route(hw.streams, device).ok_or("no SMMU stands in front of that device")?;
    let unit = units().find(|u| u.base == base).ok_or("the SMMU of that device is not on")?;
    Ok((unit, sid))
}

/// Declara que un aparato puede —o ya no puede— tocar un rango de memoria.
///
/// # Safety
///
/// El rango tiene que estar mapeado. Lo que el aparato haga adentro es asunto
/// del agente (P2).
pub unsafe fn set_access(
    hw: &Hardware,
    device: u32,
    start: u64,
    bytes: u64,
    allow: bool,
) -> Result<(), &'static str> {
    if bytes == 0 {
        return Err("an empty range cannot be declared");
    }
    let (u, sid) = seen_as(hw, device)?;
    if start.checked_add(bytes).is_none_or(|end| end > 1 << u.shape.bits) {
        return Err("the device cannot reach addresses that high");
    }

    // Si lo que hay ahi son registros y no memoria, se llega de otra forma.
    let claim = kernel_core::claims::all().find(|c| c.start <= start && start < c.end());
    let registers = matches!(claim.map(|c| c.kind), Some(Kind::Mmio | Kind::Unreported));
    let attributes = match (u.stage_1, registers) {
        (false, false) => S2AP_RW | MEMATTR,
        (false, true) => S2AP_RW | MEMATTR_DEVICE,
        (true, false) => S1_RW | S1_NORMAL,
        (true, true) => S1_RW | S1_DEVICE,
    };

    let oas = (u.read32(IDR5) & 0b111).min(5) as u64;
    let root = tables_for(u, sid, oas)?;
    let mapped = map(u, root, start, bytes, allow, attributes);
    // Y que se olvide de lo que tenia cacheado: sin esto, el silicio se acuerda
    // de haber negado esa direccion y la sigue negando. Aunque haya fallado por la
    // mitad: lo que se alcanzo a cambiar, cambio.
    invalidate(u, sid)?;
    mapped
}

/// Cuantos accesos nego el silicio: la parte de P5 que le toca al hardware.
///
/// El SMMU no tiene un contador — anota cada negacion como un evento en un
/// anillo. Asi que contarlos es vaciarlo: si no se vaciara, se llenaria y las
/// negaciones siguientes se perderian, que es justo lo contrario de lo que
/// sirve. Cada evento son 32 bytes con la causa, el aparato y la direccion; por
/// ahora solo se cuentan.
pub fn faults() -> Option<u64> {
    units().next()?;
    for u in units() {
        // SAFETY: esta encendido, y el identity map cubre sus registros.
        unsafe {
            let mask = (1u32 << u.event_bits) - 1;
            let wrap = 1u32 << u.event_bits;
            let prod = u.read32(EVENTQ_PROD);
            let cons = u.read32(EVENTQ_CONS);
            if prod != cons {
                let n = if (prod & wrap) == (cons & wrap) {
                    (prod & mask).wrapping_sub(cons & mask)
                } else {
                    (1 << u.event_bits) - (cons & mask) + (prod & mask)
                };
                DENIED += n as u64;
                u.write32(EVENTQ_CONS, prod);
            }
        }
    }
    unsafe { Some(DENIED) }
}

/// Si la traduccion esta encendida **en todos**, segun el silicio y no segun
/// nosotros.
pub fn is_on() -> bool {
    units().next().is_some()
        // SAFETY: idem.
        && units().all(|u| unsafe { u.read32(CR0ACK) & CR0_SMMUEN != 0 })
}
