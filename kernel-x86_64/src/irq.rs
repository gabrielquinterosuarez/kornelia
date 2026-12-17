//! El timbre del cable serie en x86_64.
//!
//! # Las dos mitades del APIC
//!
//! El controlador de interrupciones de x86 viene en dos partes:
//!
//! - El **APIC local**, uno por nucleo, pegado al nucleo. Es el que le toca el
//!   timbre y al que hay que decirle "ya atendi".
//! - El **IO-APIC**, uno por maquina. Es la central: recibe los cables de los
//!   aparatos y decide a que nucleo mandar cada uno, y con que numero de timbre.
//!
//! Programar el ruteo es escribir una entrada del IO-APIC: "cuando suene el
//! cable numero N, tocale el timbre V al nucleo tal".
//!
//! # De donde sale el numero de cable del serie
//!
//! El puerto serie de la PC original es el cable 4. Ese numero es una convencion
//! de la plataforma, igual que la direccion `0x3F8` de sus registros — no lo
//! informa ACPI. Pero la maquina **si** puede haberlo movido de lugar, y eso lo
//! dice la MADT: por eso se pregunta con `gsi_of` en vez de usar el 4 directo.
//!
//! # El que atiende tiene que vaciar la cola
//!
//! El UART mantiene el timbre sonando mientras haya un byte sin leer. Si el que
//! atiende solo dijera "ya te oi", el timbre volveria a sonar de inmediato y la
//! maquina giraria sin avanzar.

use kernel_core::acpi::Hardware;

/// El numero de timbre que le asignamos al cable serie.
///
/// Del 0 al 31 son las excepciones del CPU; del 32 para arriba quedan libres
/// para los aparatos. El 0x40 esta bien arriba de todo lo legado.
const SERIAL_VECTOR: u8 = 0x40;

/// El cable del puerto serie en la PC original.
const SERIAL_CABLE: u8 = 4;

/// El numero de timbre del buzon del agente.
///
/// **Mas bajo que el del cable a proposito.** En x86 la prioridad sale del
/// numero: el CPU atiende primero los de numero mas alto, en grupos de 16. Con
/// el cable en 0x40 (grupo 4) y el buzon en 0x30 (grupo 3), por mas que el
/// agente inunde de llamadas el cordon pasa primero (D17, P6).
const MAILBOX_VECTOR: u8 = 0x30;

/// Y el que usa el nucleo del protocolo para despertar a un nucleo reclamado
/// que esta durmiendo esperando trabajo.
///
/// Lejos del 0x31 en adelante, que se reparten los handlers del agente, y del
/// 0x40 del cable serie.
const WAKE_VECTOR: u8 = 0x41;

/// Registro de control de interrupciones del APIC local: la parte de abajo
/// dispara el envio, la de arriba dice a quien. Son los mismos que usa `smp`
/// para arrancar los otros nucleos — un IPI es un IPI.
const ICR_LOW: u64 = 0x300;
const ICR_HIGH: u64 = 0x310;

/// Donde el APIC local dice "ya atendi".
const EOI: u64 = 0xB0;

/// El registro que configura el reloj local de este nucleo.
const LVT_TIMER: u64 = 0x320;
/// Bit 16 del LVT: enmascarada. Se usa para calibrar sin que avise.
const LVT_MASKED: u32 = 1 << 16;
/// El vector con el que avisa el plazo.
const DEADLINE_VECTOR: u8 = 0x42;
/// Cuenta inicial: el reloj baja desde aca hasta cero y avisa una vez.
const TMICT: u64 = 0x380;
/// La cuenta actual, para poder medir cuanto bajo.
const TMCCT: u64 = 0x390;
/// El divisor. `0b1011` es dividir por uno: la maxima resolucion que da.
const TDCR: u64 = 0x3E0;
const TDCR_BY_ONE: u32 = 0b1011;

