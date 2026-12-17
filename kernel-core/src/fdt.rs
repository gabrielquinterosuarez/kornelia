//! El device tree: la otra forma en que una maquina se describe (P4, D24).
//!
//! # Por que hacen falta las dos
//!
//! ACPI y device tree dicen lo mismo y no se parecen en nada. ACPI es lo que
//! traen los servidores —x86 siempre, ARM de servidor casi siempre— y son
//! tablas con firma y checksum, cada una con su formato. El device tree es lo
//! de ARM y RISC-V embebido: **un arbol**, con nodos que tienen propiedades y
//! nombres de texto.
//!
//! Sin esto, una placa que no trae ACPI es una maquina sobre la que el kernel
//! no sabe nada: ni cuantos nucleos hay, ni donde esta el controlador de
//! interrupciones, ni donde esta su propio cable. Arranca igual —la direccion
//! del UART se hereda horneada— pero queda ciega, girando en el serie y sin
//! poder reclamar un solo nucleo.
//!
//! # Como esta armado
//!
//! Tres bloques, y **todo en big-endian** aunque la maquina no lo sea: el
//! formato viene de PowerPC y se quedo asi.
//!
//! ```text
//!   encabezado -> donde empieza cada bloque y cuanto mide
//!   estructura -> una secuencia de fichas: "abre nodo", "propiedad", "cierra"
//!   cadenas    -> los nombres de las propiedades, uno atras de otro
//! ```
//!
//! Una propiedad no lleva su nombre: lleva un desplazamiento al bloque de
//! cadenas. Asi el mismo nombre —`compatible` aparece en cada nodo— se guarda
//! una sola vez.
//!
//! # Lo que hay que leer del arbol y no suponer
//!
//! Cuanto mide una direccion **lo dice el nodo padre**, en `#address-cells`, y
//! cuanto mide un tamano en `#size-cells`. Un `reg` es una lista de pares
//! (direccion, tamano) medidos en esas unidades. Dar por sentado que son dos
//! celdas de 32 bits cada una anda en QEMU y falla en la mitad de las placas
//! reales, que es exactamente la clase de suposicion que P4 viene a sacar.

use crate::acpi::{self, Cpu, Hardware, Interrupts, Iommu, Its, Pcie, Psci, Route, Serial, Span};

/// Lo primero que tiene todo device tree. Si no esta, no es uno.
const MAGIC: u32 = 0xd00d_feed;

// Las fichas del bloque de estructura.
const BEGIN_NODE: u32 = 1;
const END_NODE: u32 = 2;
const PROP: u32 = 3;
const NOP: u32 = 4;
const END: u32 = 9;

/// Cuantos apodos de nodo se recuerdan, y cuantos puertos serie: hace falta
/// tenerlos a todos para poder elegir el que el arbol dice que es la consola.
const MAX_ALIASES: usize = 32;
const MAX_SERIALS: usize = 16;
const MAX_ITS: usize = 8;

/// Hasta cuantos nodos de profundidad se recorre.
///
/// El arbol de una maquina real tiene cuatro o cinco niveles. El tope existe
/// para que un blob corrupto no haga un recorrido infinito, no porque haga
/// falta el espacio.
const MAX_DEPTH: usize = 24;

const MAX_CPUS: usize = 1024;
static mut CPUS: [Cpu; MAX_CPUS] = [Cpu { id: 0, uid: 0, enabled: false }; MAX_CPUS];

/// Cuantos nombres de nodo se recuerdan para informarlos.
///
/// Es el equivalente de las firmas de ACPI: que exista en la maquina algo que
/// este kernel todavia no sabe leer es mas util que callarlo (P4).
const MAX_NAMES: usize = 64;
static mut NAMES: [[u8; 4]; MAX_NAMES] = [[0; 4]; MAX_NAMES];

/// Un numero de 32 bits en big-endian.
///
/// # Safety
///
/// `at` tiene que estar adentro del blob.
unsafe fn be32(at: u64) -> u32 {
    u32::from_be_bytes([
        core::ptr::read_volatile(at as *const u8),
        core::ptr::read_volatile((at + 1) as *const u8),
        core::ptr::read_volatile((at + 2) as *const u8),
        core::ptr::read_volatile((at + 3) as *const u8),
    ])
}

