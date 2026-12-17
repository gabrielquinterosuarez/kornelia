//! Las tablas de ACPI: nucleos, controlador de interrupciones y PCIe.
//!
//! El mapa de memoria dice que RAM hay, pero no cuantos nucleos tiene la
//! maquina, ni donde esta el controlador de interrupciones, ni donde se
//! configuran los dispositivos PCIe. Eso vive aca.
//!
//! # Por que va en `kernel-core`
//!
//! ACPI es un formato de la maquina, no del entorno de arranque ni de la
//! arquitectura (D24). Quien *encuentra* el RSDP depende de como se arranco;
//! recorrer las tablas es identico en x86_64 y en aarch64 — lo que cambia es lo
//! que hay adentro: un x86 describe APICs y un ARM describe GICs, y las dos
//! cosas se normalizan al mismo vocabulario.
//!
//! # Como esta armado
//!
//! El RSDP apunta al XSDT, que es una tabla con una lista de punteros a las
//! demas. Cada tabla arranca con el mismo encabezado de 36 bytes, cuyos
//! primeros cuatro son una firma de texto: `APIC` es la MADT, que trae los
//! nucleos, y `MCFG` trae PCIe.
//!
//! Todas llevan un checksum sobre su largo entero, y se verifica siempre: un
//! puntero que casualmente empiece con la firma correcta es mas facil de lo que
//! parece cuando se recorre memoria cruda.

use crate::tables::Acpi as Rsdp;

/// Cuantos nucleos se pueden anotar. Las tablas listan tambien los lugares vacios,
/// asi que hacen falta bastantes mas que los nucleos que hay.
const MAX_CPUS: usize = 1024;
/// Cuantas firmas de tabla se recuerdan para informarlas.
const MAX_SIGNATURES: usize = 64;

/// Un nucleo, tal como lo describe la maquina.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub struct Cpu {
    /// El numero con el que la maquina lo nombra: APIC ID en x86_64, MPIDR en
    /// aarch64. Es lo que va a hacer falta para arrancarlo con `core.claim`.
    pub id: u64,
    /// El identificador que usa ACPI, que puede no ser el mismo.
    pub uid: u32,
    /// Si la maquina dice que se puede usar. Un nucleo deshabilitado esta
    /// fisicamente presente pero el firmware no lo ofrece.
    pub enabled: bool,
}

/// Donde esta el controlador de interrupciones.
#[derive(Clone, Copy)]
pub struct Interrupts {
    /// `apic` en x86_64, `gic` en aarch64. Se informa como texto porque el
    /// protocolo no lleva nombres de arquitectura horneados (D3).
    pub kind: &'static str,
    /// Direccion fisica de sus registros.
    pub address: u64,
    /// Version, cuando la maquina la informa. Cero si no.
    pub version: u32,
    /// En aarch64, la parte del GIC que mira cada nucleo. Cero en x86_64, y en un
    /// GICv3: ahi esa parte son registros del procesador y no memoria.
    pub cpu_interface: u64,
    /// En un GICv3, donde estan los **redistribuidores**: la parte del controlador
    /// que hay una por nucleo. Son tramos, cada uno con varios adentro.
    pub redistributors: &'static [Span],
}

/// Un tramo de memoria, como lo dice la tabla.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub struct Span {
    pub base: u64,
    pub bytes: u64,
}

/// Un ITS: el aparato de un GICv3 que recibe la escritura de un dispositivo y la
/// convierte en interrupcion.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub struct Its {
    /// Con que numero lo nombra la tabla que dice quien le habla.
    pub id: u64,
    pub base: u64,
}

/// Con que numero llega un aparato del bus a otro lado de la maquina.
///
/// El bus nombra a un aparato con bus, dispositivo y funcion; el IOMMU y el que
/// recibe las interrupciones lo ven llegar con **otro** numero, y cual es lo dice
/// la maquina por tramos. En la maquina de prueba coinciden, que es justo lo que
/// hace facil olvidarse.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub struct Route {
    /// El primer numero del bus que cubre este tramo, y cuantos.
    pub first: u32,
    pub count: u32,
    /// A quien le llega: la direccion de un SMMU, o el numero de un ITS.
    pub target: u64,
    /// Con que numero llega el primero.
    pub to: u32,
}

/// A quien le llega ese aparato, y con que numero.
pub fn route(routes: &[Route], device: u32) -> Option<(u64, u32)> {
    routes
        .iter()
        .find(|r| device.checked_sub(r.first).is_some_and(|d| d < r.count))
        .map(|r| (r.target, r.to.wrapping_add(device - r.first)))
}

const MAX_SPANS: usize = 256;
const MAX_ITS: usize = 16;
const MAX_ROUTES: usize = 64;
static mut SPANS: [Span; MAX_SPANS] = [Span { base: 0, bytes: 0 }; MAX_SPANS];
static mut ITS: [Its; MAX_ITS] = [Its { id: 0, base: 0 }; MAX_ITS];
const NO_ROUTE: Route = Route { first: 0, count: 0, target: 0, to: 0 };
static mut STREAMS: [Route; MAX_ROUTES] = [NO_ROUTE; MAX_ROUTES];
static mut SENDERS: [Route; MAX_ROUTES] = [NO_ROUTE; MAX_ROUTES];

