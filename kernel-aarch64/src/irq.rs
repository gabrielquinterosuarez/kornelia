//! El timbre del cable serie en aarch64.
//!
//! # Las dos mitades del GIC
//!
//! Igual que el APIC de x86, el controlador de ARM viene en dos partes:
//!
//! - El **distribuidor** (GICD), uno por maquina: recibe los cables de los
//!   aparatos, decide a que nucleo va cada uno y con que prioridad.
//! - La **interfaz de nucleo** (GICC), una por nucleo: es donde el nucleo
//!   pregunta "que timbre sono" y donde dice "ya atendi".
//!
//! Las dos direcciones salen de la MADT, que ya leemos.
//!
//! # Como se duerme sin perder un despertador
//!
//! En ARM, `wfi` despierta con una interrupcion pendiente **aunque este
//! enmascarada**. El bucle del protocolo corre con los timbres cerrados, duerme,
//! y recien al despertar los abre un instante para que el hardware entre a la
//! tabla y se atienda lo que haya. Asi no existe el hueco entre "no hay nada" y
//! "me duermo".

use crate::vectors::Frame;
use kernel_core::acpi::Hardware;

// --- Distribuidor -----------------------------------------------------------
/// Encender el distribuidor.
const GICD_CTLR: u64 = 0x000;
/// Habilitar una interrupcion: un bit por interrupcion.
const GICD_ISENABLER: u64 = 0x100;
/// Prioridad: un byte por interrupcion. **Mas chico es mas prioritario.**
const GICD_IPRIORITYR: u64 = 0x400;
/// A que nucleos va: un byte por interrupcion, un bit por nucleo.
const GICD_ITARGETSR: u64 = 0x800;

// --- Interfaz de nucleo -----------------------------------------------------
/// Encender la interfaz.
const GICC_CTLR: u64 = 0x000;
/// Umbral de prioridad: solo pasan las mas prioritarias que este numero.
const GICC_PMR: u64 = 0x004;
/// Leerlo es preguntar "que timbre sono", y a la vez reconocerlo.
const GICC_IAR: u64 = 0x00C;
/// Escribirlo es decir "ya atendi".
const GICC_EOIR: u64 = 0x010;

/// La prioridad del cable serie: la mas alta que hay.
///
/// Es a proposito y es la contracara del timbre que va a tener el agente. Por
/// mas que el agente inunde de llamadas, el cordon umbilical pasa primero — y
/// eso lo hace cumplir el silicio del GIC, no una decision del kernel (D17, P6).
const SERIAL_PRIORITY: u8 = 0x00;

/// El numero de timbre del buzon del agente.
///
/// Del 0 al 15 son las que un nucleo se manda a otro. La 8 esta libre.
const SGI_MAILBOX: u32 = 8;

/// Y el que usa el nucleo del protocolo para despertar a un nucleo reclamado
/// que esta durmiendo esperando trabajo.
const SGI_WAKE: u32 = 9;

/// El aviso del reloj de este nucleo, que es lo que hace cumplir el plazo que el
/// agente declara en `exec`.
///
/// En aarch64 no hay que programar ningun aparato aparte: el contador generico
/// **ya trae comparador**, y avisa por una interrupcion privada de cada nucleo.
/// La numeracion las pone despues de los dieciseis SGI, y el temporizador fisico
/// no seguro es la catorce: 16 + 14.
const PPI_TIMER: u32 = 30;

/// La prioridad del buzon: **mas baja que la del cable** (numero mas grande).
/// Por mas que el agente inunde de llamadas, el cordon pasa primero (D17, P6).
const MAILBOX_PRIORITY: u8 = 0x80;

/// Donde se dispara una interrupcion de nucleo a nucleo.
const GICD_SGIR: u64 = 0xF00;

/// Del 1020 para arriba no son interrupciones: son formas de decir que no hay
/// ninguna para dar. El 1023 es "nada", y el 1022 "hay una, pero no es para vos".
const NOT_AN_INTERRUPT: u32 = 1020;

/// Que sabe hacer el distribuidor: cuantas lineas tiene.
const GICD_TYPER: u64 = 0x004;
/// Callar una interrupcion.
const GICD_ICENABLER: u64 = 0x180;

static mut GICD: u64 = 0;
static mut GICC: u64 = 0;
static mut CABLE: u32 = 0;