/// A que ritmo baja el reloj del APIC, medido contra el TSC.
///
/// **Hay que medirlo y no hay a quien preguntarle.** La arquitectura tiene un
/// modo donde el plazo se compara directo contra el TSC y este numero no hace
/// falta, pero es **opcional** y este CPU no lo tiene: el bit 24 de
/// `CPUID.01H:ECX` viene en cero. Se comprobo leyendolo, despues de que un
/// `asm!` mal declarado hiciera creer lo contrario.
///
/// Asi que se usa el modo de cuenta atras, que necesita saber a que ritmo
/// cuenta. Se mide contra el TSC porque el TSC ya esta calibrado (deuda 17): es
/// un reloj del que se conoce el ritmo, que es justo lo que hace falta para
/// averiguar el de otro.
static mut APIC_HZ: u64 = 0;

/// Si el aviso de plazo quedo instalado. Lo consulta `describe`: un plazo que no
/// va a llegar es peor que no ofrecerlo (P4).
static mut DEADLINE_READY: bool = false;

/// El instante en que vence el plazo armado, en pasos del TSC.
static mut UNTIL: Option<u64> = None;

pub fn deadline_ready() -> bool {
    unsafe { DEADLINE_READY }
}

/// Instala el aviso de plazo, midiendo el reloj del APIC contra el TSC.
///
/// # Safety
///
/// Despues de que la IDT y el APIC local esten puestos.
pub unsafe fn install_deadline(tsc_hz: u64) -> Result<(), &'static str> {
    if APIC == 0 {
        return Err("the local APIC is not on");
    }
    if tsc_hz == 0 {
        // Sin un reloj del que se sepa el ritmo no hay contra que medir, y sin
        // medir no se puede traducir "cien milisegundos" a nada.
        return Err("no clock: nothing to translate a deadline with");
    }
    crate::idt::set_gate(DEADLINE_VECTOR as usize, irq_deadline_stub as *const () as u64)?;

    // Calibrar con la interrupcion enmascarada: mientras se mide no tiene que
    // avisar nada.
    core::ptr::write_volatile((APIC + TDCR) as *mut u32, TDCR_BY_ONE);
    core::ptr::write_volatile(
        (APIC + LVT_TIMER) as *mut u32,
        DEADLINE_VECTOR as u32 | LVT_MASKED,
    );
    core::ptr::write_volatile((APIC + TMICT) as *mut u32, u32::MAX);

    // Un milisegundo de TSC alcanza: con el divisor en uno, el reloj del APIC
    // baja millones de pasos en ese rato.
    let span = tsc_hz / 1000;
    let start_tsc = crate::clock::ticks();
    let start_apic = core::ptr::read_volatile((APIC + TMCCT) as *const u32);
    while crate::clock::ticks().wrapping_sub(start_tsc) < span {
        core::hint::spin_loop();
    }
    let end_apic = core::ptr::read_volatile((APIC + TMCCT) as *const u32);
    let elapsed_tsc = crate::clock::ticks().wrapping_sub(start_tsc);

    // Baja, asi que la resta va al reves.
    let ticked = start_apic.wrapping_sub(end_apic) as u64;
    if ticked == 0 || elapsed_tsc == 0 {
        return Err("the APIC clock does not advance");
    }
    APIC_HZ = ticked.saturating_mul(tsc_hz) / elapsed_tsc;
    if APIC_HZ == 0 {
        return Err("could not measure the APIC clock");
    }

    // Y desarmarlo hasta que alguien declare un plazo.
    core::ptr::write_volatile((APIC + TMICT) as *mut u32, 0);
    core::ptr::write_volatile((APIC + LVT_TIMER) as *mut u32, DEADLINE_VECTOR as u32);
    DEADLINE_READY = true;
    Ok(())
}

/// Programa el aviso para ese valor del TSC, o lo desarma con `None`.
///
/// # Safety
///
/// `install_deadline` tiene que haber andado.
pub unsafe fn set_deadline(at: Option<u64>) {
    if APIC == 0 || APIC_HZ == 0 {
        return;
    }
    UNTIL = at;
    let Some(when) = at else {
        // Cuenta cero: desarmado.
        core::ptr::write_volatile((APIC + TMICT) as *mut u32, 0);
        return;
    };
    // El plazo viene en pasos del TSC —el contador que usa el resto del
    // kernel— y este reloj cuenta a otro ritmo, asi que hay que pasarlo de uno
    // al otro. Es lo que la medicion del arranque hace posible.
    let now = crate::clock::ticks();
    let left = when.saturating_sub(now);
    let tsc_hz = crate::clock::hz();
    if left == 0 || tsc_hz == 0 {
        // Ya vencio: la cuenta mas corta que existe, para que el aviso llegue
        // igual en vez de no armar nada.
        core::ptr::write_volatile((APIC + TMICT) as *mut u32, 1);
        return;
    }
    let count = left.saturating_mul(APIC_HZ) / tsc_hz;
    core::ptr::write_volatile((APIC + TMICT) as *mut u32, count.clamp(1, u32::MAX as u64) as u32);
}

