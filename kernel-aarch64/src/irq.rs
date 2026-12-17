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

use crate::gic;
use crate::vectors::Frame;
use kernel_core::acpi::Hardware;
use kernel_core::channel::Doorbell;
use kernel_core::fault::Cause;
use kernel_core::handlers::{self, Error};
use kernel_core::platform::Message;

/// La prioridad de lo que **corta**: el plazo, y el pedido de otro nucleo.
///
/// La mas alta que hay, y no es un detalle. El controlador le anuncia al nucleo
/// **una sola** interrupcion, la mas prioritaria de las que esperan. Con el cable
/// arriba, un byte que llegaba mientras un handler tenia tapadas las interrupciones
/// comunes quedaba esperando el, y el reloj que venia a cortar a ese handler no se
/// anunciaba nunca — aunque entre por otra linea, que no estaba tapada.
const CUT_PRIORITY: u8 = 0x00;

/// La prioridad del cable serie: de las que hacen algo, la mas alta.
///
/// Es a proposito y es la contracara del timbre que va a tener el agente. Por
/// mas que el agente inunde de llamadas, el cordon umbilical pasa primero — y
/// eso lo hace cumplir el silicio del GIC, no una decision del kernel (D17, P6).
const SERIAL_PRIORITY: u8 = 0x10;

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

/// El segundo aviso para cortar, por la linea que la mascara comun no tapa.
const SGI_STOP: u32 = 10;

/// Que interrupcion es la del cable serie.
static mut CABLE: u32 = 0;

/// Programa el timbre del cable serie y lo enciende.
///
/// # Safety
///
/// Las tablas de paginas tienen que estar puestas.
pub unsafe fn install(hw: &Hardware) -> Result<u8, &'static str> {
    let Some(controller) = hw.interrupts.filter(|i| i.kind == "gic") else {
        return Err("the machine does not report a GIC");
    };
    // Primero el controlador, que lo usa todo lo demas. Antes se miraba el cable
    // primero, y una maquina sin puerto serie se quedaba tambien sin nucleos y sin
    // plazos.
    gic::install(&controller)?;

    let Some(serial) = hw.serial.filter(|_| crate::uart::base() != 0) else {
        return Ok(0);
    };
    if serial.gsi == 0 {
        return Err("the machine does not report which interrupt the serial raises");
    }
    CABLE = serial.gsi;
    gic::enable(CABLE, SERIAL_PRIORITY);

    // Y decirle al UART que levante la mano cuando llegue un byte.
    crate::uart::enable_rx_interrupt();

    Ok(CABLE as u8)
}

/// Atiende todos los timbres que haya sonado.
///
/// Lo llama el handler de la tabla de vectores. Se llama tambien desde `sleep`
/// para el caso en que el timbre llego con la atencion cerrada: ahi el hardware
/// no salta a la tabla, la interrupcion queda pendiente, y hay que ir a buscarla.
///
/// # Safety
///
/// Solo desde el camino de una interrupcion. Puede anidarse: mientras corre un
/// handler con plazo, entran las que son mas prioritarias que el.
pub unsafe fn dispatch(m: &mut Frame) {
    if !gic::is_on() {
        return;
    }
    // Preguntar que sono. Leer el registro ya es reconocer la interrupcion.
    while let Some(which) = gic::acknowledge() {
        let id = gic::number(which);
        if id == SGI_WAKE {
            // Despertar es no hacer nada: el trabajo ya estaba en el buzon antes de
            // que sonara, y quien duerme lo mira al despertarse.
            //
            // Pero el mismo timbre sirve para lo contrario: cortar lo que corre
            // aca. Es el unico momento en que se puede, porque desde otro nucleo
            // no se puede desviar la ejecucion de este — solo pedirle que se desvie
            // solo.
            if crate::percpu::armed() != 0
                && kernel_core::work::take_cancel(crate::percpu::slot())
            {
                cut(m);
            }
        } else if id == PPI_TIMER {
            deadline_expired(m);
        } else if id == SGI_MAILBOX {
            // Solo despierta. El trabajo lo hace el bucle.
            kernel_core::channel::rang();
        } else if id == CABLE {
            // Vaciar la cola del UART: si quedara un byte, el timbre volveria a
            // sonar de inmediato.
            crate::uart::clear_rx_interrupt();
            while let Some(b) = crate::uart::read_byte() {
                kernel_core::serial::push(b);
            }
        } else if let Some(slot) = handlers::slot_of(id) {
            attend(slot, id);
        } else {
            // No es de nadie: quedo prendida de antes, o acaba de perder a su
            // dueno. Si no se la calla y la linea sigue en alto, vuelve a entrar
            // apenas se conteste, para siempre.
            silence(id);
        }
        // "Ya atendi", con el mismo numero que vino.
        gic::finish(which);
    }
}

