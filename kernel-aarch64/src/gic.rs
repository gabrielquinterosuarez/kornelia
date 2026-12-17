//! El controlador de interrupciones de ARM, en las dos versiones que hay.
//!
//! # Que cambia entre la 2 y la 3
//!
//! Hacen lo mismo y se les habla distinto:
//!
//! - En la **2**, la parte que mira cada nucleo son registros en memoria (GICC).
//!   En la **3** son registros del procesador: se leen con una instruccion.
//! - En la 2, los nucleos se nombran con una mascara de ocho bits, asi que no
//!   puede haber mas de ocho. En la 3 se los nombra con su identificador.
//! - En la 3 aparece el **redistribuidor**, uno por nucleo, que se queda con todo
//!   lo que es privado de cada uno: los timbres de nucleo a nucleo y el reloj.
//!
//! Elegir cual usar no es del kernel: lo dice la maquina (P4).
//!
//! # El segundo timbre
//!
//! En la 3 las interrupciones se reparten en dos grupos, y **cada grupo entra por
//! una linea distinta**: el 1 por IRQ y el 0 por FIQ. Son dos mascaras, asi que
//! codigo que tapo una sigue oyendo la otra. Por el 0 van las dos que cortan lo
//! que corre: el plazo, y el pedido de otro nucleo. Es lo que en x86_64 hace el
//! NMI.
//!
//! En la 2 no se puede. Los grupos estan, pero reconocer una interrupcion del otro
//! grupo pide registros que solo trae un GIC con extensiones de seguridad. Y en
//! una 3 que reparte los grupos entre dos mundos, el 0 es del otro. Se pregunta, y
//! se contesta lo que haya.

use kernel_core::acpi::{Interrupts, Span};
use kernel_core::channel::Doorbell;

// --- Distribuidor -----------------------------------------------------------
const GICD_CTLR: u64 = 0x000;
/// Que sabe hacer: cuantas lineas tiene.
const GICD_TYPER: u64 = 0x004;
/// De que grupo es cada interrupcion: un bit por cada una.
const IGROUPR: u64 = 0x080;
/// Habilitar, callar y marcar pendiente: un bit por interrupcion.
const ISENABLER: u64 = 0x100;
const ICENABLER: u64 = 0x180;
const ISPENDR: u64 = 0x200;
const ICPENDR: u64 = 0x280;
/// Prioridad: un byte por interrupcion. **Mas chico es mas prioritario.**
const IPRIORITYR: u64 = 0x400;
/// En la 2, a que nucleos va: un byte por interrupcion, un bit por nucleo.
const GICD_ITARGETSR: u64 = 0x800;
/// Como se dispara cada una: por flanco o por nivel. Dos bits cada una.
const ICFGR: u64 = 0xC00;
/// En la 2, donde se dispara una interrupcion de nucleo a nucleo.
const GICD_SGIR: u64 = 0xF00;
/// En la 3, a que nucleo va cada una: ocho bytes, con su identificador.
const GICD_IROUTER: u64 = 0x6000;

/// Bits de GICD_CTLR en la 3: los dos grupos, nombrar nucleos por identificador,
/// que los grupos sean de un solo mundo, y "todavia estoy aplicando lo que me
/// pediste".
const CTLR_GROUPS: u32 = 0b11;
const CTLR_AFFINITY: u32 = 1 << 4;
const CTLR_ONE_WORLD: u32 = 1 << 6;
const CTLR_BUSY: u32 = 1 << 31;

// --- Interfaz de nucleo de la 2 ---------------------------------------------
const GICC_CTLR: u64 = 0x000;
/// Umbral de prioridad: solo pasan las mas prioritarias que este numero.
const GICC_PMR: u64 = 0x004;
/// Que parte de la prioridad decide si una puede entrar **encima** de otra.
///
/// Se pone en cero: que decida toda. El firmware la deja en siete, que es "ninguna
/// entra encima de ninguna", y con eso el reloj que corta a un handler colgado
/// esperaba a que el handler terminara.
const GICC_BPR: u64 = 0x008;
/// Leerlo es preguntar "que timbre sono", y a la vez reconocerlo.
const GICC_IAR: u64 = 0x00C;
/// Escribirlo es decir "ya atendi".
const GICC_EOIR: u64 = 0x010;

