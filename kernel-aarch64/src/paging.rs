//! Tablas de traduccion propias en aarch64 (D12).
//!
//! # Como traduce aarch64
//!
//! La idea es la misma que en x86_64 pero cambia todo lo demas. Con grano de
//! 4 KiB y direcciones de 48 bits hay cuatro niveles, numerados del 0 al 3:
//!
//! ```text
//!   TTBR0_EL1 -> nivel 0 -> nivel 1 -> nivel 2 -> nivel 3 -> pagina de 4 KiB
//!                              |
//!                              +--- descriptor de bloque: 1 GiB, y listo
//! ```
//!
//! Un descriptor de **bloque** en el nivel 1 mapea 1 GiB de una, que es el
//! equivalente del bit PS de x86.
//!
//! # La diferencia grande: los atributos no van en el descriptor
//!
//! En x86 los bits de cacheabilidad estan en la entrada. Aca el descriptor solo
//! lleva un **indice de 3 bits** a `MAIR_EL1`, un registro con ocho ranuras que
//! definen que significa cada indice. Se configuran dos: la 0 es memoria normal
//! cacheable y la 1 es memoria de dispositivo.
//!
//! # Por que se apaga la MMU para el cambio
//!
//! Se toca `TCR_EL1`, que define el grano y el tamano de las direcciones.
//! Cambiarlo con la MMU prendida no esta garantizado por la arquitectura. Se
//! apaga, se configura y se prende — y el bloque de abajo no toca la pila
//! mientras tanto, porque con la MMU apagada los accesos a memoria dejan de
//! pasar por la cache y lo que hubiera quedado sucio ahi no se veria.

use kernel_core::machine::Machine;
use kernel_core::paging::{self, Attr, Mapping};

const ENTRIES: usize = 512;

/// Cada tabla de nivel 1 cubre 512 GiB.
const MAX_LEVEL1: usize = 8;

/// Cuantos pedazos de 1 GiB se pueden partir en bloques de 2 MiB.
///
/// Se parten los que tienen memoria libre adentro, que son **todos los que tienen
/// RAM**. Con cuatro, una maquina de 8 GiB no podia poner sus tablas. Lo que no
/// entre queda en bloques de 1 GiB: se puede usar igual, pero no sale de ahi
/// memoria alcanzable sin privilegio, y si se la pide se contesta que no.
const MAX_LEVEL2: usize = 64;

#[repr(C, align(4096))]
struct Table([u64; ENTRIES]);

static mut LEVEL0: Table = Table([0; ENTRIES]);
static mut LEVEL1: [Table; MAX_LEVEL1] = [const { Table([0; ENTRIES]) }; MAX_LEVEL1];
static mut LEVEL2: [Table; MAX_LEVEL2] = [const { Table([0; ENTRIES]) }; MAX_LEVEL2];

// --- Descriptores -----------------------------------------------------------
/// Los dos bits de abajo en 0b11: esta entrada apunta a otra tabla.
const IS_TABLE: u64 = 0b11;
/// En 0b01: esta entrada ES un bloque de memoria.
const IS_BLOCK: u64 = 0b01;
/// Access Flag. Si esta en cero, el primer acceso da fault en vez de andar.
const AF: u64 = 1 << 10;
/// Inner shareable: coherente con los otros nucleos. Solo para memoria normal;
/// la de dispositivo no lo lleva.
const SHAREABLE: u64 = 0b11 << 8;

/// Ranura 0 de MAIR: memoria normal, write-back, se cachea.
const ATTR_NORMAL: u64 = 0 << 2;
/// Ranura 1 de MAIR: dispositivo.
const ATTR_DEVICE: u64 = 1 << 2;

/// Que de ahi no se puedan buscar instrucciones, ni con privilegio ni sin el.
///
/// Va en todo lo que es dispositivo, y no para proteger a nadie: el procesador
/// adelanta lecturas buscando que ejecutar, y hay registros que **cambian con
/// solo leerlos** — el que dice que interrupcion sono, o el que trae el byte del
/// cable. Sin esto puede comerse uno sin que ningun codigo lo haya pedido.
const NO_EXECUTE: u64 = 1 << 53 | 1 << 54;