/// Guarda una lista en su estatico y la devuelve prestada.
///
/// # Safety
///
/// Pisa lo que habia. Solo mientras se lee la descripcion de la maquina.
unsafe fn keep<T: Copy, const N: usize>(
    place: *mut [T; N],
    what: Kind,
    found: impl Iterator<Item = T>,
) -> &'static [T] {
    let mut n = 0;
    for x in found {
        if n < N {
            (*place)[n] = x;
            n += 1;
        } else {
            note_dropped(what);
        }
    }
    core::slice::from_raw_parts(place as *const T, n)
}

pub unsafe fn keep_spans(found: impl Iterator<Item = Span>) -> &'static [Span] {
    keep(core::ptr::addr_of_mut!(SPANS), Kind::Redistributor, found)
}
pub unsafe fn keep_its(found: impl Iterator<Item = Its>) -> &'static [Its] {
    keep(core::ptr::addr_of_mut!(ITS), Kind::Its, found)
}
pub unsafe fn keep_streams(found: impl Iterator<Item = Route>) -> &'static [Route] {
    keep(core::ptr::addr_of_mut!(STREAMS), Kind::Route, found)
}
pub unsafe fn keep_senders(found: impl Iterator<Item = Route>) -> &'static [Route] {
    keep(core::ptr::addr_of_mut!(SENDERS), Kind::Route, found)
}

/// Como se le pide al firmware que arranque un nucleo, en aarch64.
///
/// PSCI es la interfaz estandar de ARM para eso, y se invoca con una
/// instruccion de llamada al nivel de abajo. **Cual de las dos es depende de la
/// maquina**, y la maquina lo dice en la FADT: no se adivina (P4).
#[derive(Clone, Copy)]
pub struct Psci {
    /// `true` para `hvc` (hay un hipervisor abajo), `false` para `smc`.
    pub use_hvc: bool,
}

/// El controlador de interrupciones de dispositivos en x86_64.
///
/// El APIC local atiende a **un** nucleo; este otro es el que recibe las
/// interrupciones de los aparatos y decide a que nucleo mandarlas.
#[derive(Clone, Copy)]
pub struct IoApic {
    pub address: u64,
    /// El primer numero de interrupcion global que atiende.
    pub gsi_base: u32,
}

/// Una interrupcion vieja de PC que en esta maquina esta en otro numero.
///
/// Los numeros de interrupcion de la PC original (el teclado en la 1, el serie
/// en la 4) sobreviven como nombres, pero la maquina puede haberlos movido. La
/// tabla dice adonde.
#[derive(Clone, Copy)]
pub struct Override {
    /// El numero viejo.
    pub source: u8,
    /// El numero de verdad.
    pub gsi: u32,
}

/// Donde esta el puerto serie y por que interrupcion avisa.
///
/// Sale de la tabla SPCR, que no todas las maquinas traen. Cuando esta, es la
/// maquina diciendo donde tiene la consola en vez de que nosotros lo supongamos
/// (P4).
#[derive(Clone, Copy)]
pub struct Serial {
    pub address: u64,
    /// El numero de interrupcion, o cero si la tabla no lo informa.
    pub gsi: u32,
    /// Si es de los que el kernel sabe manejar por memoria: un PL011, o el
    /// subconjunto que ARM define para servidores. Hablarle a otro aparato como si
    /// fuera uno es quedarse sin cordon.
    pub pl011: bool,
}

/// Donde se configura PCIe.
///
/// El espacio de configuracion esta mapeado en memoria: escribirle a la
/// direccion correcta dentro de este rango es como se lee y programa cualquier
/// dispositivo del bus, incluidos sus BARs.
#[derive(Clone, Copy)]
pub struct Pcie {
    /// Donde esta el bus `bus_start`. Cada uno ocupa un MiB.
    pub base: u64,
    pub segment: u16,
    pub bus_start: u8,
    pub bus_end: u8,
}

/// Donde esta el IOMMU, y de que clase es.
///
/// El IOMMU es lo que decide **que memoria puede tocar un aparato** cuando el
/// aparato escribe por su cuenta (DMA). Sin el, un puntero mal puesto en un
/// registro de un dispositivo pisa cualquier parte de la RAM sin que nadie se
/// entere: no hay fault, no hay aviso, solo memoria distinta (D8).
///
/// Las dos arquitecturas lo llaman distinto y lo publican en tablas distintas —
/// DMAR en x86_64, IORT en aarch64— pero lo que hace es lo mismo, asi que el
/// vocabulario normalizado es este (D24).
#[derive(Clone, Copy)]
pub struct Iommu {
    /// Como lo llama la maquina: `vt-d` o `smmuv3`. Viaja tal cual por el
    /// protocolo, sin traducir (P4).
    pub kind: &'static str,
    /// Donde estan sus registros, en memoria.
    pub base: u64,
    /// Cuantos bits de direccion maneja. En VT-d lo dice la DMAR; en SMMUv3
    /// hay que leerlo de los registros, asi que aca es cero.
    pub address_width: u8,
    /// Los registros de **todas** las unidades, `base` incluida.
    ///
    /// Una maquina puede traer varias, cada una a cargo de algunos aparatos. En
    /// una PC la primera suele ser la de la placa grafica: encender solo esa y
    /// decir que ningun aparato llega a la memoria era falso para todos los demas.
    pub units: &'static [u64],
    /// Memoria que el firmware dice que no se le puede cortar a un aparato.
    pub reserved: &'static [Reserved],
}

/// Un pedazo de memoria que un aparato ya esta usando porque lo dejo asi el
/// firmware: el que dibuja la pantalla, o un teclado que se hace pasar por otro.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub struct Reserved {
    /// Bus, dispositivo y funcion.
    pub device: u16,
    pub start: u64,
    pub bytes: u64,
}