/// Registro de interrupcion espuria: su bit 8 prende el APIC local.
const SVR: u64 = 0xF0;

/// La direccion del APIC local, para poder decir "ya atendi" desde el handler.
static mut APIC: u64 = 0;

core::arch::global_asm!(
    r#"
.section .text
.globl irq_serial_stub

// Lo que corre cuando suena el timbre del cable serie.
//
// Salva los registros que la convencion de llamadas permite pisar: esto
// interrumpe codigo cualquiera, que no tiene idea de que va a pasar.
irq_serial_stub:
"#,
    crate::percpu::entering!(),
    r#"
    push rax
    push rcx
    push rdx
    push rsi
    push rdi
    push r8
    push r9
    push r10
    push r11
    push rbx

    // La ABI pide la pila alineada a 16 antes de un `call`. rbx ya quedo
    // salvado arriba, asi que sirve de andamio.
    mov rbx, rsp
    and rsp, -16
    call irq_serial_rust
    mov rsp, rbx

    pop rbx
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdi
    pop rsi
    pop rdx
    pop rcx
    pop rax
    iretq

.globl irq_mailbox_stub

// Lo que corre cuando el agente toca el timbre del buzon. Solo despierta: el
// trabajo lo hace el bucle cuando termina lo que estaba haciendo.
irq_mailbox_stub:
"#,
    crate::percpu::entering!(),
    r#"
    push rax
    push rcx
    push rdx
    push rsi
    push rdi
    push r8
    push r9
    push r10
    push r11
    push rbx

    mov rbx, rsp
    and rsp, -16
    call irq_mailbox_rust
    mov rsp, rbx

    pop rbx
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdi
    pop rsi
    pop rdx
    pop rcx
    pop rax
    iretq
"#
);

core::arch::global_asm!(
    r#"
.section .text
.globl irq_spurious_stub
// Nadie llamo. Ni siquiera hay que avisar que se atendio.
irq_spurious_stub:
    iretq
"#
);

extern "sysv64" {
    fn irq_spurious_stub();
    fn irq_serial_stub();
    fn irq_mailbox_stub();
    fn irq_wake_stub();
    fn irq_deadline_stub();
}

/// Atiende las dos interrupciones que pueden **cortar** lo que esta corriendo.
///
/// Despertar no trae informacion —la trae el buzon— asi que normalmente el
/// despertador solo avisa que atendio. Pero el mismo timbre sirve para lo
/// contrario: si alguien pidio cortar lo que corre aca, este es el unico momento
/// en que se puede hacer, porque **desde otro nucleo no se puede desviar la
/// ejecucion de este**: solo pedirle que se desvie solo.
///
/// La otra es el plazo que el agente declaro para su codigo. Es la unica forma
/// de recuperar el nucleo que atiende el protocolo: ahi el codigo del agente
/// corre sin privilegio (D29) asi que las interrupciones entran, pero el que
/// tendria que mirar el reloj es justamente el que se colgo.
///
/// El desvio es el mismo que usa un fault: se le cambia el destino al `iretq`
/// para que aterrice en el punto de recuperacion de `exec` en vez de volver al
/// codigo. Con eso, un bucle del que el codigo del agente no sale se convierte
/// en una respuesta (P5).
pub fn cut(m: &mut crate::idt::Frame) {
    // SAFETY: cada nucleo tiene su APIC local en la misma direccion.
    unsafe { eoi() };
    let slot = crate::percpu::slot();
    let running = crate::percpu::armed() != 0;

    if m.vector == DEADLINE_VECTOR as u64 {
        // SAFETY: es el reloj de este nucleo.
        unsafe {
            // Este reloj cuenta hasta 2^32, que a un GHz son cuatro segundos. Un
            // plazo mas largo avisa antes de tiempo: se vuelve a armar por lo que
            // falta. Antes se lo tomaba por vencido.
            if let Some(until) = UNTIL {
                if crate::clock::ticks() < until {
                    set_deadline(Some(until));
                    return;
                }
            }
            set_deadline(None);
        }
        if !running {
            // Vencio antes de que el codigo empezara. Se deja pedido, y `exec`
            // lo mira justo antes de saltar.
            kernel_core::work::ask_cancel(slot);
            return;
        }
        kernel_core::work::mark_cancelled(slot);
    } else {
        // Los permisos de las paginas pudieron haber cambiado, y en x86 eso no
        // le llega solo a los otros nucleos: hay que avisarles, y es este aviso.
        // SAFETY: recargar la misma raiz.
        unsafe { crate::paging::forget_translations() };
        // Solo se desvia si hay un `exec` en curso: sin punto de recuperacion no
        // hay a donde volver, y desviar seria saltar a basura.
        if !running || !kernel_core::work::take_cancel(slot) {
            return;
        }
    }
    crate::idt::save_cut(m);
    crate::idt::divert(m);
}

