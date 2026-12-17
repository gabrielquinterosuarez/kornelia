//! El IOMMU de Intel (VT-d), que es quien hace cumplir `dma.allow` (D8).
//!
//! # Que problema resuelve
//!
//! Un dispositivo que hace DMA escribe en la RAM **por su cuenta**, sin pasar
//! por el CPU y sin mirar las tablas de paginas. Un puntero mal puesto en un
//! registro de una placa no da fault: da memoria distinta, en silencio, en
//! cualquier parte. Para un agente que depura el driver que acaba de escribir,
//! ese es el peor error posible — el sintoma aparece lejos de la causa y no se
//! parece a ella.
//!
//! El IOMMU pone una MMU entre el aparato y la memoria: el aparato pide una
//! direccion y el IOMMU la traduce, o la niega. Con eso, un DMA fuera de lo
//! declarado deja de ser corrupcion y pasa a ser un fault anotado, que se puede
//! leer (P5).
//!
//! # No es un guardarrail (P6)
//!
//! El kernel no decide que puede tocar cada aparato: lo declara el agente con
//! `dma.allow`, y el silicio lo hace cumplir. Lo que el kernel no hace es
//! dejarlo abierto "por las dudas": sin nada declarado, un aparato no llega a
//! ninguna parte.
//!
//! # Como se le habla
//!
//! Tres niveles de tablas encadenadas, y todas viven en memoria del kernel:
//!
//! ```text
//!   RTADDR_REG -> tabla raiz  -> tabla de contexto -> tablas de traduccion
//!                 (por bus)      (por dispositivo)   (4 niveles, como las
//!                                                     de paginas del CPU)
//! ```
//!
//! El aparato se nombra con su numero de PCIe —bus, dispositivo y funcion
//! juntos— que es lo que el silicio ve llegar en cada pedido de DMA.

use kernel_core::acpi::Iommu;

/// Los registros que se usan, como desplazamiento desde la base.
const GCMD: u64 = 0x18;
const GSTS: u64 = 0x1C;
const RTADDR: u64 = 0x20;
const CCMD: u64 = 0x28;
const FSTS: u64 = 0x34;
/// Donde arrancan los registros de invalidacion de la cache de traducciones.
/// No esta fijo: lo dice el propio IOMMU en ECAP.
const ECAP: u64 = 0x10;
/// Que sabe hacer esta unidad. Se le pregunta en vez de suponerlo (P4).
const CAP: u64 = 0x08;

/// Bit 30 de GCMD: tomar la direccion de la tabla raiz.
const GCMD_SRTP: u32 = 1 << 30;
/// Bit 31: encender la traduccion.
const GCMD_TE: u32 = 1 << 31;
/// Bit 27: vaciar el buffer donde las escrituras esperan para llegar a memoria.
const GCMD_WBF: u32 = 1 << 27;
/// Bit 26: que las invalidaciones se piden por una cola en vez de por registros.
const GCMD_QIE: u32 = 1 << 26;

/// Cuantas paginas de tablas se pueden repartir. Cada una son 4 KiB y alcanza
/// para permitir 2 MiB, mas las de los niveles de arriba: con 512 se llega a un
/// GiB declarado a la vez. Las que se vacian vuelven al pozo.
const POOL: usize = 512;

/// Cuantos buses distintos pueden tener aparatos con permisos.
const BUSES: usize = 32;

/// Cuantas unidades se manejan. Una maquina puede traer varias, cada una a cargo
/// de algunos aparatos.
const UNITS: usize = kernel_core::acpi::MAX_IOMMUS;

#[repr(C, align(4096))]
struct Pages<const N: usize>([[u64; 512]; N]);

/// Las tablas viven adentro de la imagen del kernel, que el mapa informa como
/// memoria del kernel y por lo tanto nunca se entrega (D12). Si vivieran en
/// memoria reclamable, el agente podria pedir justo las tablas que dicen que
/// puede tocar el agente.
static mut PAGES: Pages<POOL> = Pages([[0; 512]; POOL]);
/// Cuales estan repartidas, un bit cada una.
static mut TAKEN: [u64; POOL / 64] = [0; POOL / 64];

/// La tabla raiz: una entrada por bus, de 16 bytes.
#[repr(C, align(4096))]
struct Root([u64; 512]);
static mut ROOT: Root = Root([0; 512]);