/// Cuantas unidades de IOMMU se anotan, y cuantos pedazos reservados.
pub const MAX_IOMMUS: usize = 16;
const MAX_RESERVED: usize = 32;
static mut UNITS: [u64; MAX_IOMMUS] = [0; MAX_IOMMUS];
static mut RESERVED: [Reserved; MAX_RESERVED] =
    [Reserved { device: 0, start: 0, bytes: 0 }; MAX_RESERVED];

impl Iommu {
    /// Anota las unidades encontradas. `None` si no habia ninguna.
    ///
    /// # Safety
    ///
    /// Pisa lo que devolvio la vez anterior.
    pub unsafe fn from_units(
        kind: &'static str,
        address_width: u8,
        found: impl Iterator<Item = u64>,
    ) -> Option<Self> {
        let units = &mut *core::ptr::addr_of_mut!(UNITS);
        let mut n = 0;
        for base in found {
            if n < MAX_IOMMUS {
                units[n] = base;
                n += 1;
            } else {
                note_dropped(Kind::Iommu);
            }
        }
        (n > 0).then(|| Self {
            kind,
            base: units[0],
            address_width,
            units: core::slice::from_raw_parts(core::ptr::addr_of!(UNITS) as *const u64, n),
            reserved: &[],
        })
    }
}

/// De que clase es algo que la maquina informo y no entro en los arreglos.
#[derive(Clone, Copy)]
pub enum Kind {
    Cpu,
    IoApic,
    PcieSegment,
    Iommu,
    Redistributor,
    Its,
    Route,
}

const KINDS: usize = 7;

/// Cuanto quedo afuera de cada cosa, en el orden de `DROPPED_NAMES`.
///
/// Los arreglos del kernel tienen un tope y las maquinas no. Recortar sin decirlo
/// era informar una maquina mas chica que la que hay (P4).
static mut DROPPED: [u32; KINDS] = [0; KINDS];
pub const DROPPED_NAMES: [&str; KINDS] =
    ["cpus", "ioapics", "pcie_segments", "iommus", "redistributors", "its", "routes"];

/// Anota que algo no entro.
pub fn note_dropped(what: Kind) {
    unsafe { (*core::ptr::addr_of_mut!(DROPPED))[what as usize] += 1 };
}

pub fn dropped() -> [u32; KINDS] {
    unsafe { DROPPED }
}

pub fn forget_dropped() {
    unsafe { DROPPED = [0; KINDS] };
}

/// Por donde un aparato dispara una interrupcion **escribiendo en memoria**.
///
/// Los aparatos PCIe de hoy no tienen un cable de interrupcion: escriben un dato
/// en una direccion y el silicio lo convierte en interrupcion (MSI). Eso les
/// permite tener muchas interrupciones distintas sin cables, y es lo que un
/// driver moderno usa.
///
/// En x86_64 la direccion es la del APIC local y no hace falta ninguna tabla. En
/// aarch64 hay un aparato en el medio —un *frame* de MSI en GICv2, un ITS en
/// GICv3— y **donde esta lo dice la MADT**: es lo unico que ella aporta a esto.
#[derive(Clone, Copy)]
pub struct MsiFrame {
    /// Donde se escribe. El registro que dispara esta adentro de este rango.
    pub base: u64,
    /// El primer numero de interrupcion que este frame puede disparar.
    pub spi_base: u32,
    /// Cuantos puede disparar, a partir de ese.
    pub spi_count: u32,
}

/// El contador de frecuencia fija que informa ACPI, para calibrar el otro.
#[derive(Clone, Copy)]
pub struct Timer {
    /// El puerto de E/S donde se lee. No es memoria: en x86_64 los puertos son
    /// otro espacio de direcciones.
    pub port: u32,
    /// Si el contador es de 32 bits. Si no, es de 24 y da la vuelta antes.
    pub wide: bool,
}

/// A que ritmo sube, por especificacion de ACPI. No se lee de ninguna tabla
/// porque **es fijo**: es lo que lo hace util para calibrar.
pub const TIMER_HZ: u64 = 3_579_545;

/// Lo que se pudo leer de ACPI.
#[derive(Clone, Copy)]
pub struct Hardware {
    pub cpus: &'static [Cpu],
    pub interrupts: Option<Interrupts>,
    pub pcie: Option<Pcie>,
    /// Como arrancar los otros nucleos, si la maquina lo informa.
    pub psci: Option<Psci>,
    /// Quien recibe las interrupciones de los aparatos, en x86_64.
    pub ioapic: Option<IoApic>,
    /// Las interrupciones viejas de PC que esta maquina movio de numero.
    pub overrides: &'static [Override],
    /// Donde esta el puerto serie, si la maquina lo dice.
    pub serial: Option<Serial>,
    /// El IOMMU, si la maquina tiene uno (D8).
    pub iommu: Option<Iommu>,
    /// Por donde un aparato dispara una interrupcion escribiendo en memoria, en
    /// las maquinas donde hace falta un aparato en el medio (aarch64).
    pub msi: Option<MsiFrame>,
    /// Lo mismo en un GICv3, que son otros aparatos.
    pub its: &'static [Its],
    /// Con que numero ve cada SMMU a cada aparato del bus. Vacio quiere decir que
    /// la maquina no lo dice.
    pub streams: &'static [Route],
    /// Y con que numero lo ve cada ITS.
    pub senders: &'static [Route],
    /// Un contador de frecuencia **fija y conocida**, para calibrar el de la
    /// arquitectura (deuda 17).
    ///
    /// Existe porque el TSC de x86_64 cuenta ciclos y el CPU puede no decir a
    /// que ritmo: entonces hace falta otro reloj contra el cual medirlo. Este
    /// sube siempre a 3.579545 MHz, sea la maquina que sea — es un numero que
    /// viene de la frecuencia de color de la television NTSC, por el cristal que
    /// las PC de los ochenta ya tenian adentro.
    pub timer: Option<Timer>,
    /// Las firmas de todas las tablas que hay, se interpreten o no. Informar
    /// que existe algo que este kernel todavia no lee es mas util que callarlo
    /// (P4).
    pub signatures: &'static [[u8; 4]],
}