/// Un valor de `cells` celdas de 32 bits, que es como el arbol guarda las
/// direcciones y los tamanos.
unsafe fn cells_at(at: u64, cells: u32) -> u64 {
    let mut v = 0u64;
    for i in 0..cells.min(2) {
        v = (v << 32) | be32(at + (i as u64) * 4) as u64;
    }
    v
}

/// Compara el contenido de una propiedad con un texto.
///
/// `compatible` puede traer **varias** cadenas pegadas, cada una terminada en
/// cero: una placa dice "soy esto, y tambien soy compatible con esto otro". Se
/// las mira todas, porque quedarse con la primera es como no mirar.
unsafe fn matches(at: u64, len: u32, want: &str) -> bool {
    let mut i = 0u32;
    while i < len {
        let mut k = 0u32;
        while i + k < len && k < want.len() as u32 {
            if core::ptr::read_volatile((at + (i + k) as u64) as *const u8) != want.as_bytes()[k as usize] {
                break;
            }
            k += 1;
        }
        // Coincide entera y termina donde tiene que terminar.
        if k == want.len() as u32
            && (i + k == len
                || core::ptr::read_volatile((at + (i + k) as u64) as *const u8) == 0)
        {
            return true;
        }
        // Al final de esta cadena, y a la siguiente.
        while i < len && core::ptr::read_volatile((at + i as u64) as *const u8) != 0 {
            i += 1;
        }
        i += 1;
    }
    false
}

/// Si el nombre de la propiedad, que vive en el bloque de cadenas, es ese.
unsafe fn named(strings: u64, off: u32, want: &str) -> bool {
    for (k, b) in want.as_bytes().iter().enumerate() {
        if core::ptr::read_volatile((strings + off as u64 + k as u64) as *const u8) != *b {
            return false;
        }
    }
    core::ptr::read_volatile((strings + off as u64 + want.len() as u64) as *const u8) == 0
}

/// Lo que se sabe del nodo que se esta recorriendo.
#[derive(Clone, Copy)]
struct Node {
    /// Cuantas celdas mide una direccion adentro de este nodo, y cuantas un
    /// tamano. Se heredan del padre si el nodo no las redefine.
    address_cells: u32,
    size_cells: u32,
    /// El `reg` de este nodo, si lo tiene: donde estan sus bytes y cuantos.
    reg: Option<(u64, u32)>,
    /// Las clases con las que se identifica, sin interpretar todavia.
    compatible: Option<(u64, u32)>,
    /// Su `interrupts`, si lo tiene.
    interrupts: Option<(u64, u32)>,
    /// Como se ve desde afuera lo que hay adentro de este nodo. Ausente quiere
    /// decir que no se ve.
    ranges: Option<(u64, u32)>,
    /// El arbol lo describe y a la vez dice que no esta para usar.
    disabled: bool,
    /// El rango de interrupciones de un frame de MSI, si el arbol lo dice.
    msi_base: u32,
    msi_count: u32,
    /// Con que numero lo nombran los demas nodos.
    phandle: u32,
    /// Cuantos tramos de redistribuidores trae un GICv3.
    redistributors: u32,
    /// En un bus PCI, con que numero llega cada aparato al IOMMU y a quien recibe
    /// las interrupciones. Son tramos: del primero, a que nodo, a cual, cuantos.
    iommu_map: (u64, u32),
    msi_map: (u64, u32),
    /// Su nombre, para poder buscarlo por ruta.
    name: (u64, u32),
    /// Si el nodo se llama como uno que nos interesa por el nombre y no por la
    /// clase — `cpu@1`, `psci`.
    kind: Kind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Other,
    Cpu,
    Psci,
    Chosen,
    Aliases,
}

