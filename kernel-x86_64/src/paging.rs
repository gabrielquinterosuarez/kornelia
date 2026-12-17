//! Tablas de paginas propias en x86_64 (D12).
//!
//! # Como pagina x86_64
//!
//! Cuatro niveles de tablas, cada una de 512 entradas de 8 bytes (4 KiB justos):
//!
//! ```text
//!   CR3 -> PML4 -> PDPT -> PD -> PT -> pagina de 4 KiB
//!                    |
//!                    +--- con el bit PS: pagina de 1 GiB, y se acabo el paseo
//! ```
//!
//! Poniendo el bit PS (bit 7) en una entrada del PDPT, esa entrada **es** una
//! pagina de 1 GiB y no hace falta bajar mas. Eso deja el identity map en dos
//! niveles y con muy pocas entradas, que es justamente lo que busca D12: la
//! presion sobre el TLB queda en casi nada.
//!
//! # Las tablas viven adentro del kernel
//!
//! Son arreglos estaticos, o sea que caen en la imagen que UEFI cargo como
//! `LoaderData` y el mapa informa como `Kind::Kernel`. Es el mismo motivo que
//! con la pila: si vivieran en memoria libre, `mem.claim` se las podria
//! entregar al agente.

use kernel_core::machine::Machine;
use kernel_core::paging::{self, Attr, Mapping};

/// 512 entradas de 8 bytes: una tabla ocupa una pagina de 4 KiB.
const ENTRIES: usize = 512;

/// Cada PDPT cubre 512 GiB. Con ocho se llegan a 4 TiB, que es mucho mas de lo
/// que direcciona cualquier maquina donde esto vaya a correr — y si algun dia
/// no alcanza, se avisa en vez de mapear a medias y callarse.
const MAX_PDPT: usize = 8;

/// Cuantos pedazos de 1 GiB se pueden partir en bloques de 2 MiB.
///
/// Se parten los que tienen memoria libre adentro, que son **todos los que tienen
/// RAM**. Con cuatro, una maquina de 8 GiB no podia poner sus tablas. Lo que no
/// entre queda en bloques de 1 GiB: se puede usar igual, pero no sale de ahi
/// memoria alcanzable sin privilegio, y si se la pide se contesta que no.
const MAX_PD: usize = 64;

#[repr(C, align(4096))]
struct Table([u64; ENTRIES]);

static mut PML4: Table = Table([0; ENTRIES]);
/// Un nivel mas arriba, para la maquina que el firmware dejo con cinco. No se
/// puede volver a cuatro sin salir del modo de 64 bits, asi que se le pone la
/// tabla que espera, con una sola entrada.
static mut PML5: Table = Table([0; ENTRIES]);
static mut PDPT: [Table; MAX_PDPT] = [const { Table([0; ENTRIES]) }; MAX_PDPT];
static mut PD: [Table; MAX_PD] = [const { Table([0; ENTRIES]) }; MAX_PD];

// --- Los bits de una entrada ------------------------------------------------
const PRESENT: u64 = 1 << 0;
const WRITABLE: u64 = 1 << 1;
/// PWT: write-through.
const PWT: u64 = 1 << 3;
/// PCD: cache disable. Con PWT arriba da "no cacheable" con el PAT por defecto.
const PCD: u64 = 1 << 4;
/// PS en el PDPT: esta entrada es una pagina de 1 GiB.
const HUGE: u64 = 1 << 7;