/// Le dice al APIC de este nucleo "ya atendi".
///
/// # Safety
///
/// Solo desde una interrupcion que haya entrado por el.
unsafe fn eoi() {
    if APIC != 0 {
        core::ptr::write_volatile((APIC + EOI) as *mut u32, 0);
    }
}

/// Vacia la cola del UART y avisa que ya atendio.
#[no_mangle]
extern "sysv64" fn irq_serial_rust() {
    // Hasta que no quede nada: si quedara un byte, el timbre volveria a sonar.
    while let Some(b) = crate::uart::read_byte() {
        // SAFETY: corre en el nucleo del cable, y el bucle solo saca bytes con
        // el timbre apagado, asi que no hay dos manos en el anillo a la vez.
        unsafe { kernel_core::serial::push(b) };
    }

    // SAFETY: `install` dejo la direccion del APIC, que el identity map cubre.
    unsafe { eoi() };
}

/// Anota que sono y avisa que ya atendio. Nada mas.
#[no_mangle]
extern "sysv64" fn irq_mailbox_rust() {
    kernel_core::channel::rang();

    // SAFETY: `install` dejo la direccion del APIC, que el identity map cubre.
    unsafe { eoi() };
}

// --- El IO-APIC -------------------------------------------------------------
//
// No se lee ni se escribe directo: tiene dos ventanillas. En la primera se pone
// que registro se quiere y en la segunda se lee o escribe su valor.

unsafe fn ioapic_write(base: u64, reg: u32, value: u32) {
    core::ptr::write_volatile(base as *mut u32, reg);
    core::ptr::write_volatile((base + 0x10) as *mut u32, value);
}

unsafe fn ioapic_read(base: u64, reg: u32) -> u32 {
    core::ptr::write_volatile(base as *mut u32, reg);
    core::ptr::read_volatile((base + 0x10) as *const u32)
}

/// Bit 16 de una entrada: callada.
const IOAPIC_MASKED: u32 = 1 << 16;

/// Que registro es el de ese numero de interrupcion, **si existe**.
///
/// Cuantas entradas hay lo dice el IO-APIC (P4). Preguntarlo no es prolijidad:
/// el selector de registro tiene ocho bits, asi que un numero grande daba la
/// vuelta y caia en la entrada de otro. El 132 caia en la del cable serie.
unsafe fn ioapic_entry(io: &kernel_core::acpi::IoApic, interrupt: u32) -> Option<u32> {
    let entry = interrupt.checked_sub(io.gsi_base)?;
    let last = (ioapic_read(io.address, 1) >> 16) & 0xFF;
    (entry <= last).then_some(0x10 + entry * 2)
}

/// El vector de las interrupciones que no son de nadie.
///
/// El APIC la entrega cuando una se retiro justo antes de atenderla. El firmware
/// la deja apuntando a donde quiere, que en nuestra tabla puede ser una
/// excepcion o nada: una de estas se leia como un fault del kernel. Los cuatro
/// bits de abajo en uno, porque hay APICs donde estan fijos asi.
const SPURIOUS_VECTOR: u8 = 0xFF;