unsafe fn read_reg(base: u64, reg: u64) -> u32 {
    core::ptr::read_volatile((base + reg) as *const u32)
}
unsafe fn write_reg(base: u64, reg: u64, v: u32) {
    core::ptr::write_volatile((base + reg) as *mut u32, v);
}
unsafe fn write_byte(base: u64, reg: u64, v: u8) {
    core::ptr::write_volatile((base + reg) as *mut u8, v);
}

/// Con que bit nombra el GIC a cada nucleo, junto con el numero que le da la
/// maquina.
///
/// **No son el mismo numero.** Coinciden en la maquina de prueba; en una con
/// varios grupos de nucleos el identificador trae el grupo en otros bits, y
/// avisarle al "nucleo 256" no le avisaba a nadie.
static mut INTERFACES: [(u64, u8); crate::percpu::SLOTS] = [(0, 0); crate::percpu::SLOTS];

/// Que bit es el de **este** nucleo. Los primeros registros de destino son de
/// solo lectura y contestan justamente eso.
unsafe fn my_interface() -> u8 {
    core::ptr::read_volatile((GICD + GICD_ITARGETSR) as *const u32) as u8
}

unsafe fn note_interface() {
    let mask = my_interface();
    (*core::ptr::addr_of_mut!(INTERFACES))[crate::percpu::slot()] =
        (crate::smp::this_core(), mask);
}

/// Programa el timbre del cable serie y lo enciende.
///
/// # Safety
///
/// Las tablas de paginas tienen que estar puestas.
pub unsafe fn install(hw: &Hardware) -> Result<u8, &'static str> {
    let Some(gic) = hw.interrupts.filter(|i| i.kind == "gic") else {
        return Err("the machine does not report a GIC");
    };
    // La version 3 se maneja por registros del sistema y no por memoria: es otro
    // driver. Hablarle como a una 2 no falla, no hace nada — y el kernel se
    // dormia esperando un timbre que no iba a sonar. Sin timbres el bucle
    // pregunta, que gasta un nucleo pero contesta.
    if gic.version >= 3 {
        return Err("this kernel only drives the GICv2 interface");
    }
    if gic.cpu_interface == 0 {
        return Err("the machine does not report the GIC core interface");
    }
    let Some(serial) = hw.serial else {
        return Err("the machine does not report where the serial port is");
    };
    if serial.gsi == 0 {
        return Err("the machine does not report which interrupt the serial raises");
    }

    GICD = gic.address;
    GICC = gic.cpu_interface;
    CABLE = serial.gsi;
    note_interface();

    // Encender el distribuidor y la interfaz de este nucleo.
    write_reg(GICD, GICD_CTLR, 1);
    write_reg(GICC, GICC_PMR, 0xF0); // que pase todo salvo lo menos prioritario
    write_reg(GICC, GICC_CTLR, 1);

    let n = serial.gsi;

    // Prioridad, y a que nucleo va. El byte de destino es una mascara de
    // nucleos: el bit 0 es el primero.
    write_byte(GICD, GICD_IPRIORITYR + n as u64, SERIAL_PRIORITY);
    write_byte(GICD, GICD_ITARGETSR + n as u64, my_interface());

    // Habilitarla: un bit por interrupcion, de a 32 por registro.
    write_reg(GICD, GICD_ISENABLER + (n as u64 / 32) * 4, 1 << (n % 32));

    // Y decirle al UART que levante la mano cuando llegue un byte.
    crate::uart::enable_rx_interrupt();

    Ok(n as u8)
}