impl Hardware {
    pub const fn blank() -> Self {
        Self {
            cpus: &[],
            interrupts: None,
            pcie: None,
            psci: None,
            ioapic: None,
            overrides: &[],
            serial: None,
            iommu: None,
            msi: None,
            its: &[],
            streams: &[],
            senders: &[],
            timer: None,
            signatures: &[],
        }
    }

    /// A que numero de interrupcion corresponde una de las viejas de PC.
    ///
    /// Si la maquina no la movio, el numero es el mismo. Esa es la regla de
    /// ACPI: lo que no esta en la tabla no cambio.
    pub fn gsi_of(&self, legacy: u8) -> u32 {
        for o in self.overrides {
            if o.source == legacy {
                return o.gsi;
            }
        }
        legacy as u32
    }

    /// Cuantos nucleos ofrece la maquina para usar.
    pub fn usable_cpus(&self) -> usize {
        self.cpus.iter().filter(|c| c.enabled).count()
    }
}

const MAX_OVERRIDES: usize = 32;

static mut CPUS: [Cpu; MAX_CPUS] = [Cpu { id: 0, uid: 0, enabled: false }; MAX_CPUS];
static mut OVERRIDES: [Override; MAX_OVERRIDES] =
    [Override { source: 0, gsi: 0 }; MAX_OVERRIDES];
static mut SIGNATURES: [[u8; 4]; MAX_SIGNATURES] = [[0; 4]; MAX_SIGNATURES];

/// El encabezado que llevan todas las tablas de ACPI.
const HEADER: usize = 36;

/// # Safety
///
/// `addr` tiene que ser legible.
unsafe fn u8_at(addr: u64, off: usize) -> u8 {
    core::ptr::read_unaligned((addr as *const u8).add(off))
}
unsafe fn u16_at(addr: u64, off: usize) -> u16 {
    core::ptr::read_unaligned((addr as *const u8).add(off) as *const u16)
}
unsafe fn u32_at(addr: u64, off: usize) -> u32 {
    core::ptr::read_unaligned((addr as *const u8).add(off) as *const u32)
}
unsafe fn u64_at(addr: u64, off: usize) -> u64 {
    core::ptr::read_unaligned((addr as *const u8).add(off) as *const u64)
}

/// Lee el encabezado de una tabla y comprueba su checksum.
///
/// Devuelve (firma, largo). `None` si el checksum no cierra, que es la senal de
/// que ahi no habia una tabla.
///
/// # Safety
///
/// `addr` tiene que ser legible.
unsafe fn header(addr: u64) -> Option<([u8; 4], usize)> {
    let length = u32_at(addr, 4) as usize;
    // Una tabla mas chica que su propio encabezado no es una tabla. El techo es
    // para no recorrer memoria sin fin si el largo vino con basura.
    if length < HEADER || length > 1 << 20 {
        return None;
    }

    // ACPI manda que los bytes de la tabla entera sumen 0 modulo 256.
    let mut suma: u8 = 0;
    for i in 0..length {
        suma = suma.wrapping_add(u8_at(addr, i));
    }
    if suma != 0 {
        return None;
    }

    let signature = [u8_at(addr, 0), u8_at(addr, 1), u8_at(addr, 2), u8_at(addr, 3)];
    Some((signature, length))
}