impl Node {
    const fn blank() -> Self {
        Self {
            address_cells: 2,
            size_cells: 1,
            reg: None,
            compatible: None,
            interrupts: None,
            ranges: None,
            disabled: false,
            msi_base: 0,
            msi_count: 0,
            phandle: 0,
            redistributors: 1,
            iommu_map: (0, 0),
            msi_map: (0, 0),
            name: (0, 0),
            kind: Kind::Other,
        }
    }
}

/// Lleva una direccion de adentro de un bus a como la ve el CPU.
///
/// **No son la misma.** Cada bus puede ver el mundo corrido, y su nodo dice como
/// en `ranges`: vacio es "igual", con contenido es una lista de tramos, y sin la
/// propiedad es que desde afuera no se llega. En una Raspberry Pi el puerto serie
/// figura en una direccion que para el CPU es memoria comun.
///
/// `above` son los nodos desde la raiz hasta el bus donde esta el aparato.
unsafe fn seen_by_cpu(above: &[Node], mut at: u64) -> Option<u64> {
    // La raiz es lo que ve el CPU, y ahi se termina. Esta en el uno: el cero es
    // lo que hay antes de abrirla.
    for level in (2..above.len()).rev() {
        let bus = &above[level];
        let outer = &above[level - 1];
        let (list, len) = bus.ranges?;
        if len == 0 {
            continue;
        }
        let (child, parent, size) = (bus.address_cells, outer.address_cells, bus.size_cells);
        let entry = (child + parent + size) as u64 * 4;
        if entry == 0 {
            return None;
        }
        let moved = (0..len as u64 / entry).find_map(|i| {
            let e = list + i * entry;
            // Con mas de dos celdas la direccion lleva adelante otras cosas —en
            // PCI, de que espacio es—; las dos de abajo son el numero.
            let low = |at: u64, cells: u32| {
                cells_at(at + cells.saturating_sub(2) as u64 * 4, cells.min(2))
            };
            let from = low(e, child);
            let to = low(e + child as u64 * 4, parent);
            let bytes = low(e + (child + parent) as u64 * 4, size);
            at.checked_sub(from).filter(|d| *d < bytes).map(|d| to + d)
        });
        at = moved?;
    }
    Some(at)
}