/// Atiende todos los timbres que haya sonado.
///
/// Lo llama el handler de la tabla de vectores. Se llama tambien desde `sleep`
/// para el caso en que el timbre llego con la atencion cerrada: ahi el hardware
/// no salta a la tabla, la interrupcion queda pendiente, y hay que ir a buscarla.
///
/// # Safety
///
/// Solo desde el nucleo que atiende, y sin reentrar.
pub unsafe fn dispatch(m: &mut Frame) {
    if GICC == 0 {
        return;
    }
    // Preguntar que sono. Leer el registro ya es reconocer la interrupcion.
    loop {
        let which = read_reg(GICC, GICC_IAR);
        let id = which & 0x3FF;
        if id >= NOT_AN_INTERRUPT {
            break;
        }
        if id == SGI_WAKE {
                // Despertar es no hacer nada: el trabajo ya estaba en el buzon
                // antes de que sonara, y quien duerme lo mira al despertarse.
                //
                // Pero el mismo timbre sirve para lo contrario: cortar lo que
                // corre aca. Es el unico momento en que se puede, porque desde
                // otro nucleo no se puede desviar la ejecucion de este — solo
                // pedirle que se desvie solo.
            if crate::percpu::armed() != 0
                && kernel_core::work::take_cancel(crate::percpu::slot())
            {
                cut(m);
            }
        } else if id == PPI_TIMER {
                // Vencio el plazo que el agente declaro para su codigo. Se corta
                // con el mismo desvio que un fault: es la unica forma de
                // recuperar el nucleo que atiende el protocolo, porque el que
                // tendria que mirar el reloj es justamente el que se colgo.
            deadline_expired(m);
        } else if id == SGI_MAILBOX {
                // Solo despierta. El trabajo lo hace el bucle.
            kernel_core::channel::rang();
        } else if id == CABLE {
                // Vaciar la cola del UART: si quedara un byte, el timbre
                // volveria a sonar de inmediato.
            crate::uart::clear_rx_interrupt();
            while let Some(b) = crate::uart::read_byte() {
                kernel_core::serial::push(b);
            }
        } else if let Some(slot) = kernel_core::handlers::slot_of(id) {
                // Un aparato del agente. El prologo y el epilogo que D9 dice
                // que pone el kernel son, aca, este mismo camino: los registros
                // ya estan a salvo porque esto es una llamada normal.
                //
                // Y con red (P5): su fault llegaba al mismo lugar que uno del
                // kernel y detenia la maquina. Ahora queda anotado, y a ese
                // handler no se lo llama mas.
            if let Some(h) = kernel_core::handlers::at(slot) {
                kernel_core::handlers::served(slot);
                if h.fault.is_none() && !crate::guarded::call(h.entry) {
                    let (cause, pc) = crate::vectors::last()
                        .map(|f| (f.cause, f.pc))
                        .unwrap_or((kernel_core::fault::Cause::Unknown, 0));
                    kernel_core::handlers::failed(slot, cause, pc);
                    silence(id);
                }
            }
        } else {
                // No es de nadie: quedo prendida de antes, o acaba de perder a
                // su dueno. Si no se la calla y la linea sigue en alto, vuelve a
                // entrar apenas se conteste, para siempre.
            silence(id);
        }
        // "Ya atendi", con el mismo numero que vino.
        write_reg(GICC, GICC_EOIR, which);
    }
}

/// Duerme hasta que suene algun timbre.
///
/// El bucle corre con la atencion cerrada, para que no se pierda un despertador
/// entre "no hay nada" y "me duermo". `wfi` despierta con una interrupcion
/// pendiente **aunque este cerrada**, y eso es lo que hace que ese hueco no
/// exista.
///
/// Al volver se abre y se cierra la atencion: en esa rendija el hardware salta a
/// la tabla y atiende lo que estaba esperando.
pub fn sleep() {
    unsafe {
        core::arch::asm!(
            "wfi",
            "msr daifclr, #2",
            // Sin esto no esta garantizado que entre: abrir y cerrar pegados
            // puede no dejarle lugar.
            "isb",
            "msr daifset, #2",
            // Sin `nomem`: lo que se atendio en el medio deja bytes en el anillo
            // del cable, y el compilador tiene que volver a mirarlo.
            options(nostack)
        );
    }
}

/// Prepara a un nucleo reclamado para que lo puedan despertar.
///
/// La interfaz de nucleo del GIC es **por nucleo**: que la del de arranque este
/// encendida no dice nada de la de este. El distribuidor, en cambio, es de toda
/// la maquina y ya lo encendio el de arranque.
///
/// # Safety
///
/// Corre en el nucleo reclamado, con su tabla de vectores ya puesta.
pub unsafe fn prepare_worker() -> Result<(), &'static str> {
    if GICC == 0 {
        return Err("the GIC is not on yet");
    }
    write_reg(GICC, GICC_PMR, 0xF0);
    write_reg(GICC, GICC_CTLR, 1);
    note_interface();

    // Los SGI son por nucleo, asi que habilitarlo aca es habilitarlo para este.
    write_byte(GICD, GICD_IPRIORITYR + SGI_WAKE as u64, MAILBOX_PRIORITY);
    write_reg(GICD, GICD_ISENABLER, 1 << SGI_WAKE);
    Ok(())
}