// --- Redistribuidor de la 3 -------------------------------------------------
/// De quien es, y si es el ultimo del tramo.
const GICR_TYPER: u64 = 0x008;
/// Si esta dormido. Arranca asi, y dormido no entrega nada.
const GICR_WAKER: u64 = 0x014;
/// Lo privado del nucleo vive en la segunda mitad, con los mismos registros que el
/// distribuidor.
const GICR_PRIVATE: u64 = 0x1_0000;

/// El umbral: que pase todo salvo lo menos prioritario.
const THRESHOLD: u32 = 0xF0;

/// Del 1020 al 1023 no son interrupciones: son formas de decir que no hay ninguna
/// para dar. Mas arriba si, desde el 8192: son las que llegan por escritura.
const NOT_AN_INTERRUPT: core::ops::RangeInclusive<u32> = 1020..=1023;

static mut GICD: u64 = 0;
static mut GICC: u64 = 0;
static mut VERSION: u32 = 0;
/// Si esta maquina entrega el grupo 0 por la otra linea.
static mut SECOND_LINE: bool = false;
static mut REGIONS: &[Span] = &[];

/// Lo que hace falta saber de cada nucleo para hablarle: su identificador, y con
/// que se lo nombra. En la 2 es su bit; en la 3, donde esta su redistribuidor.
///
/// **El identificador y el bit no son el mismo numero.** Coinciden en la maquina
/// de prueba; en una con varios grupos de nucleos el identificador trae el grupo
/// en otros bits, y avisarle al "nucleo 256" no le avisaba a nadie.
static mut CORES: [(u64, u64); crate::percpu::SLOTS] = [(0, 0); crate::percpu::SLOTS];

pub unsafe fn read32(at: u64) -> u32 {
    core::ptr::read_volatile(at as *const u32)
}
pub unsafe fn write32(at: u64, v: u32) {
    core::ptr::write_volatile(at as *mut u32, v);
}
pub unsafe fn read64(at: u64) -> u64 {
    core::ptr::read_volatile(at as *const u64)
}
pub unsafe fn write64(at: u64, v: u64) {
    core::ptr::write_volatile(at as *mut u64, v);
}

pub fn is_on() -> bool {
    unsafe { GICD != 0 }
}

/// Si hay una linea que la mascara comun no tapa.
pub fn has_second_line() -> bool {
    unsafe { SECOND_LINE }
}