/// Recorre el arbol y arma lo mismo que arma `acpi::read`.
///
/// Devuelve el `Hardware` a medio llenar si el blob esta cortado: lo que se
/// pudo leer vale, y lo que no aparece como ausente en vez de como cero.
///
/// # Safety
///
/// `blob` tiene que apuntar a un device tree aplanado, y su memoria estar
/// mapeada.
pub unsafe fn read(blob: u64) -> Hardware {
    let mut hw = Hardware::blank();
    if blob == 0 || be32(blob) != MAGIC {
        return hw;
    }

    let struct_at = blob + be32(blob + 8) as u64;
    let strings_at = blob + be32(blob + 12) as u64;
    let struct_len = be32(blob + 36) as u64;

    // La raiz define las unidades por omision. Dos celdas es lo habitual, pero
    // se lee del arbol apenas aparezca.
    let mut stack = [Node::blank(); MAX_DEPTH];
    let mut depth = 0usize;

    let mut n_cpus = 0usize;
    let mut n_names = 0usize;
    let mut seen = Seen::new();
    crate::acpi::forget_dropped();

    let mut at = struct_at;
    let end = struct_at + struct_len;

    while at + 4 <= end {
        let token = be32(at);
        at += 4;

        match token {
            NOP => {}
            END => break,

            BEGIN_NODE => {
                // El nombre, terminado en cero y rellenado hasta multiplo de 4.
                let name_at = at;
                let mut len = 0u64;
                while at + len < end
                    && core::ptr::read_volatile((name_at + len) as *const u8) != 0
                {
                    len += 1;
                }
                at += (len + 4) & !3;

                if depth + 1 >= MAX_DEPTH {
                    // Lo leido hasta aca vale: se corta el recorrido, no se tira.
                    break;
                }
                // Las unidades arrancan como las del padre. El formato manda dos
                // y una si el nodo no dice nada; heredar es lo que hace Linux, y
                // hay arboles que cuentan con eso.
                let parent = stack[depth];
                depth += 1;
                stack[depth] = Node {
                    address_cells: parent.address_cells,
                    size_cells: parent.size_cells,
                    // Lo que cuelga de algo apagado esta apagado.
                    disabled: parent.disabled,
                    name: (name_at, len as u32),
                    kind: name_kind(name_at, len),
                    ..Node::blank()
                };

                if n_names < MAX_NAMES && len > 0 {
                    let mut short = [0u8; 4];
                    for (k, s) in short.iter_mut().enumerate() {
                        if (k as u64) < len {
                            *s = core::ptr::read_volatile((name_at + k as u64) as *const u8);
                        }
                    }
                    (&mut *core::ptr::addr_of_mut!(NAMES))[n_names] = short;
                    n_names += 1;
                }
            }

            END_NODE => {
                if depth == 0 {
                    break;
                }
                // Al cerrar es cuando el nodo esta completo: recien aca se sabe
                // que tiene `compatible` **y** `reg`, que pueden venir en
                // cualquier orden.
                let node = stack[depth];
                if !node.disabled {
                    interpret(&node, &stack[..depth], &mut hw, &mut n_cpus, &mut seen);
                }
                depth -= 1;
            }

            PROP => {
                if at + 8 > end {
                    break;
                }
                let len = be32(at);
                let name_off = be32(at + 4);
                let value = at + 8;
                at = value + ((len as u64 + 3) & !3);

                let node = &mut stack[depth];
                if node.kind == Kind::Aliases {
                    if seen.n_aliases < MAX_ALIASES {
                        seen.aliases[seen.n_aliases] = (strings_at + name_off as u64, value, len);
                        seen.n_aliases += 1;
                    }
                } else if node.kind == Kind::Chosen && named(strings_at, name_off, "stdout-path") {
                    seen.console = (value, len);
                } else if named(strings_at, name_off, "ranges") {
                    node.ranges = Some((value, len));
                } else if named(strings_at, name_off, "status") {
                    node.disabled |= !matches(value, len, "okay") && !matches(value, len, "ok");
                } else if named(strings_at, name_off, "arm,msi-base-spi") && len >= 4 {
                    node.msi_base = be32(value);
                } else if named(strings_at, name_off, "arm,msi-num-spis") && len >= 4 {
                    node.msi_count = be32(value);
                } else if named(strings_at, name_off, "phandle") && len >= 4 {
                    node.phandle = be32(value);
                } else if named(strings_at, name_off, "#redistributor-regions") && len >= 4 {
                    node.redistributors = be32(value);
                } else if named(strings_at, name_off, "iommu-map") {
                    node.iommu_map = (value, len);
                } else if named(strings_at, name_off, "msi-map") {
                    node.msi_map = (value, len);
                } else if named(strings_at, name_off, "#address-cells") && len >= 4 {
                    node.address_cells = be32(value);
                } else if named(strings_at, name_off, "#size-cells") && len >= 4 {
                    node.size_cells = be32(value);
                } else if named(strings_at, name_off, "reg") {
                    node.reg = Some((value, len));
                } else if named(strings_at, name_off, "compatible") {
                    node.compatible = Some((value, len));
                } else if named(strings_at, name_off, "interrupts") {
                    node.interrupts = Some((value, len));
                } else if named(strings_at, name_off, "method") && node.kind == Kind::Psci {
                    // `hvc` o `smc`: con cual se le habla al nivel de abajo.
                    hw.psci = Some(Psci { use_hvc: matches(value, len, "hvc") });
                }
            }

            _ => break,
        }
    }

    hw.cpus = core::slice::from_raw_parts(core::ptr::addr_of!(CPUS) as *const Cpu, n_cpus);
    hw.signatures =
        core::slice::from_raw_parts(core::ptr::addr_of!(NAMES) as *const [u8; 4], n_names);
    hw.serial = seen.the_console();
    let smmus = &seen.smmus[..seen.n_smmus];
    hw.iommu = Iommu::from_units("smmuv3", 0, smmus.iter().map(|(_, base)| *base));
    // Recien ahora: un tramo nombra a su destino, que puede venir despues.
    hw.streams = acpi::keep_streams(routes(seen.iommu_map, smmus));
    hw.senders = acpi::keep_senders(routes(seen.msi_map, &seen.its[..seen.n_its]));
    hw.its = acpi::keep_its(
        seen.its[..seen.n_its].iter().map(|(_, base)| Its { id: *base, base: *base }),
    );
    hw
}