/// Vencio el plazo declarado: corta lo que este corriendo en este nucleo.
fn deadline_expired(m: &mut Frame) {
    // Desarmarlo primero, o vuelve a avisar en cuanto se habiliten los timbres.
    // SAFETY: es el reloj de este nucleo.
    unsafe { set_deadline(None) };
    let slot = crate::percpu::slot();
    if crate::percpu::armed() == 0 {
        // Vencio antes de que el codigo empezara. Se deja pedido, y `exec` lo
        // mira justo antes de saltar.
        kernel_core::work::ask_cancel(slot);
        return;
    }
    kernel_core::work::mark_cancelled(slot);
    cut(m);
}

/// Saca a este nucleo del codigo del agente, contando con que registros quedo.
///
/// Es el mismo desvio que hace un fault, y por el mismo motivo: con eso, un bucle
/// del que el codigo del agente no sale se convierte en una respuesta (P5).
fn cut(m: &mut Frame) {
    crate::vectors::save_cut(m);
    crate::vectors::divert(m);
}

/// Calla una interrupcion.
unsafe fn silence(interrupt: u32) {
    write_reg(GICD, GICD_ICENABLER + (interrupt as u64 / 32) * 4, 1 << (interrupt % 32));
}

/// Saca el handler de esa interrupcion.
///
/// # Safety
///
/// Tiene que haber quedado instalada.
pub unsafe fn uninstall_agent(interrupt: u32) {
    if GICD != 0 && interrupt < NOT_AN_INTERRUPT {
        silence(interrupt);
    }
}

/// Deja el handler recien subido donde lo ve el camino de instrucciones. Es lo
/// mismo que hace `exec` con el suyo, y por lo mismo: aca las dos caches no son
/// coherentes.
unsafe fn publish_handler(slot: usize) {
    let Some(h) = kernel_core::handlers::at(slot) else { return };
    let home = kernel_core::claims::all().find(|c| c.start <= h.entry && h.entry < c.end());
    if let Some(c) = home {
        crate::exec::sync_cache(c.start, c.bytes);
    }
}

/// El segundo escalon para cortar un nucleo, que en aarch64 **todavia no hay**.
///
/// La linea que la mascara comun no tapa existe: `msr daifset, #2` tapa IRQ y no
/// FIQ. Pero para que una interrupcion llegue como FIQ hay que ponerla en el
/// **Grupo 0** del GIC y prender `FIQEn`, y hoy *todas* las nuestras son del
/// Grupo 0 — prenderlo mandaria por FIQ el cable, el buzon y los handlers del
/// agente. Moverlas de grupo es un cambio de riesgo alto sobre lo unico que
/// sostiene el cordon.
///
/// Asi que devuelve `false` y el kernel lo informa, en vez de prometer un corte
/// que no va a llegar (P4). Es la misma clase de asimetria que `irq.install_raw`,
/// que solo existe en x86_64 y tambien se dice.
/// Instala el aviso de plazo. En aarch64 alcanza con habilitar su interrupcion:
/// el comparador es parte del contador que ya se lee (deuda 17).
///
/// # Safety
///
/// Despues de que la tabla de vectores y el GIC esten puestos.
/// Si el aviso de plazo quedo instalado. Lo consulta `describe`.
static mut DEADLINE_READY: bool = false;

pub fn deadline_ready() -> bool {
    unsafe { DEADLINE_READY }
}

pub unsafe fn install_deadline() -> Result<(), &'static str> {
    if GICD == 0 {
        return Err("the GIC is not on");
    }
    // Los PPI son por nucleo, asi que habilitarla aca la habilita para este.
    write_byte(GICD, GICD_IPRIORITYR + PPI_TIMER as u64, MAILBOX_PRIORITY);
    write_reg(GICD, GICD_ISENABLER, 1 << PPI_TIMER);
    DEADLINE_READY = true;
    Ok(())
}