/// Lo que entra por la otra linea: las dos que cortan. Codigo que tapo las
/// interrupciones comunes igual las oye.
///
/// # Safety
///
/// Solo desde el camino de una interrupcion.
pub unsafe fn dispatch_second_line(m: &mut Frame) {
    while let Some(which) = gic::acknowledge_second_line() {
        if which == PPI_TIMER {
            deadline_expired(m);
        } else if which == SGI_STOP {
            // Puede llegar tarde, cuando el trabajo ya termino: ahi no hay nada que
            // cortar. Y el pedido puede haberlo tomado ya el primer aviso.
            let slot = crate::percpu::slot();
            let _ = kernel_core::work::take_stop(slot);
            if crate::percpu::armed() != 0 && kernel_core::work::take_cancel(slot) {
                cut(m);
            }
        }
        gic::finish_second_line(which);
    }
}

/// Si lo que corre ahora es un handler con plazo, y donde estaba cuando se lo
/// corto.
static mut LIMITED: bool = false;
static mut CUT_AT: Option<u64> = None;

/// Llama al handler del agente para una interrupcion de las suyas.
///
/// El prologo y el epilogo que D9 dice que pone el kernel son, aca, este mismo
/// camino: los registros ya estan a salvo porque esto es una llamada normal.
///
/// Y con red (P5): su fault llegaba al mismo lugar que uno del kernel y detenia la
/// maquina. Ahora queda anotado, y a ese handler no se lo llama mas.
unsafe fn attend(slot: usize, id: u32) {
    let Some(h) = handlers::at(slot) else { return };
    handlers::served(slot);
    if h.fault.is_some() {
        return;
    }
    // El reloj es uno solo y puede estar contandole el plazo al codigo que esto
    // interrumpio. Se aparta y se devuelve: si vencio en el medio, avisa apenas se
    // vuelva.
    let outer = deadline();
    if let Some(limit) = h.limit {
        LIMITED = true;
        set_deadline(Some(crate::clock::ticks().wrapping_add(limit)));
    }
    let returned = crate::guarded::call(h.entry, h.limit.is_some());
    if h.limit.is_some() {
        LIMITED = false;
        set_deadline(outer);
    }
    if !returned {
        let cut = (*core::ptr::addr_of_mut!(CUT_AT)).take();
        let (cause, pc) = match cut {
            Some(pc) => (Cause::Deadline, pc),
            None => crate::vectors::last()
                .map(|f| (f.cause, f.pc))
                .unwrap_or((Cause::Unknown, 0)),
        };
        handlers::failed(slot, cause, pc);
        silence(id);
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
            "msr daifclr, #3",
            // Sin esto no esta garantizado que entre: abrir y cerrar pegados
            // puede no dejarle lugar.
            "isb",
            "msr daifset, #3",
            // Sin `nomem`: lo que se atendio en el medio deja bytes en el anillo
            // del cable, y el compilador tiene que volver a mirarlo.
            options(nostack)
        );
    }
}

/// Prepara a un nucleo reclamado para que lo puedan despertar.
///
/// La parte del GIC que mira cada nucleo es **de cada nucleo**: que la del de
/// arranque este encendida no dice nada de la de este.
///
/// # Safety
///
/// Corre en el nucleo reclamado, con su tabla de vectores ya puesta.
pub unsafe fn prepare_worker() -> Result<(), &'static str> {
    gic::install_core()?;
    gic::enable(SGI_WAKE, MAILBOX_PRIORITY);
    if gic::has_second_line() {
        gic::enable_on_second_line(SGI_STOP, CUT_PRIORITY);
    }
    Ok(())
}