/// Los tramos de una de esas listas, cambiando el nombre del destino por su
/// direccion. Los que apuntan a un aparato que no se conoce se saltean.
unsafe fn routes(list: (u64, u32), known: &[(u32, u64)]) -> impl Iterator<Item = Route> + '_ {
    let (at, len) = list;
    (0..len as u64 / 16).filter_map(move |i| {
        let e = at + i * 16;
        let target = known.iter().find(|(name, _)| *name == be32(e + 4))?.1;
        Some(Route { first: be32(e), count: be32(e + 12), target, to: be32(e + 8) })
    })
}

/// Lo que hay que haber visto entero para poder decidir.
struct Seen {
    /// Cada puerto serie, con el nombre de su nodo.
    serials: [(Option<Serial>, (u64, u32)); MAX_SERIALS],
    n_serials: usize,
    /// Con que numero los nombra el arbol, y donde estan.
    smmus: [(u32, u64); crate::acpi::MAX_IOMMUS],
    n_smmus: usize,
    its: [(u32, u64); MAX_ITS],
    n_its: usize,
    /// Las dos listas del bus PCI que se maneja.
    iommu_map: (u64, u32),
    msi_map: (u64, u32),
    /// Nombre del apodo, y la ruta que abrevia.
    aliases: [(u64, u64, u32); MAX_ALIASES],
    n_aliases: usize,
    /// `stdout-path`: cual es la consola, segun el arbol.
    console: (u64, u32),
}

impl Seen {
    const fn new() -> Self {
        Self {
            serials: [(None, (0, 0)); MAX_SERIALS],
            n_serials: 0,
            smmus: [(0, 0); crate::acpi::MAX_IOMMUS],
            n_smmus: 0,
            its: [(0, 0); MAX_ITS],
            n_its: 0,
            iommu_map: (0, 0),
            msi_map: (0, 0),
            aliases: [(0, 0, 0); MAX_ALIASES],
            n_aliases: 0,
            console: (0, 0),
        }
    }

    /// El puerto serie que el arbol dice que es la consola, o el primero si no
    /// dice nada. Antes era el ultimo que apareciera, aunque estuviera apagado.
    unsafe fn the_console(&self) -> Option<Serial> {
        let all = &self.serials[..self.n_serials];
        self.named_console()
            .and_then(|want| all.iter().find(|(_, name)| same(*name, want)))
            .or(all.first())
            .and_then(|(s, _)| *s)
    }

    /// El nombre del nodo de la consola. `stdout-path` es una ruta o un apodo, y
    /// puede traer atras de un `:` a que velocidad va.
    unsafe fn named_console(&self) -> Option<(u64, u32)> {
        let (at, len) = self.console;
        if len == 0 {
            return None;
        }
        let path = until(at, len, b":\0");
        if byte(path, 0) == b'/' {
            return Some(last_component(path));
        }
        self.aliases[..self.n_aliases]
            .iter()
            .find(|(name, _, _)| same(until(*name, 64, b"\0"), path))
            .map(|(_, at, len)| last_component(until(*at, *len, b"\0")))
    }
}

unsafe fn byte((at, _): (u64, u32), i: u32) -> u8 {
    core::ptr::read_volatile((at + i as u64) as *const u8)
}

/// El pedazo de un texto hasta el primero de esos bytes.
unsafe fn until(at: u64, len: u32, stop: &[u8]) -> (u64, u32) {
    let n = (0..len).find(|i| stop.contains(&byte((at, len), *i))).unwrap_or(len);
    (at, n)
}