/// Programa el aviso para ese valor del contador, o lo desarma con `None`.
///
/// # Safety
///
/// `install_deadline` tiene que haber andado.
pub unsafe fn set_deadline(at: Option<u64>) {
    match at {
        Some(when) => {
            // El comparador es absoluto: se le da el instante, no una duracion.
            core::arch::asm!("msr cntp_cval_el0, {}", in(reg) when,
                             options(nomem, nostack));
            // Bit 0: andando. Bit 1 en cero: sin enmascarar, o avisaria a nadie.
            core::arch::asm!("msr cntp_ctl_el0, {}", in(reg) 1u64,
                             options(nomem, nostack));
        }
        None => core::arch::asm!("msr cntp_ctl_el0, {}", in(reg) 0u64,
                                 options(nomem, nostack)),
    }
}

pub fn stop(_id: u64) -> bool {
    false
}

/// Despierta al nucleo que la maquina nombra con ese identificador.
///
/// El registro de envio lleva una **mascara** de nucleos destino en los bits
/// 23-16, no un numero: la que cada uno anoto al prender su interfaz.
pub fn wake(id: u64) {
    // SAFETY: el GIC lo dejo `install`, y el identity map cubre su MMIO.
    unsafe {
        if GICD == 0 {
            return;
        }
        let known = &*core::ptr::addr_of!(INTERFACES);
        let Some((_, mask)) = known.iter().find(|(i, mask)| *i == id && *mask != 0) else {
            return;
        };
        // Lo que se dejo en el buzon tiene que verse **antes** de que suene. Sin
        // esto el nucleo puede despertar, no ver nada, y volver a dormirse con el
        // trabajo puesto.
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
        write_reg(GICD, GICD_SGIR, ((*mask as u32) << 16) | SGI_WAKE);
    }
}

/// Programa el timbre del buzon: una interrupcion de nucleo a nucleo.
///
/// # Safety
///
/// `install` tiene que haber corrido antes: comparten el GIC.
pub unsafe fn install_doorbell() -> Result<kernel_core::channel::Doorbell, &'static str> {
    if GICD == 0 {
        return Err("the GIC is not on yet");
    }

    write_byte(GICD, GICD_IPRIORITYR + SGI_MAILBOX as u64, MAILBOX_PRIORITY);
    write_reg(GICD, GICD_ISENABLER, 1 << SGI_MAILBOX);

    // Una sola escritura: los bits de arriba dicen a que nucleos, los de abajo
    // que numero de timbre.
    let value = ((my_interface() as u64) << 16) | SGI_MAILBOX as u64;
    Ok(kernel_core::channel::Doorbell {
        writes: [(GICD + GICD_SGIR, value, 4), (0, 0, 0)],
        count: 1,
        id: SGI_MAILBOX,
    })
}

// --- Los handlers del agente (D9) -------------------------------------------

/// Marcar una interrupcion como pendiente sin que el aparato hable.
const GICD_ISPENDR: u64 = 0x200;
/// Como se dispara cada interrupcion: por flanco o por nivel. Dos bits cada una.
const GICD_ICFGR: u64 = 0xC00;

/// La prioridad de los aparatos del agente: **mas baja que el cable**. Un
/// aparato que se vuelva loco no puede tapar el cordon (D17, P6).
const AGENT_PRIORITY: u8 = 0xA0;

/// Rutea una interrupcion de aparato al codigo del agente.
///
/// # Safety
///
/// `install` tiene que haber corrido antes.
/// El registro del frame donde se escribe para disparar. Lo fija GICv2m.
const V2M_SETSPI: u64 = 0x40;
/// Y el que dice que numeros maneja.
const V2M_TYPER: u64 = 0x08;