/// El contenido de MAIR_EL1: ranura 0 = 0xFF (normal write-back), ranura 1 =
/// 0x04 (Device-nGnRE).
const MAIR: u64 = 0x0000_0000_0000_04FF;

/// Extiende el identity map para alcanzar un rango que la maquina no informo.
///
/// Se mapea de a bloques de 1 GiB, igual que el arranque, y como dispositivo:
/// ahi no hay RAM sino registros, y cachearlos rompe el aparato de una forma
/// dificil de diagnosticar.
///
/// Aca hace mas falta que en x86_64: los BARs de PCIe de la maquina `virt` caen
/// en 512 GiB y el mapa que informa el firmware llega a 257.
///
/// # Safety
///
/// Cambia las tablas vivas. Solo desde el nucleo que atiende el protocolo.
pub unsafe fn map_device(start: u64, bytes: u64) -> Result<(), &'static str> {
    let end = start.checked_add(bytes).ok_or("the range wraps around")?;
    let first = start / paging::GIB;
    let last = end.div_ceil(paging::GIB);
    if last > (MAX_LEVEL1 * ENTRIES) as u64 {
        return Err("that address is above 4 TiB and the tables do not reach");
    }

    let n0 = &mut *core::ptr::addr_of_mut!(LEVEL0);
    let n1 = &mut *core::ptr::addr_of_mut!(LEVEL1);

    for gib in first..last {
        let which = (gib / ENTRIES as u64) as usize;
        let entry = (gib % ENTRIES as u64) as usize;

        // La tabla de esa franja de 512 GiB puede no estar colgada: el arranque
        // colgo solo las que el mapa necesitaba.
        n0.0[which] = (core::ptr::addr_of!(n1[which]) as u64) | IS_TABLE;

        // Si ya habia algo ahi no se pisa: seria cambiarle los atributos a
        // memoria que alguien ya esta usando.
        if n1[which].0[entry] & 0b11 != 0 {
            continue;
        }
        n1[which].0[entry] = (gib * paging::GIB) | AF | ATTR_DEVICE | NO_EXECUTE | IS_BLOCK;
    }

    // Sin esto la MMU sigue usando lo que tenia cacheado de la traduccion, que
    // para estas direcciones es "no hay nada". Y las barreras no son adorno: en
    // ARM hay que asegurar que las escrituras a la tabla se vean **antes** de
    // tirar el TLB, y que nada de lo que sigue se adelante.
    core::arch::asm!(
        "dsb ishst",
        "tlbi vmalle1is",
        "dsb ish",
        "isb",
        options(nostack, preserves_flags)
    );
    Ok(())
}

/// Arma las tablas y las carga.
///
/// # Safety
///
/// Solo despues de `ExitBootServices`, y solo desde EL1.
pub unsafe fn install(m: &Machine) -> Result<Mapping, &'static str> {
    if exception_level() != 1 {
        // A EL2 le corresponden otros registros. Al arrancar se baja a EL1; si no
        // se pudo, se dice.
        return Err("we are not in EL1");
    }
    let built = build(m)?;

    load_root(built.root, tcr());

    // Se relee para confirmar que el cambio ocurrio. Los bits de arriba de
    // TTBR0_EL1 llevan el ASID, no direccion.
    let read_back: u64;
    core::arch::asm!("mrs {}, ttbr0_el1", out(reg) read_back, options(nomem, nostack));
    if read_back & 0x0000_FFFF_FFFF_FFFE != built.root {
        return Err("TTBR0_EL1 did not end up pointing at our tables");
    }
    Ok(built)
}