/// Una tabla de contexto por bus. Se arma la del bus que haga falta.
static mut CONTEXT: Pages<BUSES> = Pages([[0; 512]; BUSES]);
static mut CONTEXT_FOR: [u16; BUSES] = [0xFFFF; BUSES];
static mut CONTEXTS: usize = 0;

/// La unidad a la que se le esta hablando.
static mut BASE: u64 = 0;
/// Todas las que se prendieron. Comparten las mismas tablas: cual aparato pasa
/// por cual lo sabe la maquina, y con las mismas tablas en todas da igual.
static mut ON: [u64; UNITS] = [0; UNITS];
static mut ENABLED: bool = false;

/// Cuantos niveles tienen las tablas, que es lo que **todas** las unidades
/// admiten. Suponer cuatro andaba hasta que aparecio una que solo hace tres: ahi
/// todo DMA se negaba, declarado o no, y el kernel decia que estaba permitido.
static mut LEVELS: u32 = 4;
/// Si alguna lee las tablas de la memoria sin mirar las caches del CPU.
static mut INCOHERENT: bool = false;
/// Cuantos aparatos ya tienen numero de dominio, y cuantos admite el silicio.
static mut DOMAINS: u64 = 0;
static mut DOMAINS_MAX: u64 = 16;

unsafe fn read32(off: u64) -> u32 {
    core::ptr::read_volatile((BASE + off) as *const u32)
}

unsafe fn write32(off: u64, v: u32) {
    core::ptr::write_volatile((BASE + off) as *mut u32, v);
}

unsafe fn read64(off: u64) -> u64 {
    core::ptr::read_volatile((BASE + off) as *const u64)
}

unsafe fn write64(off: u64, v: u64) {
    core::ptr::write_volatile((BASE + off) as *mut u64, v);
}

/// Se asegura de que el IOMMU vea lo que se acaba de escribir en una tabla.
///
/// Hay unidades que leen la memoria sin preguntarle a las caches del CPU. Con
/// esas, una entrada recien escrita no existe hasta que se la empuja afuera.
unsafe fn publish(slot: *const u64) {
    if INCOHERENT {
        core::arch::asm!("clflush [{}]", in(reg) slot, options(nostack, preserves_flags));
    }
    core::arch::asm!("sfence", options(nostack, preserves_flags));
}

/// Una pagina de tabla en blanco, del pozo.
unsafe fn take_page() -> Option<u64> {
    let taken = &mut *core::ptr::addr_of_mut!(TAKEN);
    let i = (0..POOL).find(|i| taken[i / 64] & (1 << (i % 64)) == 0)?;
    taken[i / 64] |= 1 << (i % 64);
    let p = core::ptr::addr_of_mut!((*core::ptr::addr_of_mut!(PAGES)).0[i]);
    (*p).fill(0);
    for line in (0..512).step_by(8) {
        publish(core::ptr::addr_of!((*p)[line]));
    }
    Some(p as u64)
}

/// Devuelve una tabla que quedo vacia.
///
/// Se puede volver a repartir enseguida porque quien la suelta invalida todo
/// antes de volver, y el pozo lo usa un solo nucleo.
unsafe fn give_page(addr: u64) {
    let first = core::ptr::addr_of!(PAGES) as u64;
    let i = ((addr - first) / 4096) as usize;
    if i < POOL {
        (*core::ptr::addr_of_mut!(TAKEN))[i / 64] &= !(1 << (i % 64));
    }
}

/// La tabla de contexto de un bus, armandola si es la primera vez.
unsafe fn context_for(bus: u8) -> Option<u64> {
    let table = &mut *core::ptr::addr_of_mut!(CONTEXT_FOR);
    for i in 0..CONTEXTS {
        if table[i] == bus as u16 {
            return Some(
                core::ptr::addr_of!((*core::ptr::addr_of!(CONTEXT)).0[i]) as u64
            );
        }
    }
    if CONTEXTS >= BUSES {
        return None;
    }
    let i = CONTEXTS;
    CONTEXTS += 1;
    table[i] = bus as u16;
    let addr = core::ptr::addr_of_mut!((*core::ptr::addr_of_mut!(CONTEXT)).0[i]);
    (*addr).fill(0);
    for line in (0..512).step_by(8) {
        publish(core::ptr::addr_of!((*addr)[line]));
    }

    // Y engancharla en la raiz: bit 0 presente, y la direccion.
    let root = &mut (*core::ptr::addr_of_mut!(ROOT)).0;
    root[bus as usize * 2] = (addr as u64) | 1;
    publish(core::ptr::addr_of!(root[bus as usize * 2]));
    Some(addr as u64)
}