/// Instala un handler para una interrupcion disparada por escritura (MSI).
///
/// Aca si hace falta la MADT: en ARM el aparato no le puede escribir al GIC
/// directamente, hay un *frame* en el medio, y donde esta lo dice la tabla.
///
/// # Safety
///
/// La entrada del handler tiene que estar en un reclamo vigente.
pub unsafe fn install_msi(
    hw: &Hardware,
    slot: usize,
    raw: bool,
) -> Result<(u32, kernel_core::channel::Doorbell), kernel_core::handlers::Error> {
    use kernel_core::handlers::Error;

    if GICD == 0 {
        return Err(Error::NoSuchInterrupt);
    }
    // Igual que por cable: el reparto lo hace el kernel en software, asi que no
    // hay un camino mas crudo que este.
    if raw {
        return Err(Error::NoRawPath);
    }
    let Some(mut frame) = hw.msi else {
        return Err(Error::NoSuchInterrupt);
    };
    if frame.spi_count == 0 {
        // La maquina dijo donde esta el frame y no que numeros tiene. Lo dice el
        // propio frame.
        let typer = read_reg(frame.base, V2M_TYPER);
        frame.spi_base = (typer >> 16) & 0x3FF;
        frame.spi_count = typer & 0x3FF;
    }
    if slot as u32 >= frame.spi_count {
        return Err(Error::NoSuchInterrupt);
    }
    let interrupt = frame.spi_base + slot as u32;
    publish_handler(slot);

    write_byte(GICD, GICD_IPRIORITYR + interrupt as u64, AGENT_PRIORITY);
    write_byte(GICD, GICD_ITARGETSR + interrupt as u64, my_interface());

    // **Por flanco, y esto no es un detalle.** El frame no sostiene una linea:
    // hace un pulso, la sube y la baja. Por omision el GIC trata una
    // interrupcion de aparato como sensible a nivel, y con eso el pulso se
    // pierde si nadie lo tomo en ese instante — el aparato escribe, el silicio
    // deja pasar la escritura, y la interrupcion no llega nunca. Un MSI es por
    // definicion un flanco, asi que hay que decirselo.
    //
    // Son dos bits por interrupcion; el de arriba en uno es "por flanco".
    let cfg = GICD_ICFGR + (interrupt as u64 / 16) * 4;
    let shift = (interrupt % 16) * 2;
    let current = read_reg(GICD, cfg);
    write_reg(GICD, cfg, (current & !(0b11 << shift)) | (0b10 << shift));

    write_reg(GICD, GICD_ISENABLER + (interrupt as u64 / 32) * 4, 1 << (interrupt % 32));

    // Lo que el aparato tiene que escribir: el numero, en el registro de
    // disparo del frame. Es lo mismo que el agente le pone a su aparato y lo
    // mismo con que puede hacerla sonar a mano.
    Ok((
        interrupt,
        kernel_core::channel::Doorbell {
            writes: [(frame.base + V2M_SETSPI, interrupt as u64, 4), (0, 0, 0)],
            count: 1,
            id: interrupt,
        },
    ))
}

pub unsafe fn install_agent(
    hw: &Hardware,
    interrupt: u32,
    slot: usize,
    raw: bool,
) -> Result<kernel_core::channel::Doorbell, kernel_core::handlers::Error> {
    use kernel_core::handlers::Error;

    if GICD == 0 {
        return Err(Error::NoSuchInterrupt);
    }
    // En aarch64 el GIC entrega el numero y el reparto lo hace el kernel en
    // software: no hay un camino mas crudo que este. Decirlo es mejor que
    // aceptar el pedido y darle otra cosa (P4).
    if raw {
        return Err(Error::NoRawPath);
    }
    // Ni el cable ni el timbre del buzon se entregan.
    if hw.serial.map(|s| s.gsi) == Some(interrupt) || interrupt == SGI_MAILBOX {
        return Err(Error::IsKernels);
    }
    // Del 0 al 31 son las de nucleo a nucleo y las privadas de cada nucleo.
    // Y cuantas hay en total lo dice el distribuidor, de a 32: a una que no
    // existe se le puede escribir sin que se queje, y no suena nunca.
    let lines = ((read_reg(GICD, GICD_TYPER) & 0x1F) + 1) * 32;
    if interrupt < 32 || interrupt >= lines.min(NOT_AN_INTERRUPT) {
        return Err(Error::NoSuchInterrupt);
    }
    publish_handler(slot);

    write_byte(GICD, GICD_IPRIORITYR + interrupt as u64, AGENT_PRIORITY);
    write_byte(GICD, GICD_ITARGETSR + interrupt as u64, my_interface());
    write_reg(GICD, GICD_ISENABLER + (interrupt as u64 / 32) * 4, 1 << (interrupt % 32));

    // Como hacerla sonar a proposito: marcarla pendiente en el distribuidor.
    // El GIC no distingue eso de que el aparato haya hablado.
    let reg = GICD + GICD_ISPENDR + (interrupt as u64 / 32) * 4;
    Ok(kernel_core::channel::Doorbell {
        writes: [(reg, 1u64 << (interrupt % 32), 4), (0, 0, 0)],
        count: 1,
        id: interrupt,
    })
}