/// Recorre las tablas de ACPI desde el RSDP.
///
/// # Safety
///
/// El RSDP tiene que estar ya verificado, y la memoria que apunta, mapeada.
pub unsafe fn read(rsdp: &Rsdp) -> Hardware {
    // El XSDT tiene punteros de 64 bits; el RSDT, de 32. Se prefiere el XSDT
    // cuando esta, que es lo que manda ACPI 2.0 en adelante.
    let (root, width) = match rsdp.xsdt {
        Some(x) if x != 0 => (x, 8usize),
        _ => (rsdp.rsdt as u64, 4usize),
    };
    if root == 0 {
        return Hardware::blank();
    }

    let Some((signature, length)) = header(root) else {
        return Hardware::blank();
    };
    if &signature != b"XSDT" && &signature != b"RSDT" {
        return Hardware::blank();
    }

    let how_many = (length - HEADER) / width;

    let mut hw = Hardware::blank();
    forget_dropped();
    let mut n_cpus = 0usize;
    let mut n_signatures = 0usize;
    let mut n_over = 0usize;

    for i in 0..how_many {
        let off = HEADER + i * width;
        let table = if width == 8 {
            u64_at(root, off)
        } else {
            u32_at(root, off) as u64
        };
        if table == 0 {
            continue;
        }

        let Some((signature, length)) = header(table) else {
            continue;
        };

        if n_signatures < MAX_SIGNATURES {
            (&mut *core::ptr::addr_of_mut!(SIGNATURES))[n_signatures] = signature;
            n_signatures += 1;
        }

        match &signature {
            b"APIC" => read_madt(table, length, &mut hw, &mut n_cpus, &mut n_over),
            b"SPCR" => hw.serial = read_spcr(table, length),
            b"MCFG" => hw.pcie = read_mcfg(table, length),
            b"DMAR" => hw.iommu = read_dmar(table, length),
            b"IORT" => {
                hw.iommu = read_iort(table, length);
                let pairs = || iort_pairs(table, length);
                hw.streams = keep_streams(pairs().filter_map(|(r, smmu)| smmu.then_some(r)));
                hw.senders = keep_senders(pairs().filter_map(|(r, smmu)| (!smmu).then_some(r)));
            }
            b"FACP" => {
                hw.psci = read_fadt(table, length);
                hw.timer = read_fadt_timer(table, length);
            }
            _ => {}
        }
    }

    hw.cpus = core::slice::from_raw_parts(core::ptr::addr_of!(CPUS) as *const Cpu, n_cpus);
    hw.overrides =
        core::slice::from_raw_parts(core::ptr::addr_of!(OVERRIDES) as *const Override, n_over);
    hw.signatures =
        core::slice::from_raw_parts(core::ptr::addr_of!(SIGNATURES) as *const [u8; 4], n_signatures);
    hw
}

/// La MADT: los nucleos y el controlador de interrupciones.
///
/// Despues del encabezado viene una lista de entradas de largo variable, cada
/// una con su tipo y su largo adelante. Los tipos que importan son distintos en
/// cada arquitectura pero conviven en el mismo formato.
///
/// # Safety
///
/// `tabla` tiene que apuntar a una MADT ya verificada.
unsafe fn read_madt(
    table: u64,
    length: usize,
    hw: &mut Hardware,
    n_cpus: &mut usize,
    n_over: &mut usize,
) {
    // En x86 el encabezado de la MADT trae la direccion del APIC local. En ARM
    // ese campo esta pero no se usa: el GIC llega en una entrada aparte.
    let apic_local = u32_at(table, 36) as u64;

    let cpus = &mut *core::ptr::addr_of_mut!(CPUS);
    // La interfaz de nucleo del GIC viene con los nucleos, y el GIC en otra
    // entrada. **En que orden, no lo dice nadie**: se junta al final.
    let mut cpu_interface = 0u64;
    let mut off = HEADER + 8;

    while off + 2 <= length {
        let kind = u8_at(table, off);
        let len = u8_at(table, off + 1) as usize;
        // Una entrada de largo cero haria girar el bucle para siempre.
        if len < 2 || off + len > length {
            break;
        }

        match kind {
            // 0: APIC local de x86. El nucleo esta si el bit 0 de las banderas
            // esta prendido. El bit 1 —"se puede poner en linea"— es otra cosa:
            // un lugar donde se podria enchufar uno que hoy no hay.
            0 => {
                if len >= 8 {
                    let flags = u32_at(table, off + 4);
                    add_cpu(cpus, n_cpus, Cpu {
                        uid: u8_at(table, off + 2) as u32,
                        id: u8_at(table, off + 3) as u64,
                        enabled: flags & 0b1 != 0,
                    });
                }
                if hw.interrupts.is_none() {
                    hw.interrupts = Some(Interrupts {
                        kind: "apic",
                        address: apic_local,
                        version: 0,
                        cpu_interface: 0,
                        redistributors: &[],
                    });
                }
            }

            // 1: el controlador que recibe las interrupciones de los aparatos.
            1 => {
                if hw.ioapic.is_some() {
                    note_dropped(Kind::IoApic);
                } else if len >= 12 {
                    hw.ioapic = Some(IoApic {
                        address: u32_at(table, off + 4) as u64,
                        gsi_base: u32_at(table, off + 8),
                    });
                }
            }

            // 2: una interrupcion vieja de PC que esta maquina movio de numero.
            2 => {
                if *n_over < MAX_OVERRIDES && len >= 10 {
                    (&mut *core::ptr::addr_of_mut!(OVERRIDES))[*n_over] = Override {
                        source: u8_at(table, off + 3),
                        gsi: u32_at(table, off + 4),
                    };
                    *n_over += 1;
                }
            }

            // 9: x2APIC, la version de x86 para maquinas con muchos nucleos.
            9 => {
                if len >= 16 {
                    let flags = u32_at(table, off + 8);
                    add_cpu(cpus, n_cpus, Cpu {
                        id: u32_at(table, off + 4) as u64,
                        uid: u32_at(table, off + 12),
                        enabled: flags & 0b1 != 0,
                    });
                }
                // Una maquina que solo trae entradas de estas tambien tiene APIC.
                if hw.interrupts.is_none() {
                    hw.interrupts = Some(Interrupts {
                        kind: "apic",
                        address: apic_local,
                        version: 0,
                        cpu_interface: 0,
                        redistributors: &[],
                    });
                }
            }

            // 11: GICC, el nucleo del lado ARM. El identificador que sirve para
            // arrancarlo es el MPIDR, no el numero de interfaz.
            11 => {
                if len >= 76 {
                    let flags = u32_at(table, off + 12);
                    add_cpu(cpus, n_cpus, Cpu {
                        id: u64_at(table, off + 68),
                        uid: u32_at(table, off + 8),
                        enabled: flags & 0b1 != 0,
                    });
                }
                // La parte del GIC que mira cada nucleo viene en la misma
                // entrada, y es la misma para todos.
                if cpu_interface == 0 && len >= 40 {
                    cpu_interface = u64_at(table, off + 32);
                }
            }

            // 13: el frame por donde un aparato dispara una interrupcion
            // escribiendo en memoria (MSI). Solo existe del lado ARM: en x86 la
            // direccion es la del APIC y no hay tabla que leer.
            13 => {
                if hw.msi.is_none() && len >= 24 {
                    let flags = u32_at(table, off + 16);
                    // El bit 0 dice si la tabla trae el rango de numeros; si no,
                    // hay que leerlo de los registros del propio frame, y eso lo
                    // hace quien lo va a programar: aca queda en cero.
                    // Los dos son de 16 bits, y el conteo va **antes** que la
                    // base. Leerlos como de 32 daba un rango imposible: la
                    // direccion del frame estaba bien y los numeros eran basura,
                    // que es la forma en que un offset corrido se manifiesta.
                    let (spi_base, spi_count) = if flags & 1 != 0 {
                        (u16_at(table, off + 22) as u32, u16_at(table, off + 20) as u32)
                    } else {
                        (0, 0)
                    };
                    hw.msi = Some(MsiFrame {
                        base: u64_at(table, off + 8),
                        spi_base,
                        spi_count,
                    });
                }
            }

            // 14: un tramo de redistribuidores de un GICv3. 15: un ITS. Se juntan
            // abajo, recorriendo de nuevo, porque son listas.

            // 12: GICD, el distribuidor. Es el equivalente ARM del APIC.
            12 => {
                if len >= 24 {
                    hw.interrupts = Some(Interrupts {
                        kind: "gic",
                        address: u64_at(table, off + 8),
                        version: u8_at(table, off + 20) as u32,
                        cpu_interface: 0,
                        redistributors: &[],
                    });
                }
            }

            _ => {}
        }
        off += len;
    }

    hw.its = keep_its(madt_entries(table, length).filter(|(_, k, len)| *k == 15 && *len >= 16).map(
        |(off, _, _)| Its { id: u32_at(table, off + 4) as u64, base: u64_at(table, off + 8) },
    ));
    if let Some(i) = hw.interrupts.as_mut().filter(|i| i.kind == "gic") {
        i.cpu_interface = cpu_interface;
        // Los redistribuidores vienen de una de dos formas: por tramos, o uno por
        // nucleo adentro de la entrada de cada uno.
        i.redistributors = keep_spans(
            madt_entries(table, length)
                .filter(|(_, k, len)| *k == 14 && *len >= 16)
                .map(|(off, _, _)| Span {
                    base: u64_at(table, off + 4),
                    bytes: u32_at(table, off + 12) as u64,
                }),
        );
        if i.redistributors.is_empty() {
            i.redistributors = keep_spans(
                madt_entries(table, length)
                    .filter(|(_, k, len)| *k == 11 && *len >= 76)
                    .map(|(off, _, _)| Span { base: u64_at(table, off + 60), bytes: 0x2_0000 })
                    .filter(|s| s.base != 0),
            );
        }
    }
}