/// Si el firmware nos dejo en EL2, baja a EL1 con nuestras tablas ya puestas.
///
/// EL2 es el nivel de los hipervisores, y muchas placas con UEFI entregan ahi. El
/// kernel esta escrito para EL1, que tiene **otros** registros para todo: las
/// tablas de paginas, la de excepciones, el estado al que se vuelve. Corriendo en
/// EL2 se los escribia sin queja y no pasaba nada, hasta el primer fault.
///
/// No se puede bajar con las tablas del firmware: el formato de los permisos es
/// distinto, y lo que en EL2 es codigo del kernel en EL1 no se puede ejecutar.
/// Por eso se arman las nuestras antes.
///
/// # Safety
///
/// Una sola vez, al arrancar, ya en la pila del kernel.
pub unsafe fn leave_hypervisor_level(m: &Machine) {
    if exception_level() != 2 {
        return;
    }
    let Ok(built) = build(m) else { return };
    core::arch::asm!(
        "dsb sy",
        // Lo que EL2 le dejaria trabado a EL1: los contadores, los registros
        // anchos, y los de identificacion, que EL1 lee a traves de estos.
        "mov  {t}, #(1 << 31)",          // EL1 corre en 64 bits
        "msr  hcr_el2, {t}",
        "isb",
        "mrs  {t}, cnthctl_el2",
        "orr  {t}, {t}, #3",
        "msr  cnthctl_el2, {t}",
        "msr  cntvoff_el2, xzr",
        "mov  {t}, #0x33ff",
        "msr  cptr_el2, {t}",
        "msr  hstr_el2, xzr",
        // Los registros del GICv3, si los hay: sin esto, tocarlos desde EL1 es un
        // fault.
        "mrs  {t}, id_aa64pfr0_el1",
        "ubfx {t}, {t}, #24, #4",
        "cbz  {t}, 3f",
        "mrs  {t}, S3_4_C12_C9_5",       // ICC_SRE_EL2
        "orr  {t}, {t}, #1",
        "orr  {t}, {t}, #8",
        "msr  S3_4_C12_C9_5, {t}",
        "isb",
        "msr  S3_4_C12_C11_0, xzr",      // ICH_HCR_EL2
        "3:",
        "mrs  {t}, midr_el1",
        "msr  vpidr_el2, {t}",
        "mrs  {t}, mpidr_el1",
        "msr  vmpidr_el2, {t}",
        // El mundo de EL1, entero, antes de entrar.
        "msr  mair_el1, {mair}",
        "msr  tcr_el1, {tcr}",
        "msr  ttbr0_el1, {root}",
        "mov  {t}, #(3 << 20)",
        "msr  cpacr_el1, {t}",
        "msr  sctlr_el1, {sctlr}",
        "isb",
        "tlbi alle1",
        "dsb  sy",
        "isb",
        // Y volver de una excepcion que nunca ocurrio, con la misma pila.
        "mov  {t}, sp",
        "msr  sp_el1, {t}",
        "adr  {t}, 2f",
        "msr  elr_el2, {t}",
        "mov  {t}, #0x3c5",              // EL1 con su pila, todo enmascarado
        "msr  spsr_el2, {t}",
        "eret",
        "2:",
        t = out(reg) _,
        mair = in(reg) MAIR,
        tcr = in(reg) tcr(),
        root = in(reg) built.root,
        sctlr = in(reg) SCTLR_RESERVED | SCTLR_WANTED | 1,
    );
}

/// Los bits de SCTLR_EL1 que la arquitectura manda en uno.
const SCTLR_RESERVED: u64 = 0x30D0_0800;
/// Y los que el kernel quiere: las dos caches, la comprobacion de pila alineada,
/// y que el codigo sin privilegio pueda empujar lo que carga hasta donde lo ve el
/// camino de instrucciones. Un cargador lo necesita: lo que trae del disco llega
/// como datos.
const SCTLR_WANTED: u64 = 1 << 2 | 1 << 12 | 1 << 3 | 1 << 4 | 1 << 14 | 1 << 15 | 1 << 26
    | 1 << 16 | 1 << 18;
/// Y los que no pueden quedar prendidos. El 9 es el que importa: le deja tapar las
/// interrupciones al codigo sin privilegio, o sea que D29 dependia de como viniera
/// del firmware. Los otros cambian el orden de los bytes o prohiben ejecutar lo
/// que se puede escribir.
const SCTLR_UNWANTED: u64 = 1 << 9 | 1 << 1 | 1 << 19 | 1 << 24 | 1 << 25;