/// El registro que dice en que modo esta el APIC de este nucleo.
const IA32_APIC_BASE: u32 = 0x1B;
const X2APIC_ON: u32 = 1 << 10;
const APIC_ON: u32 = 1 << 11;

/// Deja el APIC de **este** nucleo prendido y hablando por memoria.
unsafe fn prepare_apic(base: u64) -> Result<(), &'static str> {
    let (low, high): (u32, u32);
    core::arch::asm!("rdmsr", in("ecx") IA32_APIC_BASE, out("eax") low, out("edx") high,
                     options(nomem, nostack, preserves_flags));
    if low & X2APIC_ON != 0 {
        // En ese modo se le habla por registros del CPU y la ventana de memoria
        // no contesta: el kernel creia haberlo programado y el nucleo se dormia
        // para siempre. Se vuelve al de siempre, que pasa por apagarlo. Hay CPUs
        // que no lo permiten, y lo dicen en un registro.
        if x2apic_is_locked() {
            return Err("the APIC is locked in x2APIC mode");
        }
        for value in [low & !(X2APIC_ON | APIC_ON), (low & !X2APIC_ON) | APIC_ON] {
            core::arch::asm!("wrmsr", in("ecx") IA32_APIC_BASE, in("eax") value,
                             in("edx") high, options(nomem, nostack, preserves_flags));
        }
    }

    crate::idt::set_gate(SPURIOUS_VECTOR as usize, irq_spurious_stub as *const () as u64)?;
    core::ptr::write_volatile((base + SVR) as *mut u32, (1 << 8) | SPURIOUS_VECTOR as u32);
    Ok(())
}

/// Si este CPU no deja salir del modo x2APIC.
unsafe fn x2apic_is_locked() -> bool {
    let read = |msr: u32| -> u32 {
        let low: u32;
        core::arch::asm!("rdmsr", in("ecx") msr, out("eax") low, out("edx") _,
                         options(nomem, nostack, preserves_flags));
        low
    };
    let leaf7 = core::arch::x86_64::__cpuid(0).eax >= 7;
    // Que exista IA32_ARCH_CAPABILITIES lo dice CPUID; que exista el registro de
    // estado, un bit de aquel. Leer uno que no esta es un fault.
    leaf7
        && core::arch::x86_64::__cpuid_count(7, 0).edx & (1 << 29) != 0
        && read(0x10A) & (1 << 21) != 0
        && read(0xBD) & 1 != 0
}

/// Programa el timbre del cable serie y lo enciende.
///
/// Devuelve el numero de timbre que quedo asignado.
///
/// # Safety
///
/// Las tablas de paginas y la IDT tienen que estar puestas.
pub unsafe fn install(hw: &Hardware) -> Result<u8, &'static str> {
    let Some(apic) = hw.interrupts.filter(|i| i.kind == "apic") else {
        return Err("the machine does not report an APIC");
    };
    let Some(io) = hw.ioapic else {
        return Err("the machine does not report an IO-APIC");
    };
    prepare_apic(apic.address)?;
    APIC = apic.address;

    // Y el controlador viejo de la PC, callado: sigue estando, y una suya entra
    // por los vectores de las excepciones.
    core::arch::asm!("out 0x21, al", "out 0xA1, al", in("al") 0xFFu8,
                     options(nomem, nostack, preserves_flags));

    // El numero de timbre en la tabla de excepciones.
    crate::idt::set_gate(SERIAL_VECTOR as usize, irq_serial_stub as *const () as u64)?;

    // A que numero global corresponde el cable 4 en ESTA maquina.
    let gsi = hw.gsi_of(SERIAL_CABLE);
    // Cada entrada de ruteo son dos registros.
    let Some(reg) = ioapic_entry(&io, gsi) else {
        return Err("this IO-APIC does not serve the serial line");
    };

    // A quien: este nucleo.
    ioapic_write(io.address, reg + 1, (crate::smp::this_core() as u32) << 24);
    // Que timbre, y desenmascarado. Los ceros de arriba son los valores por
    // defecto que corresponden a un cable de PC: entrega fija, destino fisico,
    // activo en alto, por flanco.
    ioapic_write(io.address, reg, SERIAL_VECTOR as u32);

    // Y por ultimo decirle al UART que levante la mano cuando llegue un byte.
    crate::uart::enable_rx_interrupt();

    Ok(SERIAL_VECTOR)
}