/// Las entradas de la MADT: donde empieza cada una, de que tipo es, cuanto mide.
unsafe fn madt_entries(table: u64, length: usize) -> impl Iterator<Item = (usize, u8, usize)> {
    let mut off = HEADER + 8;
    core::iter::from_fn(move || {
        if off + 2 > length {
            return None;
        }
        let (here, kind, len) = (off, u8_at(table, off), u8_at(table, off + 1) as usize);
        // Una entrada de largo cero haria girar el bucle para siempre.
        if len < 2 || here + len > length {
            return None;
        }
        off += len;
        Some((here, kind, len))
    })
}

fn add_cpu(cpus: &mut [Cpu; MAX_CPUS], n: &mut usize, c: Cpu) {
    if *n < MAX_CPUS {
        cpus[*n] = c;
        *n += 1;
    } else {
        note_dropped(Kind::Cpu);
    }
}

/// La FADT: de aca sale como arrancar los otros nucleos en aarch64.
///
/// El campo son dos banderas en el offset 129: si la maquina cumple PSCI, y con
/// cual de las dos instrucciones hay que llamarlo.
///
/// # Safety
///
/// `tabla` tiene que apuntar a una FADT ya verificada.
/// El contador de frecuencia fija que informa la FADT.
///
/// Vive en la misma tabla que PSCI y se lee aparte porque son datos de
/// arquitecturas distintas: PSCI solo existe en ARM, el contador solo en x86.
///
/// # Safety
///
/// `table` tiene que apuntar a una FADT ya verificada.
unsafe fn read_fadt_timer(table: u64, length: usize) -> Option<Timer> {
    // `PM_TMR_BLK` esta en el byte 76 y son 4 bytes; el ancho lo dice el bit 8
    // de las banderas, en el 112.
    if length < 116 {
        return None;
    }
    let port = u32_at(table, 76);
    if port == 0 {
        // La maquina no tiene: no se inventa un puerto.
        return None;
    }
    Some(Timer { port, wide: u32_at(table, 112) & (1 << 8) != 0 })
}

unsafe fn read_fadt(table: u64, length: usize) -> Option<Psci> {
    // Las FADT viejas son mas cortas y no llegan a tener este campo.
    if length < 131 {
        return None;
    }
    let flags = u16_at(table, 129);
    if flags & 0b1 == 0 {
        // La maquina no dice cumplir PSCI: no se inventa que si.
        return None;
    }
    Some(Psci { use_hvc: flags & 0b10 != 0 })
}