/// Extiende el identity map para alcanzar un rango que la maquina no informo.
///
/// Se mapea de a bloques de 1 GiB, que es lo mismo que hace el arranque, y como
/// dispositivo: ahi no hay RAM sino registros, y cachearlos rompe el aparato de
/// una forma dificil de diagnosticar.
///
/// # Safety
///
/// Cambia las tablas vivas. Solo desde el nucleo que atiende el protocolo.
pub unsafe fn map_device(start: u64, bytes: u64) -> Result<(), &'static str> {
    let end = start.checked_add(bytes).ok_or("the range wraps around")?;
    let first = start / paging::GIB;
    let last = end.div_ceil(paging::GIB);
    if last > (MAX_PDPT * ENTRIES) as u64 {
        return Err("that address is above 4 TiB and the tables do not reach");
    }

    let pml4 = &mut *core::ptr::addr_of_mut!(PML4);
    let pdpt = &mut *core::ptr::addr_of_mut!(PDPT);

    for gib in first..last {
        let which = (gib / ENTRIES as u64) as usize;
        let entry = (gib % ENTRIES as u64) as usize;

        // Puede que el PDPT de esa franja de 512 GiB ni siquiera cuelgue del
        // PML4: el arranque solo colgo los que el mapa necesitaba.
        let table = core::ptr::addr_of!(pdpt[which]) as u64;
        pml4.0[which] = table | PRESENT | WRITABLE | USER;

        // Si ya habia algo mapeado ahi, no se pisa: seria cambiarle los
        // atributos a memoria que alguien ya esta usando.
        if pdpt[which].0[entry] & PRESENT != 0 {
            continue;
        }
        pdpt[which].0[entry] = (gib * paging::GIB) | PRESENT | WRITABLE | HUGE | PCD | PWT;
    }

    // Sin esto el CPU sigue usando lo que tenia cacheado de la traduccion, que
    // para estas direcciones es "no hay nada". Recargar CR3 tira todo el TLB,
    // que es mas de lo necesario pero pasa una vez por aparato.
    let root: u64;
    core::arch::asm!("mov {}, cr3", out(reg) root, options(nostack, preserves_flags));
    core::arch::asm!("mov cr3, {}", in(reg) root, options(nostack, preserves_flags));
    Ok(())
}

/// Arma las tablas y las carga en CR3.
///
/// # Safety
///
/// Solo despues de `ExitBootServices`: cambiar CR3 con el firmware todavia vivo
/// le sacaria el piso a sus propias estructuras.
pub unsafe fn install(m: &Machine) -> Result<Mapping, &'static str> {
    if !has_1gib_pages() {
        return Err("the CPU has no 1 GiB pages (CPUID 80000001h EDX.26)");
    }

    let total = paging::span_gib(m);
    if total == 0 {
        return Err("the memory map is empty");
    }
    if total > (MAX_PDPT * ENTRIES) as u64 {
        return Err("the machine addresses more than 4 TiB and the tables do not reach");
    }

    let pml4 = &mut *core::ptr::addr_of_mut!(PML4);
    let pdpt = &mut *core::ptr::addr_of_mut!(PDPT);

    let pd = &mut *core::ptr::addr_of_mut!(PD);
    let mut device_gib = 0;
    let mut split_count = 0usize;

    for gib in 0..total {
        let which = (gib / ENTRIES as u64) as usize;
        let which_entry = (gib % ENTRIES as u64) as usize;

        let device = paging::attr_of(m, gib) == Attr::Device;
        if device {
            device_gib += 1;
        }
        let cache = if device { PCD | PWT } else { 0 };

        if !paging::needs_split(m, gib) || split_count >= MAX_PD {
            // Nada que distinguir adentro, o no queda con que: un solo bloque de
            // 1 GiB. Sin el bit de usuario, o sea que es del kernel.
            pdpt[which].0[which_entry] =
                (gib * paging::GIB) | PRESENT | WRITABLE | HUGE | cache;
            continue;
        }

        // Con kernel o con memoria libre adentro: se parte en bloques de 2 MiB
        // para poder marcar cuales alcanza el agente y cuales no.
        let table = &mut pd[split_count];
        for i in 0..ENTRIES {
            let base = gib * paging::GIB + i as u64 * paging::BLOCK;
            // Arrancan siendo del kernel. El permiso se prende bloque por
            // bloque cuando el agente reclama memoria pidiendolo (D27).
            //
            // Y si se cachea se decide **por bloque**: con la respuesta de todo el
            // GiB, los registros que caian en un hueco al lado de la RAM quedaban
            // cacheables.
            let device = paging::attr_in(m, base, base + paging::BLOCK) == Attr::Device;
            let cache = if device { PCD | PWT } else { 0 };
            table.0[i] = base | PRESENT | WRITABLE | HUGE | cache;
        }
        // La entrada que apunta a la tabla de bloques lleva el bit de usuario
        // **prendido**, y no porque todo lo de abajo sea del agente: el permiso
        // efectivo es el AND de todos los niveles, asi que si esta apagado aca
        // arriba, lo que digan los bloques de abajo no importa. Quien decide es
        // cada bloque.
        pdpt[which].0[which_entry] =
            (core::ptr::addr_of!(*table) as u64) | PRESENT | WRITABLE | USER;
        split_count += 1;
    }

    // Cuantos PDPT se llegaron a usar, y se cuelgan del PML4.
    let used_slots = total.div_ceil(ENTRIES as u64) as usize;
    for i in 0..used_slots {
        let addr = core::ptr::addr_of!(pdpt[i]) as u64;
        // Mismo motivo que arriba: el nivel de mas arriba tiene que dejar pasar
        // para que los de abajo puedan decidir.
        pml4.0[i] = addr | PRESENT | WRITABLE | USER;
    }

    // El salto. Desde la instruccion siguiente, todas las direcciones se
    // traducen con estas tablas — por eso el identity map tiene que incluir el
    // codigo que esta corriendo, y lo incluye: mapea todo.
    let mut root = core::ptr::addr_of!(*pml4) as u64;
    if levels_bit() != 0 {
        let pml5 = &mut *core::ptr::addr_of_mut!(PML5);
        pml5.0[0] = root | PRESENT | WRITABLE | USER;
        root = core::ptr::addr_of!(*pml5) as u64;
    }
    core::arch::asm!("mov cr3, {}", in(reg) root, options(nostack, preserves_flags));

    // Se relee para confirmar que el cambio ocurrio. Sin esto, un `install`
    // que no hiciera nada se veria igual que uno que anduvo — y el sintoma
    // seria que mem.claim entrega las tablas del firmware creyendolas libres.
    // Los 12 bits de abajo de CR3 son banderas, no direccion.
    let read_back: u64;
    core::arch::asm!("mov {}, cr3", out(reg) read_back, options(nostack, preserves_flags));
    if read_back & !0xFFF != root {
        return Err("CR3 did not end up pointing at our tables");
    }

    // Y prender SMEP, que es lo que le prohibe al kernel **ejecutar** una
    // pagina marcada para el agente. Sin esto el bit de usuario queda puesto
    // pero no significa nada.
    //
    // Va despues de cargar las tablas y antes de que exista ningun reclamo: si
    // hubiera una pagina ya marcada, el kernel dejaria de poder ejecutar la
    // suya en el mismo instante.
    let smep = enable_smep();
    ROOT = root;

    Ok(Mapping { gib: total, device_gib, root: root, isolation: smep })
}