/// La entrada de traduccion de un dispositivo, armandola si hace falta.
///
/// Devuelve la raiz de sus tablas de traduccion. Cada dispositivo tiene las
/// suyas: compartirlas seria que permitirle algo a uno se lo permita al otro,
/// y eso ya no seria lo que el agente declaro.
unsafe fn tables_for(device: u32) -> Result<u64, &'static str> {
    let bus = (device >> 8) as u8;
    let slot = (device & 0xFF) as usize;

    let ctx = context_for(bus).ok_or("no room for another bus")?;
    let entry = (ctx as *mut u64).add(slot * 2);

    if *entry & 1 != 0 {
        // Ya tenia: se devuelve la raiz que ya estaba.
        return Ok(*entry & 0x000F_FFFF_FFFF_F000);
    }

    // El dominio es con que nombre recuerda el silicio las traducciones. **Uno
    // por aparato**: con el mismo para todos y tablas distintas, lo que se
    // acordaba de uno servia para otro.
    if DOMAINS + 1 >= DOMAINS_MAX {
        return Err("no iommu domains left");
    }
    let root = take_page().ok_or("no table pages left")?;
    DOMAINS += 1;
    // La parte de arriba: cuantos niveles tienen sus tablas —1 son tres, 2 son
    // cuatro— y el dominio.
    *entry.add(1) = (LEVELS as u64 - 2) | (DOMAINS << 8);
    publish(entry.add(1));
    // Y la de abajo: la raiz de sus tablas, y presente.
    *entry = root | 1;
    publish(entry);
    Ok(root)
}