/// Duerme hasta que suene algun timbre.
///
/// `sti` habilita las interrupciones y `hlt` duerme, **en ese orden y pegados**.
/// Importa: el bucle corre con el timbre apagado, asi que si un byte llego justo
/// antes, su interrupcion quedo pendiente y el `hlt` vuelve enseguida. Al revés
/// —dormir y despues habilitar— se perderia ese despertador.
pub fn sleep() {
    unsafe { core::arch::asm!("sti; hlt; cli", options(nomem, nostack)) }
}

/// Prepara a un nucleo reclamado para que lo puedan despertar.
///
/// El APIC local es **por nucleo**: que el de arranque este encendido no dice
/// nada del de este. La entrada de la tabla, en cambio, es compartida, asi que
/// ponerla de nuevo no molesta.
///
/// # Safety
///
/// Corre en el nucleo reclamado, con su IDT ya puesta.
pub unsafe fn prepare_worker() -> Result<(), &'static str> {
    // La direccion la dejo `install` corriendo en el nucleo de arranque: el
    // APIC local de cada nucleo vive en la misma direccion, y cada uno ve el
    // suyo. Lo que NO se hereda es que este encendido.
    if APIC == 0 {
        return Err("the APIC is not on yet");
    }
    prepare_apic(APIC)?;

    crate::idt::set_gate(WAKE_VECTOR as usize, irq_wake_stub as *const () as u64)
}

/// Despierta al nucleo que la maquina nombra con ese identificador.
///
/// Las dos escrituras van en este orden: la primera dice a quien, la segunda
/// dispara. Al reves se le mandaria a quien hubiera quedado de antes.
/// Le manda un NMI a otro nucleo: la interrupcion que `cli` no puede tapar.
///
/// En el registro de comando del APIC, el modo de entrega vive en los bits 8 a
/// 10, y `100` es NMI. El vector se ignora en ese modo — la entrada de la tabla
/// que se usa es siempre la 2, que la fija la arquitectura.
pub fn stop(id: u64) -> bool {
    // SAFETY: el APIC de este nucleo esta en la direccion que el identity map
    // cubre, y escribir el comando es lo unico que hace falta.
    unsafe {
        if APIC == 0 {
            return false;
        }
        send(id, 4 << 8);
    }
    true
}

/// Manda un aviso a otro nucleo: primero a quien, despues que.
///
/// Con los timbres cerrados entre las dos: un handler del agente que toque un
/// timbre justo en el medio cambiaba el destinatario.
unsafe fn send(id: u64, command: u32) {
    let flags: u64;
    core::arch::asm!("pushfq", "pop {}", "cli", out(reg) flags);
    core::ptr::write_volatile((APIC + ICR_HIGH) as *mut u32, (id as u32) << 24);
    core::ptr::write_volatile((APIC + ICR_LOW) as *mut u32, command);
    if flags & (1 << 9) != 0 {
        core::arch::asm!("sti", options(nomem, nostack));
    }
}

pub fn wake(id: u64) {
    // SAFETY: el APIC lo dejo `install`, y el identity map lo cubre.
    unsafe {
        let apic = APIC;
        if apic == 0 {
            return;
        }
        send(id, WAKE_VECTOR as u32);
    }
}

/// Programa el timbre del buzon: un IPI que el agente se manda a este nucleo.
///
/// # Safety
///
/// `install` tiene que haber corrido antes: comparten el APIC.
pub unsafe fn install_doorbell() -> Result<kernel_core::channel::Doorbell, &'static str> {
    if APIC == 0 {
        return Err("the APIC is not on yet");
    }

    crate::idt::set_gate(MAILBOX_VECTOR as usize, irq_mailbox_stub as *const () as u64)?;

    // Dos escrituras, y en este orden: la primera dice a quien, la segunda
    // dispara la llamada. Al reves se mandaria a quien hubiera quedado antes.
    let target = (crate::smp::this_core() as u64) << 24;
    Ok(kernel_core::channel::Doorbell {
        writes: [
            (APIC + ICR_HIGH, target, 4),
            (APIC + ICR_LOW, MAILBOX_VECTOR as u64, 4),
        ],
        count: 2,
        id: MAILBOX_VECTOR as u32,
    })
}