/// La SPCR: donde esta el puerto serie y por que interrupcion avisa.
///
/// Es la maquina diciendo donde tiene su consola. Sin esta tabla hay que
/// suponerlo, y suponer es justo lo que P4 evita.
///
/// # Safety
///
/// `tabla` tiene que apuntar a una SPCR ya verificada.
unsafe fn read_spcr(table: u64, length: usize) -> Option<Serial> {
    // La direccion viene adentro de una estructura generica de 12 bytes que
    // empieza en el 40; los primeros 4 dicen de que espacio es y como se accede,
    // y la direccion misma arranca en el 44.
    if length < 58 {
        return None;
    }
    let address = u64_at(table, 44);
    if address == 0 {
        // Cero es la forma en que la tabla dice que la consola esta apagada, no
        // una direccion.
        return None;
    }
    // De que espacio es: cero es memoria, uno son puertos de E/S. Y que aparato
    // hay ahi: 3 es un PL011, y 0x0d y 0x0e el que ARM define para servidores,
    // que se maneja igual.
    let in_memory = u8_at(table, 40) == 0;
    let kind = u8_at(table, 36);
    Some(Serial {
        address,
        gsi: u32_at(table, 54),
        pl011: in_memory && matches!(kind, 3 | 0x0d | 0x0e),
    })
}

/// La MCFG: donde esta el espacio de configuracion de PCIe.
///
/// # Safety
///
/// `tabla` tiene que apuntar a una MCFG ya verificada.
/// La DMAR: donde esta el IOMMU de Intel (VT-d).
///
/// Despues del encabezado vienen un byte con el ancho de direccion, uno de
/// banderas, diez reservados, y ahi arranca una lista de estructuras. La
/// primera de tipo 0 (DRHD) es una unidad de traduccion, y lo que importa de
/// ella es la direccion de sus registros.
///
/// # Safety
///
/// `table` tiene que apuntar a una DMAR ya verificada.
unsafe fn read_dmar(table: u64, length: usize) -> Option<Iommu> {
    // El ancho lo informa como "bits menos uno", asi que se le suma.
    let address_width = u8_at(table, HEADER).wrapping_add(1);

    // Tipo 0: DRHD. Los registros arrancan 8 bytes adentro.
    let units = structures(table, length)
        .filter(|(_, kind, size)| *kind == 0 && *size >= 16)
        .map(|(off, _, _)| u64_at(table, off + 8));
    let mut found = Iommu::from_units("vt-d", address_width, units)?;

    // Tipo 1: RMRR. Un rango, y la lista de aparatos que lo usan.
    let reserved = &mut *core::ptr::addr_of_mut!(RESERVED);
    let mut n = 0;
    for (off, kind, size) in structures(table, length) {
        if kind != 1 || size < 24 {
            continue;
        }
        let (start, last) = (u64_at(table, off + 8), u64_at(table, off + 16));
        if last < start {
            continue;
        }
        let mut at = off + 24;
        while at + 8 <= off + size {
            let (scope, len) = (u8_at(table, at), u8_at(table, at + 1) as usize);
            if len < 8 || at + len > off + size {
                break;
            }
            // Tipo 1: un aparato suelto, nombrado por el camino desde su bus. Con
            // un solo paso el camino **es** el numero; con mas hay que recorrer
            // puentes, y por ahora no se hace.
            if scope == 1 && len == 8 && n < MAX_RESERVED {
                let (bus, dev, fun) =
                    (u8_at(table, at + 5), u8_at(table, at + 6), u8_at(table, at + 7));
                reserved[n] = Reserved {
                    device: (bus as u16) << 8 | ((dev & 31) as u16) << 3 | (fun & 7) as u16,
                    start: start & !0xFFF,
                    bytes: (last | 0xFFF) + 1 - (start & !0xFFF),
                };
                n += 1;
            }
            at += len;
        }
    }
    found.reserved =
        core::slice::from_raw_parts(core::ptr::addr_of!(RESERVED) as *const Reserved, n);
    Some(found)
}

/// Las estructuras de la DMAR: donde empieza cada una, de que tipo es, y cuanto
/// mide.
unsafe fn structures(table: u64, length: usize) -> impl Iterator<Item = (usize, u16, usize)> {
    let mut off = HEADER + 12;
    core::iter::from_fn(move || {
        if off + 4 > length {
            return None;
        }
        let kind = u16_at(table, off);
        let size = u16_at(table, off + 2) as usize;
        // Un largo de cero no avanza: seria un bucle infinito leyendo una
        // tabla que la maquina armo mal.
        if size < 4 || off + size > length {
            return None;
        }
        let here = off;
        off += size;
        Some((here, kind, size))
    })
}