/// La raiz que quedo puesta, o cero si el kernel no pudo poner las suyas.
static mut ROOT: u64 = 0;

pub fn root() -> u64 {
    unsafe { ROOT }
}

/// El bit de CR4 que dice que las tablas tienen cinco niveles, si esta puesto.
pub fn levels_bit() -> u64 {
    let cr4: u64;
    unsafe { core::arch::asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack)) };
    cr4 & (1 << 12)
}

/// Deja a un nucleo recien arrancado con la misma maquina que ve el de arranque.
///
/// Un nucleo viene de su reset con casi todo apagado, y el de arranque no lo
/// nota porque a el se lo prendio el firmware. Aca faltaba SSE: la primera
/// instruccion de coma flotante de un agente era invalida en un nucleo reclamado
/// y andaba en el otro. Es el mismo bug que en ARM costo encontrar con
/// `CPACR_EL1`.
///
/// # Safety
///
/// Una vez por nucleo, con `install` ya hecho en el de arranque.
pub unsafe fn join() {
    let root = ROOT;
    core::arch::asm!("mov cr3, {}", in(reg) root, options(nostack, preserves_flags));

    let mut cr0: u64;
    core::arch::asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack));
    // Que las de coma flotante se ejecuten de verdad (bit 2 en cero, bit 1 en
    // uno), y que la escritura respete los permisos tambien para el kernel.
    // Y con cache: del reset sale apagada (bits 29 y 30).
    cr0 = (cr0 & !(1 << 2 | 1 << 29 | 1 << 30)) | 1 << 1 | 1 << 16;
    core::arch::asm!("mov cr0, {}", in(reg) cr0, options(nostack));

    let mut cr4: u64;
    core::arch::asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack));
    // Que el sistema sabe de SSE y de sus excepciones.
    cr4 |= 1 << 9 | 1 << 10;
    core::arch::asm!("mov cr4, {}", in(reg) cr4, options(nostack));

    enable_smep();
}