// --- Los handlers del agente (D9) -------------------------------------------

/// Los numeros de timbre que se reservan para el agente.
///
/// **Abajo del cable a proposito.** El cable esta en 0x40 (grupo 4) y estos en
/// el grupo 3, asi que un aparato del agente que se vuelva loco no puede tapar
/// el cordon (D17, P6).
const AGENT_VECTOR: u8 = 0x31;

core::arch::global_asm!(
    r#"
.section .text
.globl AGENT_STUBS

// Un stub por ranura. Cada uno apila su numero de ranura y salta al comun: es
// la unica forma de que el codigo comun sepa a que handler llamar, porque el
// CPU no dice por que vector entro.
.macro AGENT_STUB n
agent_\n:
    push \n
    jmp agent_comun
.endm

AGENT_STUB 0
AGENT_STUB 1
AGENT_STUB 2
AGENT_STUB 3
AGENT_STUB 4
AGENT_STUB 5
AGENT_STUB 6
AGENT_STUB 7

// El prologo y el epilogo que D9 dice que pone el kernel. Salva lo que la
// convencion de llamadas permite pisar, llama, restaura, y avisa que atendio.
agent_comun:
"#,
    crate::percpu::entering!(),
    r#"
    push rax
    push rcx
    push rdx
    push rsi
    push rdi
    push r8
    push r9
    push r10
    push r11
    push rbx

    // La ranura quedo apilada antes de todo esto.
    mov rdi, [rsp + 80]

    mov rbx, rsp
    and rsp, -16
    call irq_agent_rust
    mov rsp, rbx

    pop rbx
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdi
    pop rsi
    pop rdx
    pop rcx
    pop rax

    // Sacar la ranura que apilo el stub.
    add rsp, 8
    iretq

.section .rodata
.balign 8
AGENT_STUBS:
    .quad agent_0, agent_1, agent_2, agent_3
    .quad agent_4, agent_5, agent_6, agent_7
"#
);

extern "C" {
    static AGENT_STUBS: [u64; kernel_core::handlers::MAX];
}

/// Llama al codigo del agente y avisa que se atendio.
#[no_mangle]
extern "sysv64" fn irq_agent_rust(slot: u64) {
    let slot = slot as usize;

    if let Some(h) = kernel_core::handlers::at(slot) {
        kernel_core::handlers::served(slot);
        // Con red (P5). Su fault llegaba al mismo lugar que uno del kernel y
        // detenia la maquina; ahora queda anotado, y a ese handler no se lo
        // llama mas: volveria a fallar en cada interrupcion.
        // SAFETY: la direccion salio de un reclamo vigente del agente, y el
        // identity map cubre toda la memoria. Lo que haya ahi puede ser
        // cualquier cosa — de eso se trata (P2).
        if h.fault.is_none() && !unsafe { crate::guarded::call(h.entry) } {
            let (cause, pc) = crate::idt::last()
                .map(|f| (f.cause, f.pc))
                .unwrap_or((kernel_core::fault::Cause::Unknown, 0));
            kernel_core::handlers::failed(slot, cause, pc);
            // SAFETY: la ranura esta instalada.
            unsafe { silence(slot) };
        }
    }

    // Pase lo que pase se avisa que se atendio: sin eso, el APIC no vuelve a
    // entregar ninguna de esta prioridad ni de las de abajo.
    // SAFETY: `install` dejo la direccion del APIC.
    unsafe { eoi() };
}

/// Por que entrada del IO-APIC entra cada ranura, si entra por un cable.
static mut ROUTES: [Option<(u64, u32)>; kernel_core::handlers::MAX] =
    [None; kernel_core::handlers::MAX];

/// Enmascara el cable de esa ranura.
unsafe fn silence(slot: usize) {
    if let Some((base, reg)) = ROUTES[slot] {
        ioapic_write(base, reg, IOAPIC_MASKED);
    }
}