/// La IORT: donde esta el IOMMU de ARM (SMMU).
///
/// Es una lista de nodos con un puntero al arranque, y cada nodo dice de que
/// tipo es. El tipo 4 es un SMMUv3, y lo que importa es su direccion base.
///
/// # Safety
///
/// `table` tiene que apuntar a una IORT ya verificada.
unsafe fn read_iort(table: u64, length: usize) -> Option<Iommu> {
    if HEADER + 12 > length {
        return None;
    }
    let count = u32_at(table, HEADER) as usize;
    let mut off = u32_at(table, HEADER + 4) as usize;
    let mut left = count;

    // Cada nodo mide al menos dieciseis bytes, asi que el largo de la tabla ya
    // pone el tope: no hace falta otro que se quede corto.
    let units = core::iter::from_fn(|| {
        while left > 0 && off + 16 <= length {
            left -= 1;
            let here = off;
            let kind = u8_at(table, here);
            let size = u16_at(table, here + 1) as usize;
            if size < 16 || here + size > length {
                return None;
            }
            off += size;
            // Tipo 4: SMMUv3. La direccion base esta a 16 bytes del arranque del
            // nodo, despues de la parte comun.
            if kind == 4 && size >= 24 {
                return Some(u64_at(table, here + 16));
            }
        }
        None
    });
    Iommu::from_units("smmuv3", 0, units)
}

/// Un nodo de la IORT: donde empieza, de que tipo es, cuanto mide. `None` si ahi no
/// hay uno que entre en la tabla.
unsafe fn iort_node(table: u64, length: usize, at: usize) -> Option<(u8, usize)> {
    if at < HEADER || at + 16 > length {
        return None;
    }
    let size = u16_at(table, at + 1) as usize;
    (size >= 16 && at + size <= length).then(|| (u8_at(table, at), size))
}

/// Los tramos de numeros de un nodo: del primero, cuantos, a cual, y a que nodo.
unsafe fn iort_maps(
    table: u64,
    length: usize,
    node: usize,
) -> impl Iterator<Item = (u32, u32, u32, usize)> {
    let (n, at) = match iort_node(table, length, node) {
        Some((_, size)) => {
            let at = u32_at(table, node + 12) as usize;
            (u32_at(table, node + 8) as usize, if at < size { at } else { size })
        }
        None => (0, 0),
    };
    (0..n).map(move |i| node + at + i * 20).take_while(move |m| m + 20 <= length).filter_map(
        move |m| {
            // Bit 0: es el numero del propio aparato y no un tramo de los que pasan
            // por el.
            if u32_at(table, m + 16) & 1 != 0 {
                return None;
            }
            Some((
                u32_at(table, m),
                // La tabla guarda cuantos **menos uno**.
                u32_at(table, m + 4).saturating_add(1),
                u32_at(table, m + 8),
                u32_at(table, m + 12) as usize,
            ))
        },
    )
}

/// De cada aparato del bus, con que numero llega al SMMU (`true`) y al ITS
/// (`false`). Son dos saltos: el bus le habla al SMMU, y el SMMU al ITS.
unsafe fn iort_pairs(table: u64, length: usize) -> impl Iterator<Item = (Route, bool)> {
    let count = u32_at(table, HEADER) as usize;
    let mut off = u32_at(table, HEADER + 4) as usize;
    let mut left = count;
    let nodes = core::iter::from_fn(move || {
        if left == 0 {
            return None;
        }
        left -= 1;
        let here = off;
        let (kind, size) = iort_node(table, length, here)?;
        off += size;
        Some((here, kind, size))
    });
    // Tipo 2: la raiz de un bus PCI. Del segmento cero, que es el que se maneja.
    nodes
        .filter(move |(at, kind, size)| *kind == 2 && *size >= 32 && u32_at(table, at + 28) == 0)
        .flat_map(move |(at, _, _)| iort_maps(table, length, at))
        .flat_map(move |(first, count, to, next)| {
            let kind = iort_node(table, length, next).map(|(k, _)| k);
            let here = match kind {
                Some(4) if next + 24 <= length => Some((
                    Route { first, count, target: u64_at(table, next + 16), to },
                    true,
                )),
                Some(0) => its_of(table, length, next)
                    .map(|target| (Route { first, count, target, to }, false)),
                _ => None,
            };
            // Lo que sale del SMMU, recortado a lo que entro por este tramo.
            let beyond = iort_maps(table, length, if kind == Some(4) { next } else { 0 })
                .filter_map(move |(from, n, out, last)| {
                    let start = from.max(to);
                    let end = from.saturating_add(n).min(to.saturating_add(count));
                    let target = its_of(table, length, last).filter(|_| start < end)?;
                    let r = Route {
                        first: first + (start - to),
                        count: end - start,
                        target,
                        to: out + (start - from),
                    };
                    Some((r, false))
                });
            here.into_iter().chain(beyond)
        })
}

/// El numero del ITS de un nodo de ese tipo. Puede listar varios; alcanza con uno.
unsafe fn its_of(table: u64, length: usize, at: usize) -> Option<u64> {
    let (kind, size) = iort_node(table, length, at)?;
    (kind == 0 && size >= 24 && u32_at(table, at + 16) > 0).then(|| u32_at(table, at + 20) as u64)
}

unsafe fn read_mcfg(table: u64, length: usize) -> Option<Pcie> {
    // Despues del encabezado hay 8 bytes reservados y ahi arrancan las
    // entradas, de 16 bytes cada una.
    let off = HEADER + 8;
    if off + 16 > length {
        return None;
    }
    for _ in 1..(length - off) / 16 {
        note_dropped(Kind::PcieSegment);
    }
    let bus_start = u8_at(table, off + 10);
    Some(Pcie {
        // La tabla da la direccion del bus **cero** del segmento, aunque el
        // segmento empiece mas arriba. Aca se guarda la del primero que hay.
        base: u64_at(table, off) + ((bus_start as u64) << 20),
        segment: u16_at(table, off + 8),
        bus_start,
        bus_end: u8_at(table, off + 11),
    })
}