/// Mapea un rango en las tablas de un dispositivo, de a 4 KiB, o lo saca.
///
/// El rango viene en paginas enteras: lo exige `dma.allow`, porque el permiso no
/// se puede decir mas fino.
///
/// Si falla por la mitad, lo que se alcanzo a poner queda puesto: el que llama lo
/// saca pidiendo lo contrario.
unsafe fn map(root: u64, start: u64, bytes: u64, allow: bool) -> Result<(), &'static str> {
    if bytes == 0 {
        return Ok(());
    }
    let last = (start + bytes - 1) & !0xFFF;
    let mut addr = start & !0xFFF;
    loop {
        // Por donde se bajo, para poder devolver las tablas que queden vacias.
        let mut path = [core::ptr::null_mut::<u64>(); 4];
        let mut table = root;
        let mut missing = false;
        for level in (1..LEVELS as usize).rev() {
            let slot = (table as *mut u64).add(((addr >> (12 + 9 * level)) & 0x1FF) as usize);
            if *slot & 1 == 0 {
                if !allow {
                    missing = true;
                    break;
                }
                let next = take_page().ok_or("no table pages left")?;
                // Lectura y escritura: quien decide que puede hacer el aparato
                // es la hoja, no el camino.
                *slot = next | 0b11;
                publish(slot);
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
            *leaf = if allow { addr | 0b11 } else { 0 };
            publish(leaf);

            // Y las tablas que quedaron sin nada vuelven al pozo. Se mira al
            // terminar cada una, no con cada pagina.
            if !allow && (addr == last || (addr >> 12) & 0x1FF == 0x1FF) {
                for level in 1..LEVELS as usize {
                    let below = *path[level] & 0x000F_FFFF_FFFF_F000;
                    if (*(below as *const [u64; 512])).iter().any(|e| *e != 0) {
                        break;
                    }
                    *path[level] = 0;
                    publish(path[level]);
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

/// Enciende el IOMMU con la tabla raiz vacia (D8).
///
/// Vacia significa que **ningun aparato llega a ninguna parte**: cada entrada
/// dice "no presente", y un DMA contra una entrada asi se niega y se anota. Es
/// el punto de partida contra el que `dma.allow` significa algo.
///
/// # Safety
///
/// Solo despues de `ExitBootServices`.
pub unsafe fn install(hw: &Iommu) -> Result<(), &'static str> {
    let units = hw.units;
    if units.is_empty() {
        return Err("the machine does not say where its IOMMU is");
    }
    // Primero preguntarles a todas, y recien despues armar nada: las tablas son
    // las mismas para todas, asi que tienen que servirles a todas.
    let mut can = 0b110u64;
    for base in units {
        BASE = *base;
        let cap = read64(CAP);
        can &= (cap >> 8) & 0x1F;
        DOMAINS_MAX = DOMAINS_MAX.max(16).min(1 << (4 + 2 * (cap & 0b111)));
        INCOHERENT |= read64(ECAP) & 1 == 0;
    }
    LEVELS = if can & 0b100 != 0 {
        4
    } else if can & 0b010 != 0 {
        3
    } else {
        return Err("the IOMMU units have no table depth in common");
    };

    // Lo que el firmware dice que no se puede cortar: aparatos que el mismo dejo
    // trabajando, como el que esta dibujando la pantalla. Sin esto, encender el
    // IOMMU la apaga.
    for r in hw.reserved {
        let root = tables_for(r.device as u32)?;
        map(root, r.start, r.bytes, true)?;
    }

    for (i, base) in units.iter().enumerate() {
        BASE = *base;
        enable()?;
        ON[i] = *base;
    }
    ENABLED = true;
    Ok(())
}

/// Los bits de GCMD que son **estado** y no una orden de una sola vez.
///
/// GCMD no es una lista de botones: es el estado entero, y el silicio compara
/// lo que se le escribe contra lo que ya habia para saber que cambio. Escribir
/// una orden sola, sin arrastrar el estado, apaga todo lo demas — asi que pedir
/// "tomate la tabla raiz" apagaria la traduccion de paso.
///
/// Es un error facil de no ver: el IOMMU obedece las dos cosas, la pedida y la
/// no pedida, y despues todo pasa sin traducir. O sea, se ve como si anduviera.
const GCMD_STATE: u32 = 1 << 31 | 1 << 26 | 1 << 25;

/// Enciende el IOMMU con las tablas ya armadas.
unsafe fn enable() -> Result<(), &'static str> {
    // Si el firmware lo dejo prendido, se apaga antes de cambiarle las tablas. Y
    // si dejo las invalidaciones por cola, tambien: por registros no las
    // atenderia, y un permiso retirado seguiria valiendo.
    turn_off(GCMD_TE)?;
    turn_off(GCMD_QIE)?;

    let root = core::ptr::addr_of!(ROOT) as u64;
    publish(root as *const u64);
    write64(RTADDR, root);

    // Tomar la tabla raiz, arrastrando el estado que ya tenia. Y esperar a que
    // el silicio confirme que la tomo: un encendido que no ocurrio se ve igual
    // que uno que si.
    let state = read32(GSTS) & GCMD_STATE;
    write32(GCMD, state | GCMD_SRTP);
    let mut rounds = 0;
    while read32(GSTS) & (1 << 30) == 0 {
        rounds += 1;
        if rounds > 1_000_000 {
            return Err("the IOMMU did not take the root table");
        }
        core::hint::spin_loop();
    }

    invalidate_unit()?;

    let state = read32(GSTS) & GCMD_STATE;
    write32(GCMD, state | GCMD_TE);
    let mut rounds = 0;
    while read32(GSTS) & GCMD_TE == 0 {
        rounds += 1;
        if rounds > 1_000_000 {
            return Err("the IOMMU did not turn translation on");
        }
        core::hint::spin_loop();
    }
    Ok(())
}

/// Apaga una funcion y espera a que el silicio diga que la apago.
unsafe fn turn_off(bit: u32) -> Result<(), &'static str> {
    let state = read32(GSTS) & GCMD_STATE;
    if state & bit == 0 {
        return Ok(());
    }
    write32(GCMD, state & !bit);
    wait_clear32(GSTS, bit).then_some(()).ok_or("the IOMMU did not turn off")
}

unsafe fn wait_clear32(reg: u64, bit: u32) -> bool {
    (0..1_000_000).any(|_| {
        core::hint::spin_loop();
        read32(reg) & bit == 0
    })
}

unsafe fn wait_clear64(reg: u64, bit: u64) -> bool {
    (0..1_000_000).any(|_| {
        core::hint::spin_loop();
        read64(reg) & bit == 0
    })
}

/// Les dice a todas las unidades que se olviden de lo que tenian cacheado.
///
/// Sin esto, un permiso recien dado puede no verse: el silicio se acuerda de
/// haber negado esa direccion y sigue negandola. Y al reves es peor: uno retirado
/// sigue valiendo.
///
/// **Si no lo confirman se dice.** Antes se esperaba un rato y se seguia, o sea
/// que `release` podia contestar que habia sacado un permiso que seguia puesto.
unsafe fn invalidate() -> Result<(), &'static str> {
    for base in &*core::ptr::addr_of!(ON) {
        if *base != 0 {
            BASE = *base;
            invalidate_unit()?;
        }
    }
    Ok(())
}

unsafe fn invalidate_unit() -> Result<(), &'static str> {
    // Algunas unidades necesitan que les empujen las escrituras antes.
    if read64(CAP) & (1 << 4) != 0 {
        write32(GCMD, (read32(GSTS) & GCMD_STATE) | GCMD_WBF);
        if !wait_clear32(GSTS, GCMD_WBF) {
            return Err("the IOMMU did not flush its write buffer");
        }
    }

    // Cache de contexto, global: bit 63 pide la invalidacion y los bits 62-61
    // en 01 dicen que es de todo.
    write64(CCMD, (1u64 << 63) | (1u64 << 61));
    if !wait_clear64(CCMD, 1 << 63) {
        return Err("the IOMMU did not forget its context cache");
    }

    // Y la de traducciones. Sus registros no estan en un lugar fijo: el
    // desplazamiento lo publica el propio IOMMU en ECAP (P4). Los bits 48 y 49
    // piden que ademas termine los DMA que ya tenia en la mano.
    let iotlb = ((read64(ECAP) >> 8) & 0x3FF) * 16 + 8;
    write64(iotlb, (1u64 << 63) | (1u64 << 60) | (0b11u64 << 48));
    if !wait_clear64(iotlb, 1 << 63) {
        return Err("the IOMMU did not forget its translations");
    }
    Ok(())
}