/// Arma las tablas, sin cargarlas.
unsafe fn build(m: &Machine) -> Result<Mapping, &'static str> {
    let total = paging::span_gib(m);
    if total == 0 {
        return Err("the memory map is empty");
    }
    if total > (MAX_LEVEL1 * ENTRIES) as u64 {
        return Err("the machine addresses more than 4 TiB and the tables do not reach");
    }

    let n0 = &mut *core::ptr::addr_of_mut!(LEVEL0);
    let n1 = &mut *core::ptr::addr_of_mut!(LEVEL1);

    let n2 = &mut *core::ptr::addr_of_mut!(LEVEL2);
    let mut device_gib = 0;
    let mut split_count = 0usize;

    for gib in 0..total {
        let which = (gib / ENTRIES as u64) as usize;
        let which_entry = (gib % ENTRIES as u64) as usize;

        let device = paging::attr_of(m, gib) == Attr::Device;
        if device {
            device_gib += 1;
        }
        // Los atributos, sin el permiso: eso se decide aparte.
        let attributes = |device: bool| {
            if device {
                AF | ATTR_DEVICE | NO_EXECUTE
            } else {
                AF | SHAREABLE | ATTR_NORMAL
            }
        };
        let attr = attributes(device);

        if !paging::needs_split(m, gib) || split_count >= MAX_LEVEL2 {
            // Nada que distinguir adentro, o no queda con que: un bloque de 1 GiB
            // entero, del kernel.
            n1[which].0[which_entry] =
                (gib * paging::GIB) | attr | IS_BLOCK;
            continue;
        }

        // Con kernel o con memoria libre adentro: se parte en bloques de 2 MiB.
        let table = &mut n2[split_count];
        for i in 0..ENTRIES {
            let base = gib * paging::GIB + i as u64 * paging::BLOCK;
            // Arrancan siendo del kernel. El permiso se prende bloque por
            // bloque cuando el agente reclama memoria pidiendolo (D27).
            //
            // Y si se cachea se decide **por bloque**. Con la respuesta de todo el
            // GiB, un solo registro al lado de la RAM la volvia toda dispositivo,
            // y ahi un acceso desalineado es un fault: el kernel mismo no podia
            // correr.
            let device = paging::attr_in(m, base, base + paging::BLOCK) == Attr::Device;
            table.0[i] = base | attributes(device) | IS_BLOCK;
        }
        n1[which].0[which_entry] = (core::ptr::addr_of!(*table) as u64) | IS_TABLE;
        split_count += 1;
    }

    let used_count = total.div_ceil(ENTRIES as u64) as usize;
    for i in 0..used_count {
        n0.0[i] = (core::ptr::addr_of!(n1[i]) as u64) | IS_TABLE;
    }

    let root = core::ptr::addr_of!(*n0) as u64;

    // En aarch64 no hay nada que prender: que una pagina alcanzable desde EL0
    // no sea ejecutable desde EL1 viene en el modelo de permisos.
    Ok(Mapping { gib: total, device_gib, root: root, isolation: true })
}

/// El valor de TCR_EL1 para grano de 4 KiB y direcciones de 48 bits.
fn tcr() -> u64 {
    // Cuantos bits fisicos soporta este CPU, tal como el lo informa (P4).
    let mmfr0: u64;
    unsafe { core::arch::asm!("mrs {}, id_aa64mmfr0_el1", out(reg) mmfr0, options(nomem, nostack)) };
    let ips = (mmfr0 & 0xF).min(5); // 5 = 48 bits, que es hasta donde vamos

    // T0SZ=16 da 48 bits de direccion virtual.
    16
        | (0b01 << 8)   // IRGN0: las tablas se leen cacheables por dentro
        | (0b01 << 10)  // ORGN0: idem por fuera
        | (0b11 << 12)  // SH0: inner shareable
        | (0b00 << 14)  // TG0: grano de 4 KiB
        | (1 << 23)     // EPD1: nadie camina por TTBR1, no lo usamos
        | (ips << 32)   // IPS
}

pub fn exception_level() -> u64 {
    let el: u64;
    unsafe { core::arch::asm!("mrs {}, currentel", out(reg) el, options(nomem, nostack)) };
    (el >> 2) & 0b11
}