/// Espera a que se apague un bit. El controlador aplica las cosas a su ritmo, y
/// seguir sin esperar es programar sobre algo que todavia no ocurrio.
pub unsafe fn settle(at: u64, busy: u32, want: u32) -> bool {
    for _ in 0..1_000_000 {
        if read32(at) & busy == want {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

/// Enciende el controlador, y la parte de este nucleo.
///
/// # Safety
///
/// Las tablas de paginas tienen que estar puestas.
pub unsafe fn install(gic: &Interrupts) -> Result<(), &'static str> {
    if gic.version < 3 {
        if gic.cpu_interface == 0 {
            return Err("the machine does not report the GIC core interface");
        }
        GICC = gic.cpu_interface;
        VERSION = 2;
        start_core(gic.address)?;
        write32(gic.address + GICD_CTLR, 1);
        GICD = gic.address;
        return Ok(());
    }

    if gic.redistributors.is_empty() {
        return Err("the machine does not report the GIC redistributors");
    }
    // Pueden caer fuera del mapa, sobre todo en una maquina con muchos nucleos.
    crate::paging::map_device(gic.address, 0x1_0000)?;
    for r in gic.redistributors {
        crate::paging::map_device(r.base, r.bytes)?;
    }
    REGIONS = gic.redistributors;
    VERSION = 3;

    // Apagado para configurarlo: cambiar como se nombran los nucleos con un grupo
    // prendido no esta permitido.
    let ctlr = gic.address + GICD_CTLR;
    write32(ctlr, read32(ctlr) & !CTLR_GROUPS);
    settle(ctlr, CTLR_BUSY, 0);
    write32(ctlr, read32(ctlr) | CTLR_AFFINITY);
    settle(ctlr, CTLR_BUSY, 0);

    // La otra linea esta si los grupos son de un solo mundo. Y sin nadie arriba: un
    // EL3 puede quedarse con el grupo 0 para el, y tocarlo seria un fault.
    let el3 = feature_register() >> 12 & 0xF;
    SECOND_LINE = read32(ctlr) & CTLR_ONE_WORLD != 0 && el3 == 0;

    start_core(gic.address)?;
    write32(ctlr, read32(ctlr) | CTLR_GROUPS);
    settle(ctlr, CTLR_BUSY, 0);
    GICD = gic.address;
    Ok(())
}

/// Enciende la parte de **este** nucleo. La del de arranque no dice nada de las de
/// los demas.
///
/// # Safety
///
/// Corre en el nucleo que se enciende, con su bloque privado ya puesto.
pub unsafe fn install_core() -> Result<(), &'static str> {
    if GICD == 0 {
        return Err("the GIC is not on yet");
    }
    start_core(GICD)
}

unsafe fn start_core(distributor: u64) -> Result<(), &'static str> {
    let me = crate::smp::this_core();
    let name = if VERSION == 2 {
        write32(GICC + GICC_PMR, THRESHOLD);
        write32(GICC + GICC_BPR, 0);
        write32(GICC + GICC_CTLR, 1);
        // Los primeros registros de destino son de solo lectura y contestan
        // justamente cual es el bit de quien pregunta.
        read32(distributor + GICD_ITARGETSR) as u64 & 0xFF
    } else {
        let frame = my_redistributor(me).ok_or("this core has no GIC redistributor")?;
        // Despertarlo, y esperar a que conteste que esta despierto.
        let waker = frame + GICR_WAKER;
        write32(waker, read32(waker) & !0b10);
        if !settle(waker, 0b100, 0) {
            return Err("the GIC redistributor does not wake up");
        }
        // Todo lo privado al grupo 1 y callado: lo que haya quedado prendido de
        // antes no es nuestro.
        write32(frame + GICR_PRIVATE + ICENABLER, u32::MAX);
        write32(frame + GICR_PRIVATE + IGROUPR, u32::MAX);

        // Y la interfaz, que aca son registros del procesador. Hay que pedirla: si
        // no queda prendida, los de abajo no existen.
        let on: u64;
        core::arch::asm!(
            "mrs {t}, S3_0_C12_C12_5",      // ICC_SRE_EL1
            "orr {t}, {t}, #1",
            "msr S3_0_C12_C12_5, {t}",
            "isb",
            "mrs {t}, S3_0_C12_C12_5",
            t = out(reg) on,
            options(nomem, nostack, preserves_flags),
        );
        if on & 1 == 0 {
            return Err("this core does not offer the GICv3 registers");
        }
        core::arch::asm!(
            "msr S3_0_C4_C6_0, {pmr}",      // ICC_PMR_EL1: el umbral
            "msr S3_0_C12_C12_4, xzr",      // ICC_CTLR_EL1: avisar y bajar, juntos
            "msr S3_0_C12_C12_3, xzr",      // ICC_BPR1_EL1: ver GICC_BPR
            "msr S3_0_C12_C12_7, {one}",    // ICC_IGRPEN1_EL1
            "isb",
            pmr = in(reg) THRESHOLD as u64,
            one = in(reg) 1u64,
            options(nomem, nostack, preserves_flags),
        );
        if SECOND_LINE {
            core::arch::asm!(
                "msr S3_0_C12_C8_3, xzr",    // ICC_BPR0_EL1
                "msr S3_0_C12_C12_6, {one}", // ICC_IGRPEN0_EL1
                "isb",
                one = in(reg) 1u64,
                options(nomem, nostack, preserves_flags),
            );
        }
        frame
    };
    (*core::ptr::addr_of_mut!(CORES))[crate::percpu::slot()] = (me, name);
    Ok(())
}

/// Cual de todos los redistribuidores es el de ese nucleo. Cada uno dice de quien
/// es; el orden no significa nada.
unsafe fn my_redistributor(id: u64) -> Option<u64> {
    let want = affinity(id);
    for region in REGIONS {
        let mut at = region.base;
        while at + 0x2_0000 <= region.base + region.bytes {
            let typer = read64(at + GICR_TYPER);
            if typer >> 32 == want {
                return Some(at);
            }
            // Bit 4: es el ultimo. Bit 1: ocupa el doble, por ser de una version 4.
            if typer & (1 << 4) != 0 {
                break;
            }
            at += if typer & 0b10 != 0 { 0x4_0000 } else { 0x2_0000 };
        }
    }
    None
}

/// El identificador con sus cuatro partes pegadas, que es como lo guarda el
/// redistribuidor. En el registro del procesador, la de arriba va aparte.
fn affinity(id: u64) -> u64 {
    id & 0x00FF_FFFF | (id >> 32 & 0xFF) << 24
}

/// El redistribuidor del nucleo que esta corriendo.
pub unsafe fn this_redistributor() -> u64 {
    (*core::ptr::addr_of!(CORES))[crate::percpu::slot()].1
}