/// Declara que un aparato puede —o ya no puede— tocar un rango de memoria.
///
/// # Safety
///
/// El rango tiene que estar mapeado. Lo que el aparato haga adentro es asunto
/// del agente (P2).
pub unsafe fn set_access(
    device: u32,
    start: u64,
    bytes: u64,
    allow: bool,
) -> Result<(), &'static str> {
    if bytes == 0 {
        return Err("an empty range cannot be declared");
    }
    if !ENABLED {
        return Err("the IOMMU is not on");
    }
    // En PCIe el numero es bus, dispositivo y funcion: dieciseis bits.
    if device > 0xFFFF {
        return Err("no such device number");
    }
    if start.checked_add(bytes).is_none_or(|end| end > 1 << (12 + 9 * LEVELS)) {
        return Err("the device cannot reach addresses that high");
    }
    let root = tables_for(device)?;
    let mapped = map(root, start, bytes, allow);
    // Aunque haya fallado por la mitad: lo que se alcanzo a cambiar, cambio.
    invalidate()?;
    mapped
}

/// Lo que el IOMMU anoto: si hubo un DMA que no estaba permitido.
///
/// Es la parte de P5 que le toca al silicio. El bit 1 de FSTS se prende cuando
/// hay al menos un fault anotado, y el agente lo puede mirar para saber que su
/// driver apunto a donde no debia — en vez de encontrarse memoria distinta sin
/// explicacion. Con varias unidades se juntan los bits de todas.
pub fn faults() -> Option<u64> {
    // SAFETY: `install` dejo las direcciones, y el identity map las cubre.
    unsafe {
        let mut all = None;
        for base in &*core::ptr::addr_of!(ON) {
            if *base != 0 {
                BASE = *base;
                all = Some(all.unwrap_or(0) | read32(FSTS) as u64);
            }
        }
        all
    }
}

/// Si la traduccion esta encendida **en todas**, segun el silicio y no segun
/// nosotros.
pub fn is_on() -> bool {
    unsafe {
        ENABLED
            && (*core::ptr::addr_of!(ON)).iter().filter(|b| **b != 0).all(|base| {
                BASE = *base;
                read32(GSTS) & GCMD_TE != 0
            })
    }
}