/// Apaga la MMU, cambia la configuracion y la vuelve a prender.
///
/// Va todo en un solo bloque de asm y sin tocar la pila a proposito: entre que
/// se apaga y se prende, los accesos a memoria no pasan por la cache, y lo que
/// hubiera quedado sucio ahi no se veria.
///
/// # Safety
///
/// Las tablas que apunta `raiz` tienen que identity-mapear el codigo que esta
/// corriendo. Si no, la instruccion siguiente al `isb` final se busca en una
/// direccion que no existe.
unsafe fn load_root(root: u64, tcr: u64) {
    core::arch::asm!(
        "dsb sy",
        "isb",

        // Afuera la MMU (M) y la cache de datos (C).
        "mrs {t}, sctlr_el1",
        "bic {t}, {t}, #1",
        "bic {t}, {t}, #(1 << 2)",
        "msr sctlr_el1, {t}",
        "isb",

        // Nada de lo que habia traducido antes sirve.
        "tlbi vmalle1",
        "dsb sy",
        "isb",

        "msr mair_el1, {mair}",
        "msr tcr_el1, {tcr}",
        "msr ttbr0_el1, {root}",
        "dsb sy",
        "isb",

        // Y de vuelta: MMU, cache de datos y cache de instrucciones.
        "mrs {t}, sctlr_el1",
        // El resto se **establece** en vez de heredar lo que dejo el firmware.
        "bic {t}, {t}, {unwanted}",
        "orr {t}, {t}, {wanted}",
        "orr {t}, {t}, #1",
        "msr sctlr_el1, {t}",
        // Y que el codigo sin privilegio pueda mirar la hora, que es leer un
        // contador. En x86_64 siempre pudo.
        "mov {t}, #3",
        "msr cntkctl_el1, {t}",
        "isb",

        t = out(reg) _,
        wanted = in(reg) SCTLR_WANTED,
        unwanted = in(reg) SCTLR_UNWANTED,
        mair = in(reg) MAIR,
        tcr = in(reg) tcr,
        root = in(reg) root,
        options(nostack, preserves_flags),
    );
}

/// El campo que hace a un bloque alcanzable desde EL0.
///
/// `00` es "solo EL1", `01` es "EL1 y EL0". Y marcarlo **deja el bloque fuera
/// del alcance del kernel para ejecutar**: es la misma regla que SMEP en x86,
/// pero acá metida en el modelo de permisos y sin forma de apagarla.
const AP_USER: u64 = 0b01 << 6;

/// Marca un rango como alcanzable, o no, desde EL0.
///
/// # Safety
///
/// El rango tiene que estar alineado a `BLOCK` y caer en pedazos ya partidos.
pub unsafe fn set_user_access(
    start: u64,
    bytes: u64,
    user: bool,
) -> Result<(), &'static str> {
    if start % paging::BLOCK != 0 || bytes % paging::BLOCK != 0 || bytes == 0 {
        return Err("the range is not block-aligned");
    }

    let n1 = &mut *core::ptr::addr_of_mut!(LEVEL1);
    let n2 = &mut *core::ptr::addr_of_mut!(LEVEL2);

    // Primero que se pueda **todo**, y despues hacerlo: un rango que cruza a un
    // pedazo sin partir quedaba marcado hasta la mitad.
    for gib in start / paging::GIB..(start + bytes).div_ceil(paging::GIB) {
        let entry = n1[(gib / ENTRIES as u64) as usize].0[(gib % ENTRIES as u64) as usize];
        if entry & 0b11 != IS_TABLE {
            return Err("that chunk stayed a whole block");
        }
    }

    let mut addr = start;
    while addr < start + bytes {
        let gib = addr / paging::GIB;
        let which = (gib / ENTRIES as u64) as usize;
        let entry = n1[which].0[(gib % ENTRIES as u64) as usize];
        let table_addr = entry & 0x0000_FFFF_FFFF_F000;

        let index = ((addr % paging::GIB) / paging::BLOCK) as usize;
        let table = n2
            .iter_mut()
            .find(|t| core::ptr::addr_of!(**t) as u64 == table_addr)
            .ok_or("the block table was not found")?;

        if user {
            table.0[index] |= AP_USER;
        } else {
            table.0[index] &= !AP_USER;
        }
        addr += paging::BLOCK;
    }

    // Lo que se acuerden de antes ya no vale, **en todos los nucleos**: el que
    // corrio ahi sin privilegio tiene el permiso viejo guardado, y sin avisarle
    // seguia llegando a memoria que ya es de otro.
    core::arch::asm!("dsb ishst", options(nostack));
    core::arch::asm!("tlbi vmalle1is", options(nostack));
    core::arch::asm!("dsb ish", options(nostack));
    core::arch::asm!("isb", options(nostack));
    Ok(())
}