pub fn version() -> u32 {
    unsafe { VERSION }
}

/// En que bloque de registros vive una interrupcion: las 32 de abajo son de cada
/// nucleo, y en la 3 eso es su redistribuidor.
unsafe fn home(interrupt: u32) -> u64 {
    if VERSION == 3 && interrupt < 32 {
        this_redistributor() + GICR_PRIVATE
    } else {
        GICD
    }
}

/// Donde esta el registro de un bit por interrupcion que le toca a esta.
unsafe fn bit_of(reg: u64, interrupt: u32) -> (u64, u32) {
    (home(interrupt) + reg + (interrupt as u64 / 32) * 4, 1 << (interrupt % 32))
}

/// Deja una interrupcion lista para entregarse **en este nucleo**.
///
/// # Safety
///
/// Tiene que haber quien la atienda: puede sonar enseguida.
pub unsafe fn enable(interrupt: u32, priority: u8) {
    if VERSION == 3 {
        let (at, bit) = bit_of(IGROUPR, interrupt);
        write32(at, read32(at) | bit);
        if interrupt >= 32 {
            // Los bits del identificador van en el mismo lugar que en el registro
            // del procesador. El 31 en cero es "a este y no a cualquiera".
            write64(GICD + GICD_IROUTER + interrupt as u64 * 8, crate::smp::this_core());
        }
    } else if interrupt >= 32 {
        let mine = read32(GICD + GICD_ITARGETSR) as u8;
        core::ptr::write_volatile((GICD + GICD_ITARGETSR + interrupt as u64) as *mut u8, mine);
    }
    turn_on(interrupt, priority);
}

/// Lo mismo, pero por la linea que la mascara comun no tapa. Solo las privadas.
///
/// # Safety
///
/// `has_second_line` tiene que haber dicho que si.
pub unsafe fn enable_on_second_line(interrupt: u32, priority: u8) {
    let (at, bit) = bit_of(IGROUPR, interrupt);
    write32(at, read32(at) & !bit);
    turn_on(interrupt, priority);
}

unsafe fn turn_on(interrupt: u32, priority: u8) {
    let at = home(interrupt) + IPRIORITYR + interrupt as u64;
    core::ptr::write_volatile(at as *mut u8, priority);
    let (at, bit) = bit_of(ISENABLER, interrupt);
    write32(at, bit);
}

/// Calla una interrupcion.
///
/// # Safety
///
/// El controlador tiene que estar encendido.
pub unsafe fn silence(interrupt: u32) {
    let (at, bit) = bit_of(ICENABLER, interrupt);
    write32(at, bit);
}

/// Olvida que sono.
///
/// # Safety
///
/// El controlador tiene que estar encendido.
pub unsafe fn forget_pending(interrupt: u32) {
    let (at, bit) = bit_of(ICPENDR, interrupt);
    write32(at, bit);
}

/// Que se dispare por flanco y no por nivel.
///
/// # Safety
///
/// Antes de habilitarla.
pub unsafe fn on_edge(interrupt: u32) {
    let at = home(interrupt) + ICFGR + (interrupt as u64 / 16) * 4;
    let shift = (interrupt % 16) * 2;
    write32(at, (read32(at) & !(0b11 << shift)) | (0b10 << shift));
}

/// Cuantas interrupciones hay. A una que no existe se le puede escribir sin que se
/// queje, y no suena nunca.
pub unsafe fn lines() -> u32 {
    (((read32(GICD + GICD_TYPER) & 0x1F) + 1) * 32).min(*NOT_AN_INTERRUPT.start())
}

/// Que sono. Leerlo ya es reconocerla; lo que devuelve es lo que hay que pasarle a
/// `finish`.
pub unsafe fn acknowledge() -> Option<u32> {
    let which = if VERSION == 3 {
        let v: u64;
        // ICC_IAR1_EL1. La barrera es para que lo que siga no se adelante.
        core::arch::asm!("mrs {}, S3_0_C12_C12_0", "dsb sy", out(reg) v,
                         options(nostack, preserves_flags));
        v as u32
    } else {
        read32(GICC + GICC_IAR)
    };
    (!NOT_AN_INTERRUPT.contains(&number(which))).then_some(which)
}

/// El numero de la interrupcion. En la 2 el resto de los bits dicen quien llamo.
pub fn number(which: u32) -> u32 {
    if version() == 3 { which & 0xFF_FFFF } else { which & 0x3FF }
}