/// Vencio el plazo declarado: corta lo que este corriendo en este nucleo.
///
/// Es la unica forma de recuperar el nucleo que atiende el protocolo: el que
/// tendria que mirar el reloj es justamente el que se colgo.
fn deadline_expired(m: &mut Frame) {
    // Desarmarlo primero, o vuelve a avisar en cuanto se habiliten los timbres.
    // SAFETY: es el reloj de este nucleo.
    unsafe { set_deadline(None) };
    // SAFETY: las toca solo este nucleo, y con los timbres cerrados.
    if unsafe { LIMITED } {
        // Lo que corre es un handler. Se lo saca a el, y no al codigo que el
        // interrumpio: ese sigue donde estaba.
        unsafe { CUT_AT = Some(m.pc()) };
        crate::vectors::divert(m);
        return;
    }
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

/// Calla una interrupcion, sea de las que tienen una linea o de las que llegan
/// escribiendo.
unsafe fn silence(interrupt: u32) {
    if crate::its::owns(interrupt) {
        crate::its::silence(interrupt);
    } else {
        gic::silence(interrupt);
    }
}

/// Saca el handler de esa interrupcion.
///
/// # Safety
///
/// Tiene que haber quedado instalada.
pub unsafe fn uninstall_agent(interrupt: u32) {
    if !gic::is_on() {
        return;
    }
    if crate::its::owns(interrupt) {
        crate::its::uninstall(interrupt);
    } else if interrupt < gic::lines() {
        gic::silence(interrupt);
        // Si sono mientras estaba callada quedo esperando, y le caeria al proximo
        // que la pida: un aviso de algo que no es suyo.
        gic::forget_pending(interrupt);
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

/// Si el aviso de plazo quedo instalado. Lo consulta `describe`.
static mut DEADLINE_READY: bool = false;

pub fn deadline_ready() -> bool {
    unsafe { DEADLINE_READY }
}

/// Instala el aviso de plazo. En aarch64 alcanza con habilitar su interrupcion: el
/// comparador es parte del contador que ya se lee (deuda 17).
///
/// Por la segunda linea donde la haya: asi corta tambien a un handler que tapo las
/// interrupciones comunes.
///
/// # Safety
///
/// Despues de que la tabla de vectores y el GIC esten puestos.
pub unsafe fn install_deadline() -> Result<(), &'static str> {
    if !gic::is_on() {
        return Err("the GIC is not on");
    }
    set_deadline(None);
    if gic::has_second_line() {
        gic::enable_on_second_line(PPI_TIMER, CUT_PRIORITY);
    } else {
        gic::enable(PPI_TIMER, CUT_PRIORITY);
    }
    DEADLINE_READY = true;
    Ok(())
}

/// Para cuando esta armado el aviso, si lo esta.
unsafe fn deadline() -> Option<u64> {
    let (on, at): (u64, u64);
    core::arch::asm!("mrs {}, cntp_ctl_el0", "mrs {}, cntp_cval_el0", out(reg) on, out(reg) at,
                     options(nomem, nostack));
    (on & 1 != 0).then_some(at)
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

/// El segundo escalon para cortar un nucleo: el aviso que entra por la otra linea.
///
/// `false` donde no la hay —en un GICv2, o en un GICv3 que la reserva para otro
/// mundo— y el kernel lo informa, en vez de prometer un corte que no va a llegar
/// (P4).
pub fn stop(id: u64) -> bool {
    // SAFETY: el GIC esta encendido si contesto que tiene dos lineas.
    gic::has_second_line() && unsafe { gic::ring(id, SGI_STOP, true) }
}

/// Despierta al nucleo que la maquina nombra con ese identificador.
pub fn wake(id: u64) {
    // SAFETY: lo dejo encendido `install`.
    unsafe {
        if gic::is_on() {
            gic::ring(id, SGI_WAKE, false);
        }
    }
}

/// Programa el timbre del buzon: una interrupcion de nucleo a nucleo.
///
/// # Safety
///
/// `install` tiene que haber corrido antes: comparten el GIC.
pub unsafe fn install_doorbell() -> Result<Doorbell, &'static str> {
    if !gic::is_on() {
        return Err("the GIC is not on yet");
    }
    gic::enable(SGI_MAILBOX, MAILBOX_PRIORITY);
    Ok(gic::how_to_ring(SGI_MAILBOX))
}

// --- Los handlers del agente (D9) -------------------------------------------

/// La prioridad de los aparatos del agente: **mas baja que el cable** y que el
/// plazo. Un aparato que se vuelva loco no puede tapar el cordon (D17, P6), y un
/// handler que no vuelve se puede cortar.
const AGENT_PRIORITY: u8 = 0xA0;

/// El registro del frame donde se escribe para disparar. Lo fija GICv2m.
const V2M_SETSPI: u64 = 0x40;
/// Y el que dice que numeros maneja.
const V2M_TYPER: u64 = 0x08;

/// Instala un handler para una interrupcion disparada por escritura (MSI).
///
/// En ARM el aparato no le escribe al controlador directamente: hay otro en el
/// medio, y cual y donde lo dice la maquina. En un GICv2 es un *frame*, que
/// convierte cualquier escritura; en un GICv3, un ITS, que mira quien la hizo.
///
/// # Safety
///
/// La entrada del handler tiene que estar en un reclamo vigente.
pub unsafe fn install_msi(
    hw: &Hardware,
    slot: usize,
    raw: bool,
    device: Option<u32>,
) -> Result<Message, Error> {
    if !gic::is_on() {
        return Err(Error::NoSuchInterrupt);
    }
    // Igual que por cable: el reparto lo hace el kernel en software, asi que no
    // hay un camino mas crudo que este.
    if raw {
        return Err(Error::NoRawPath);
    }
    if !hw.its.is_empty() && gic::version() == 3 {
        let device = device.ok_or(Error::NeedsDevice)?;
        publish_handler(slot);
        let (interrupt, address, data) =
            crate::its::install(hw, slot, device, AGENT_PRIORITY).map_err(Error::Refused)?;
        // A mano no se puede: escribiendolo nosotros, seria de otro aparato.
        return Ok(Message { interrupt, address, data, trigger: Doorbell::blank() });
    }

    let mut frame = hw.msi.ok_or(Error::NoSuchInterrupt)?;
    if frame.spi_count == 0 {
        // La maquina dijo donde esta el frame y no que numeros tiene. Lo dice el
        // propio frame.
        let typer = gic::read32(frame.base + V2M_TYPER);
        frame.spi_base = (typer >> 16) & 0x3FF;
        frame.spi_count = typer & 0x3FF;
    }
    if slot as u32 >= frame.spi_count {
        return Err(Error::NoSuchInterrupt);
    }
    let interrupt = frame.spi_base + slot as u32;
    publish_handler(slot);

    // **Por flanco, y esto no es un detalle.** El frame no sostiene una linea:
    // hace un pulso, la sube y la baja. Por omision el GIC trata una
    // interrupcion de aparato como sensible a nivel, y con eso el pulso se
    // pierde si nadie lo tomo en ese instante — el aparato escribe, el silicio
    // deja pasar la escritura, y la interrupcion no llega nunca. Un MSI es por
    // definicion un flanco, asi que hay que decirselo.
    gic::on_edge(interrupt);
    gic::enable(interrupt, AGENT_PRIORITY);
    // Aca la escritura del aparato y la de la mano son la misma: el frame no mira
    // quien la hace.
    let address = frame.base + V2M_SETSPI;
    let trigger = Doorbell {
        writes: [(address, interrupt as u64, 4), (0, 0, 0)],
        count: 1,
        id: interrupt,
        ..Doorbell::blank()
    };
    Ok(Message { interrupt, address, data: interrupt, trigger })
}

/// Rutea una interrupcion de aparato al codigo del agente.
///
/// # Safety
///
/// `install` tiene que haber corrido antes.
pub unsafe fn install_agent(
    hw: &Hardware,
    interrupt: u32,
    slot: usize,
    raw: bool,
) -> Result<Doorbell, Error> {
    if !gic::is_on() {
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
    if interrupt < 32 || interrupt >= gic::lines() {
        return Err(Error::NoSuchInterrupt);
    }
    publish_handler(slot);
    gic::enable(interrupt, AGENT_PRIORITY);
    Ok(gic::how_to_ring(interrupt))
}