/// Saca el handler de esa ranura.
///
/// # Safety
///
/// La ranura tiene que haber quedado instalada.
pub unsafe fn uninstall_agent(slot: usize) {
    if slot >= kernel_core::handlers::MAX {
        return;
    }
    silence(slot);
    ROUTES[slot] = None;
    // La entrada de la tabla vuelve al stub del kernel. Con un handler crudo
    // apuntaba directo al codigo del agente, que es justo lo que se va. Si el
    // aparato insiste, el stub no encuentra a quien llamar y solo avisa.
    let _ = crate::idt::set_gate(AGENT_VECTOR as usize + slot, AGENT_STUBS[slot]);
}

/// Rutea una interrupcion de aparato al codigo del agente.
///
/// # Safety
///
/// `install` tiene que haber corrido antes.
/// La direccion donde escriben los aparatos para disparar una interrupcion.
///
/// En x86_64 no hay un aparato en el medio: se le escribe al APIC local, y cual
/// es lo dicen los doce bits de arriba mas el numero del nucleo. Por eso aca la
/// MADT no hace falta para esto — la direccion se arma, no se lee de una tabla.
const MSI_BASE: u64 = 0xFEE0_0000;

/// Instala un handler para una interrupcion disparada por escritura (MSI).
///
/// # Safety
///
/// La entrada del handler tiene que estar en un reclamo vigente.
pub unsafe fn install_msi(
    slot: usize,
    raw: bool,
) -> Result<(u32, kernel_core::channel::Doorbell), kernel_core::handlers::Error> {
    use kernel_core::handlers::Error;

    if APIC == 0 {
        return Err(Error::NoSuchInterrupt);
    }
    // El mismo vector que usaria por cable: lo que cambia es como llega, no
    // quien lo atiende.
    let vector = AGENT_VECTOR + slot as u8;
    let target = if raw {
        kernel_core::handlers::at(slot).map(|h| h.entry).ok_or(Error::NoSuchInterrupt)?
    } else {
        AGENT_STUBS[slot]
    };
    crate::idt::set_gate(vector as usize, target).map_err(|_| Error::NoSuchInterrupt)?;

    // Y **no se toca el IOAPIC**: no hay cable que rutear. El aparato va a
    // escribir directo, que es todo el punto de MSI.
    let address = MSI_BASE | ((crate::smp::this_core() as u64) << 12);
    Ok((
        vector as u32,
        kernel_core::channel::Doorbell {
            writes: [(address, vector as u64, 4), (0, 0, 0)],
            count: 1,
            id: vector as u32,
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

    if APIC == 0 {
        return Err(Error::NoSuchInterrupt);
    }
    let Some(io) = hw.ioapic else {
        return Err(Error::NoSuchInterrupt);
    };
    let Some(reg) = ioapic_entry(&io, interrupt) else {
        return Err(Error::NoSuchInterrupt);
    };
    // El cable del serie no se entrega: seria quedarse sin cordon.
    if interrupt == hw.gsi_of(SERIAL_CABLE) {
        return Err(Error::IsKernels);
    }

    let vector = AGENT_VECTOR + slot as u8;

    // Con `raw` la tabla apunta directo al codigo del agente: ni prologo, ni
    // epilogo, ni EOI. Tiene que terminar en `iretq` y avisarle al APIC el
    // mismo.
    let target = if raw {
        kernel_core::handlers::at(slot).map(|h| h.entry).ok_or(Error::NoSuchInterrupt)?
    } else {
        AGENT_STUBS[slot]
    };

    crate::idt::set_gate(vector as usize, target).map_err(|_| Error::NoSuchInterrupt)?;

    ROUTES[slot] = Some((io.address, reg));
    ioapic_write(io.address, reg + 1, (crate::smp::this_core() as u32) << 24);
    ioapic_write(io.address, reg, vector as u32);

    // Como hacerla sonar a proposito: un IPI a este mismo nucleo con ese
    // vector. Entra por la misma puerta que si hubiera hablado el aparato.
    let target = (crate::smp::this_core() as u64) << 24;
    Ok(kernel_core::channel::Doorbell {
        writes: [(APIC + ICR_HIGH, target, 4), (APIC + ICR_LOW, vector as u64, 4)],
        count: 2,
        id: vector as u32,
    })
}