/// "Ya atendi".
pub unsafe fn finish(which: u32) {
    if VERSION == 3 {
        // ICC_EOIR1_EL1. Antes, que lo que se atendio se vea.
        core::arch::asm!("dsb sy", "msr S3_0_C12_C12_1, {}", "isb", in(reg) which as u64,
                         options(nostack, preserves_flags));
    } else {
        write32(GICC + GICC_EOIR, which);
    }
}

/// Lo mismo que las dos de arriba, para la otra linea.
pub unsafe fn acknowledge_second_line() -> Option<u32> {
    if !SECOND_LINE {
        return None;
    }
    let v: u64;
    core::arch::asm!("mrs {}, S3_0_C12_C8_0", "dsb sy", out(reg) v, // ICC_IAR0_EL1
                     options(nostack, preserves_flags));
    (!NOT_AN_INTERRUPT.contains(&(v as u32))).then_some(v as u32)
}
pub unsafe fn finish_second_line(which: u32) {
    core::arch::asm!("dsb sy", "msr S3_0_C12_C8_1, {}", "isb", in(reg) which as u64, // ICC_EOIR0
                     options(nostack, preserves_flags));
}

/// Le toca un timbre a otro nucleo. `false` si no se sabe quien es.
///
/// # Safety
///
/// El controlador tiene que estar encendido en los dos.
pub unsafe fn ring(id: u64, bell: u32, second_line: bool) -> bool {
    let cores = &*core::ptr::addr_of!(CORES);
    let Some((_, name)) = cores.iter().find(|(i, name)| *i == id && *name != 0) else {
        return false;
    };
    // Lo que se dejo en el buzon tiene que verse **antes** de que suene. Sin esto el
    // nucleo puede despertar, no ver nada, y volver a dormirse con el trabajo puesto.
    core::arch::asm!("dsb sy", options(nostack, preserves_flags));
    if VERSION == 2 {
        // El envio lleva una mascara de nucleos en los bits 23-16, no un numero.
        write32(GICD + GICD_SGIR, (*name as u32) << 16 | bell);
        return true;
    }
    // El identificador, partido en sus cuatro partes: las tres de arriba nombran al
    // grupo de nucleos, y de la de abajo va un bit dentro de una tanda de dieciseis.
    let part = |n: u32| id >> n & 0xFF;
    let value = 1 << (part(0) % 16)
        | part(8) << 16
        | (bell as u64) << 24
        | part(16) << 32
        | (part(0) / 16) << 44
        | part(32) << 48;
    if second_line {
        // ICC_SGI0R_EL1
        core::arch::asm!("msr S3_0_C12_C11_7, {}", "isb", in(reg) value,
                         options(nostack, preserves_flags));
    } else {
        // ICC_SGI1R_EL1
        core::arch::asm!("msr S3_0_C12_C11_5, {}", "isb", in(reg) value,
                         options(nostack, preserves_flags));
    }
    true
}

/// La escritura que hace sonar una interrupcion **en este nucleo**, sin que el
/// aparato hable. El controlador no distingue una cosa de la otra.
///
/// Sirve tambien para el timbre del buzon: en la 3 un nucleo le avisa a otro con un
/// registro del procesador, y el acuerdo de D28 son escrituras. Marcarla pendiente
/// en el redistribuidor de este nucleo es lo mismo, y es memoria.
///
/// # Safety
///
/// El controlador tiene que estar encendido.
pub unsafe fn how_to_ring(interrupt: u32) -> Doorbell {
    let write = if VERSION == 2 && interrupt < 16 {
        // Las de nucleo a nucleo en la 2 se disparan por otro registro: los bits de
        // arriba dicen a que nucleos, los de abajo que numero de timbre.
        let mine = read32(GICD + GICD_ITARGETSR) as u64 & 0xFF;
        (GICD + GICD_SGIR, mine << 16 | interrupt as u64, 4)
    } else {
        let (at, bit) = bit_of(ISPENDR, interrupt);
        (at, bit as u64, 4)
    };
    Doorbell { writes: [write, (0, 0, 0)], count: 1, id: interrupt, ..Doorbell::blank() }
}

/// Que niveles y que extensiones trae este procesador.
pub fn feature_register() -> u64 {
    let v: u64;
    unsafe {
        core::arch::asm!("mrs {}, id_aa64pfr0_el1", out(reg) v,
                         options(nomem, nostack, preserves_flags))
    };
    v
}