unsafe fn last_component(path: (u64, u32)) -> (u64, u32) {
    let start = (0..path.1).rev().find(|i| byte(path, *i) == b'/').map_or(0, |i| i + 1);
    (path.0 + start as u64, path.1 - start)
}

unsafe fn same(a: (u64, u32), b: (u64, u32)) -> bool {
    a.1 == b.1 && (0..a.1).all(|i| byte(a, i) == byte(b, i))
}

/// Los nodos que se reconocen por el nombre y no por la clase.
unsafe fn name_kind(at: u64, len: u64) -> Kind {
    let starts = |want: &str| -> bool {
        if len < want.len() as u64 {
            return false;
        }
        for (k, b) in want.as_bytes().iter().enumerate() {
            if core::ptr::read_volatile((at + k as u64) as *const u8) != *b {
                return false;
            }
        }
        true
    };
    // `cpu@0`, `cpu@1`... pero no `cpus`, que es el nodo que los agrupa.
    if starts("cpu@") {
        Kind::Cpu
    } else if starts("psci") {
        Kind::Psci
    } else if len == 6 && starts("chosen") {
        Kind::Chosen
    } else if len == 7 && starts("aliases") {
        Kind::Aliases
    } else {
        Kind::Other
    }
}

/// Traduce un nodo ya completo a lo que el kernel entiende.
unsafe fn interpret(
    node: &Node,
    above: &[Node],
    hw: &mut Hardware,
    n_cpus: &mut usize,
    seen: &mut Seen,
) {
    let parent = &above[above.len() - 1];
    // Un nucleo. Su `reg` es el numero con el que la maquina lo nombra, que en
    // aarch64 es el MPIDR — lo mismo que hace falta para arrancarlo con PSCI.
    if node.kind == Kind::Cpu {
        if let Some((at, len)) = node.reg {
            if len >= 4 && *n_cpus >= MAX_CPUS {
                crate::acpi::note_dropped(crate::acpi::Kind::Cpu);
            } else if len >= 4 {
                let id = cells_at(at, parent.address_cells);
                (&mut *core::ptr::addr_of_mut!(CPUS))[*n_cpus] =
                    Cpu { id, uid: *n_cpus as u32, enabled: true };
                *n_cpus += 1;
            }
        }
        return;
    }

    let Some((c_at, c_len)) = node.compatible else { return };

    // El controlador de interrupciones. Las dos versiones que hay dicen su
    // nombre distinto, y la version importa: el codigo que lo programa no es
    // el mismo.
    for (want, version) in [("arm,gic-v3", 3u32), ("arm,cortex-a15-gic", 2), ("arm,gic-400", 2)] {
        if matches(c_at, c_len, want) {
            if let Some((at, len)) = node.reg {
                let cells = parent.address_cells + parent.size_cells;
                let Some(address) = seen_by_cpu(above, cells_at(at, parent.address_cells)) else {
                    return;
                };
                // El segundo rango: en GICv2 es la interfaz de CPU. En GICv3 es
                // **otra cosa**, el redistribuidor, y hablarle como si fuera la
                // interfaz dejaba al kernel dormido para siempre.
                let second = if version == 2 && len >= cells * 8 {
                    seen_by_cpu(above, cells_at(at + (cells as u64) * 4, parent.address_cells))
                        .unwrap_or(0)
                } else {
                    0
                };
                let each = cells as u64 * 4;
                let regions = if version == 3 { node.redistributors as u64 } else { 0 };
                let regions = (1..=regions).take_while(|i| (i + 1) * each <= len as u64);
                let redistributors = acpi::keep_spans(regions.filter_map(|i| {
                    let e = at + i * each;
                    Some(Span {
                        base: seen_by_cpu(above, cells_at(e, parent.address_cells))?,
                        bytes: cells_at(e + parent.address_cells as u64 * 4, parent.size_cells),
                    })
                }));
                hw.interrupts = Some(Interrupts {
                    kind: "gic",
                    address,
                    version,
                    cpu_interface: second,
                    redistributors,
                });
            }
            return;
        }
    }

    // Lo mismo en un GICv3: el aparato que convierte la escritura en interrupcion.
    if matches(c_at, c_len, "arm,gic-v3-its") {
        if let Some((at, _)) = node.reg {
            let base = seen_by_cpu(above, cells_at(at, parent.address_cells));
            match base {
                Some(base) if seen.n_its < MAX_ITS => {
                    seen.its[seen.n_its] = (node.phandle, base);
                    seen.n_its += 1;
                }
                Some(_) => acpi::note_dropped(acpi::Kind::Its),
                None => {}
            }
        }
        return;
    }

    // Por donde un aparato interrumpe escribiendo en memoria.
    if matches(c_at, c_len, "arm,gic-v2m-frame") {
        if let Some((at, _)) = node.reg {
            if let Some(base) = seen_by_cpu(above, cells_at(at, parent.address_cells)) {
                hw.msi = Some(crate::acpi::MsiFrame {
                    base,
                    spi_base: node.msi_base,
                    spi_count: node.msi_count,
                });
            }
        }
        return;
    }

    // El puerto serie. Con esto el kernel deja de creerle a la direccion
    // horneada tambien en una placa sin ACPI (deuda 2).
    if matches(c_at, c_len, "arm,pl011") {
        if let Some((at, _)) = node.reg {
            let address = seen_by_cpu(above, cells_at(at, parent.address_cells));
            if let Some(address) = address.filter(|_| seen.n_serials < MAX_SERIALS) {
                let serial = Serial {
                    address,
                    gsi: node.interrupts.map(|(i, l)| spi_of(i, l)).unwrap_or(0),
                    pl011: true,
                };
                seen.serials[seen.n_serials] = (Some(serial), node.name);
                seen.n_serials += 1;
            }
        }
        return;
    }

    // Donde se configura PCIe. El `reg` del nodo es la ventana ECAM.
    if matches(c_at, c_len, "pci-host-ecam-generic") {
        if let Some((at, _)) = node.reg {
            if hw.pcie.is_some() {
                crate::acpi::note_dropped(crate::acpi::Kind::PcieSegment);
                return;
            }
            let Some(base) = seen_by_cpu(above, cells_at(at, parent.address_cells)) else {
                return;
            };
            seen.iommu_map = node.iommu_map;
            seen.msi_map = node.msi_map;
            let size = cells_at(at + (parent.address_cells as u64) * 4, parent.size_cells);
            // Cada bus ocupa 1 MiB de espacio de configuracion. La cuenta va en
            // 64 bits hasta el final: 256 buses no entran en el byte donde se
            // guarda el ultimo, y recortarlo antes de restarle uno daba cero —
            // o sea "un solo bus" justo en la maquina que tiene todos.
            let buses = (size >> 20).clamp(1, 256);
            hw.pcie = Some(Pcie {
                base,
                segment: 0,
                bus_start: 0,
                bus_end: (buses - 1) as u8,
            });
        }
        return;
    }

    // El IOMMU (D8).
    if matches(c_at, c_len, "arm,smmu-v3") {
        if let Some((at, _)) = node.reg {
            if let Some(base) = seen_by_cpu(above, cells_at(at, parent.address_cells)) {
                if seen.n_smmus < seen.smmus.len() {
                    seen.smmus[seen.n_smmus] = (node.phandle, base);
                    seen.n_smmus += 1;
                } else {
                    crate::acpi::note_dropped(crate::acpi::Kind::Iommu);
                }
            }
        }
    }
}

/// El numero global de una interrupcion declarada en el arbol.
///
/// Vienen de a tres celdas: si es privada del nucleo o compartida, el numero, y
/// como se dispara. Un numero compartido (SPI) arranca en 32 — los 32 de abajo
/// se los reserva la arquitectura para las privadas de cada nucleo, y el arbol
/// los cuenta desde cero.
unsafe fn spi_of(at: u64, len: u32) -> u32 {
    if len < 12 {
        return 0;
    }
    let is_spi = be32(at) == 0;
    let number = be32(at + 4);
    if is_spi {
        number + 32
    } else {
        number + 16
    }
}