/// Olvida todas las traducciones de **este** nucleo.
///
/// # Safety
///
/// Ninguna: se vuelve a cargar la raiz que ya estaba.
pub unsafe fn forget_translations() {
    let root: u64;
    core::arch::asm!("mov {}, cr3", out(reg) root, options(nomem, nostack, preserves_flags));
    core::arch::asm!("mov cr3, {}", in(reg) root, options(nostack, preserves_flags));
}

/// Prende SMEP si el CPU lo tiene.
///
/// Si no lo tiene, no se puede hacer nada: la memoria marcada para el agente
/// sigue siendo ejecutable con privilegio. Eso no rompe nada —el agente igual
/// no puede enmascarar interrupciones, que es el punto de D27— pero conviene
/// saber que la separacion es mas floja en esa maquina.
///
/// # Safety
///
/// Ninguna pagina puede estar marcada para el agente todavia, o el kernel
/// dejaria de poder ejecutar la suya.
unsafe fn enable_smep() -> bool {
    use core::arch::x86_64::__cpuid_count;

    // Hoja 7, subhoja 0, bit 7 de EBX.
    if __cpuid_count(0, 0).eax < 7 {
        return false;
    }
    if __cpuid_count(7, 0).ebx & (1 << 7) == 0 {
        return false;
    }

    let mut cr4: u64;
    core::arch::asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack));
    cr4 |= 1 << 20;
    core::arch::asm!("mov cr4, {}", in(reg) cr4, options(nostack));

    // Se relee: pedirle algo al CPU y no comprobarlo es suponer.
    core::arch::asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack));
    cr4 & (1 << 20) != 0
}

/// Pregunta si el CPU soporta paginas de 1 GiB.
///
/// No se da por sentado: es una extension, y un CPU viejo o un modelo de QEMU
/// austero no la tiene. Si faltara y se armaran las tablas igual, el bit PS se
/// interpretaria como parte de una direccion y el salto seria a la nada.
fn has_1gib_pages() -> bool {
    use core::arch::x86_64::__cpuid;

    // Primero hay que preguntar si existen las hojas extendidas: pedir una que
    // no existe devuelve basura de otra hoja, no un cero.
    if __cpuid(0x8000_0000).eax < 0x8000_0001 {
        return false;
    }
    __cpuid(0x8000_0001).edx & (1 << 26) != 0
}

/// El bit que hace a una pagina alcanzable desde el nivel sin privilegio.
///
/// **Y por eso mismo deja de ser ejecutable por el kernel**: eso es SMEP, una
/// funcion del CPU que el firmware suele prender. Una pagina es del agente o la
/// ejecuta el kernel, nunca las dos — la misma regla que aarch64 tiene metida en
/// el modelo de permisos.
const USER: u64 = 1 << 2;

/// Marca un rango como alcanzable, o no, desde el nivel sin privilegio.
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

    let pdpt = &mut *core::ptr::addr_of_mut!(PDPT);
    let pd = &mut *core::ptr::addr_of_mut!(PD);

    // Primero que se pueda **todo**, y despues hacerlo: un rango que cruza a un
    // pedazo sin partir quedaba marcado hasta la mitad.
    for gib in start / paging::GIB..(start + bytes).div_ceil(paging::GIB) {
        let entry = pdpt[(gib / ENTRIES as u64) as usize].0[(gib % ENTRIES as u64) as usize];
        if entry & PRESENT == 0 || entry & HUGE != 0 {
            return Err("that chunk stayed a whole block");
        }
    }

    let mut addr = start;
    while addr < start + bytes {
        let gib = addr / paging::GIB;
        // Encontrar la tabla de bloques que cuelga de esa entrada.
        let which = (gib / ENTRIES as u64) as usize;
        let entry = pdpt[which].0[(gib % ENTRIES as u64) as usize];
        let table_addr = entry & 0x000F_FFFF_FFFF_F000;

        let index = ((addr % paging::GIB) / paging::BLOCK) as usize;
        let table = pd
            .iter_mut()
            .find(|t| core::ptr::addr_of!(**t) as u64 == table_addr)
            .ok_or("the block table was not found")?;

        if user {
            table.0[index] |= USER;
        } else {
            table.0[index] &= !USER;
        }
        addr += paging::BLOCK;
    }

    // Lo que el CPU se acuerde de antes ya no vale. Recargar la raiz vacia el
    // recuerdo entero: mas caro que borrar entrada por entrada, pero esto pasa
    // al reclamar memoria y no en un camino caliente.
    forget_translations();
    Ok(())
}
