//! Arrancar los otros nucleos en aarch64 (D13).
//!
//! # PSCI: se le pide al firmware
//!
//! ARM estandarizo una interfaz para esto, PSCI, y el firmware la implementa.
//! Se le dice "prende el nucleo tal y arrancalo en esta direccion" y el se
//! encarga. Comparado con lo que hay que hacer en x86_64, es un lujo.
//!
//! La llamada se hace con una instruccion que salta al nivel de abajo, y **cual
//! de las dos es depende de la maquina**: `hvc` si hay un hipervisor, `smc` si
//! el firmware esta en el mundo seguro. No se adivina: lo dice la FADT (P4).
//!
//! # El nucleo arranca crudo
//!
//! PSCI lo entrega con la MMU apagada, las caches apagadas y nada configurado.
//! Antes de tocar cualquier cosa del kernel tiene que ponerse las mismas tablas
//! de paginas que el resto, prender la MMU y cargar la tabla de excepciones.
//!
//! El orden importa: **los atomicos no funcionan con la MMU apagada**. Con la
//! MMU apagada toda la memoria se comporta como si fuera un dispositivo, y ahi
//! las instrucciones de acceso exclusivo —que es como esta hecho un atomico— no
//! estan garantizadas. Avisar que se llego antes de prender la MMU seria
//! escribir en el aire.

use kernel_core::acpi::Psci;
use kernel_core::cores;

/// Que bits del registro de identidad son el numero del nucleo. Son cuatro partes
/// de ocho, y **la de arriba no esta pegada a las demas**: en el medio hay banderas.
const AFFINITY: u64 = 0xFF_00FF_FFFF;

/// 16 KiB de pila para cada nucleo. Alcanza de sobra: van a correr codigo del
/// agente, que trae la suya.
const STACK_SIZE: usize = 16 * 1024;

#[repr(C, align(16))]
struct Stacks([[u8; STACK_SIZE]; cores::MAX]);

static mut STACKS: Stacks = Stacks([[0; STACK_SIZE]; cores::MAX]);

// Lo que el nucleo de arranque deja anotado para que los demas se configuren
// igual que el. Se leen con la MMU apagada, asi que tienen que estar alineados.
#[no_mangle]
static mut AP_MAIR: u64 = 0;
#[no_mangle]
static mut AP_TCR: u64 = 0;
#[no_mangle]
static mut AP_TTBR0: u64 = 0;
#[no_mangle]
static mut AP_VBAR: u64 = 0;
#[no_mangle]
static mut AP_STACKS: u64 = 0;
#[no_mangle]
static mut AP_SCTLR: u64 = 0;
#[no_mangle]
static mut AP_CNTKCTL: u64 = 0;

/// El identificador de PSCI para "prender un nucleo", en su version de 64 bits.
const CPU_ON: u64 = 0xC400_0003;

core::arch::global_asm!(
    r#"
.section .text
.globl ap_entry

// Aca aterriza un nucleo recien prendido. Llega con la MMU apagada y x0 con el
// numero de ranura, que es el `context id` que le pasamos a PSCI.
ap_entry:
    mov  x19, x0                      // la ranura, a un registro que sobreviva

    // Donde hay EL2, el firmware entrega los nucleos ahi, aunque el que los pide
    // este en EL1. Se baja, por lo mismo que el de arranque.
    mrs  x1, currentel
    cmp  x1, #(2 << 2)
    b.ne 2f
    mov  x1, #(1 << 31)
    msr  hcr_el2, x1
    isb
    mrs  x1, cnthctl_el2
    orr  x1, x1, #3
    msr  cnthctl_el2, x1
    msr  cntvoff_el2, xzr
    mov  x1, #0x33ff
    msr  cptr_el2, x1
    msr  hstr_el2, xzr
    // Y que EL1 llegue a los registros del GICv3, si el procesador los trae.
    mrs  x1, id_aa64pfr0_el1
    ubfx x1, x1, #24, #4
    cbz  x1, 1f
    mrs  x1, S3_4_C12_C9_5            // ICC_SRE_EL2
    orr  x1, x1, #1
    orr  x1, x1, #8
    msr  S3_4_C12_C9_5, x1
    isb
    msr  S3_4_C12_C11_0, xzr          // ICH_HCR_EL2
1:
    mrs  x1, midr_el1
    msr  vpidr_el2, x1
    mrs  x1, mpidr_el1
    msr  vmpidr_el2, x1
    // EL1 arranca con la MMU apagada y los bits que la arquitectura manda.
    movz x1, #0x0800
    movk x1, #0x30D0, lsl #16
    msr  sctlr_el1, x1
    adr  x1, 2f
    msr  elr_el2, x1
    mov  x1, #0x3c5
    msr  spsr_el2, x1
    isb
    eret
2:
    // Las mismas tablas que usa el nucleo de arranque.
    adrp x1, AP_MAIR
    ldr  x1, [x1, :lo12:AP_MAIR]
    msr  mair_el1, x1

    adrp x1, AP_TCR
    ldr  x1, [x1, :lo12:AP_TCR]
    msr  tcr_el1, x1

    adrp x1, AP_TTBR0
    ldr  x1, [x1, :lo12:AP_TTBR0]
    msr  ttbr0_el1, x1

    dsb  sy
    isb
    tlbi vmalle1
    dsb  sy
    isb

    adrp x1, AP_CNTKCTL
    ldr  x1, [x1, :lo12:AP_CNTKCTL]
    msr  cntkctl_el1, x1

    // MMU, caches y todo lo demas, **tal cual lo tiene el de arranque**. Sumarle
    // bits a lo que trajera del reset era tener dos nucleos con reglas distintas.
    adrp x1, AP_SCTLR
    ldr  x1, [x1, :lo12:AP_SCTLR]
    ic   iallu
    dsb  sy
    isb
    msr  sctlr_el1, x1
    isb

    // Y destrabar los registros SIMD, que arrancan atrapados.
    //
    // Esto no es una optimizacion: el compilador usa los registros anchos para
    // copiar structs, asi que **cualquier** codigo de Rust puede pisar uno sin
    // que se lo pida. Con CPACR_EL1 en cero eso es una excepcion, y como el
    // handler de faults tambien copia structs, el fault se repite adentro del
    // handler y el nucleo entra en un bucle del que no sale ni para avisar.
    //
    // El nucleo de arranque no lo necesitaba porque se lo dejo hecho UEFI. Uno
    // arrancado por PSCI viene con los valores de reset, y ahi esta atrapado —
    // exactamente la clase de diferencia entre nucleos que no se ve hasta que
    // el segundo hace algo que el primero hacia gratis.
    mov  x1, #(3 << 20)
    msr  cpacr_el1, x1
    isb

    // La tabla de excepciones. Desde aca un fault se captura en vez de matar.
    adrp x1, AP_VBAR
    ldr  x1, [x1, :lo12:AP_VBAR]
    msr  vbar_el1, x1
    isb

    // Su pila: la base del arreglo mas su ranura por el tamano de cada una.
    adrp x1, AP_STACKS
    ldr  x1, [x1, :lo12:AP_STACKS]
    mov  x2, #(16 * 1024)
    madd x1, x19, x2, x1
    add  x1, x1, x2                   // la cima: crece hacia abajo
    mov  sp, x1

    mov  x0, x19
    bl   ap_main

    // `ap_main` no vuelve. Si volviera, quedarse quieto es mejor que seguir.
1:  wfe
    b    1b
"#
);

extern "C" {
    fn ap_entry();
}

/// Lo primero que corre un nucleo nuevo con todo ya configurado.
#[no_mangle]
extern "C" fn ap_main(slot: u64) -> ! {
    let mpidr: u64;
    // El identificador de este nucleo, tal como lo nombra la maquina. Los bits
    // de arriba son banderas, no parte del numero.
    unsafe { core::arch::asm!("mrs {}, mpidr_el1", out(reg) mpidr, options(nomem, nostack)) };

    // Su propio bloque privado y su tabla de excepciones.
    unsafe {
        let _ = crate::vectors::install(slot as usize);
    }

    // Su interfaz del GIC encendida y el despertador habilitado, que es lo que
    // le permite dormir sin quedarse sordo.
    let ready = unsafe { crate::irq::prepare_worker() }.is_ok();

    if !ready {
        // Sin despertador no puede recibir trabajo. **No avisa que llego**: antes
        // si, y el kernel informaba listo a un nucleo que no iba a atender nunca.
        loop {
            unsafe { core::arch::asm!("wfe", options(nomem, nostack)) }
        }
    }

    cores::arrived(slot as usize, mpidr & AFFINITY);

    // Y a esperar trabajo de verdad: duerme hasta que el nucleo del protocolo
    // le deje algo en el buzon y lo despierte.
    unsafe { kernel_core::work::serve(&mut crate::platform(), slot as usize) }
}

/// Anota la configuracion que van a copiar los nucleos nuevos.
///
/// # Safety
///
/// Solo desde el nucleo de arranque, y con la MMU ya configurada.
pub unsafe fn prepare() {
    core::arch::asm!("mrs {}, mair_el1", out(reg) AP_MAIR, options(nomem, nostack));
    core::arch::asm!("mrs {}, tcr_el1", out(reg) AP_TCR, options(nomem, nostack));
    core::arch::asm!("mrs {}, ttbr0_el1", out(reg) AP_TTBR0, options(nomem, nostack));
    core::arch::asm!("mrs {}, vbar_el1", out(reg) AP_VBAR, options(nomem, nostack));
    core::arch::asm!("mrs {}, sctlr_el1", out(reg) AP_SCTLR, options(nomem, nostack));
    core::arch::asm!("mrs {}, cntkctl_el1", out(reg) AP_CNTKCTL, options(nomem, nostack));
    AP_STACKS = core::ptr::addr_of!(STACKS) as u64;

    // Y empujarlo hasta la memoria. El nucleo nuevo lee esto —y sus primeras
    // instrucciones— con la MMU apagada, o sea **sin pasar por la cache**: lo que
    // quedo en la de este nucleo para el no existe. En QEMU no hay caches y
    // andaba igual.
    for (start, bytes) in [
        (core::ptr::addr_of!(AP_MAIR) as u64, 8),
        (core::ptr::addr_of!(AP_TCR) as u64, 8),
        (core::ptr::addr_of!(AP_TTBR0) as u64, 8),
        (core::ptr::addr_of!(AP_VBAR) as u64, 8),
        (core::ptr::addr_of!(AP_SCTLR) as u64, 8),
        (core::ptr::addr_of!(AP_CNTKCTL) as u64, 8),
        (core::ptr::addr_of!(AP_STACKS) as u64, 8),
        (ap_entry as *const () as u64, 1024),
    ] {
        crate::smmu::publish(start, bytes);
    }
}

/// El identificador de este nucleo.
pub fn this_core() -> u64 {
    let mpidr: u64;
    unsafe { core::arch::asm!("mrs {}, mpidr_el1", out(reg) mpidr, options(nomem, nostack)) };
    mpidr & AFFINITY
}

/// Le pide al firmware que prenda un nucleo.
///
/// # Safety
///
/// `prepare` tiene que haberse llamado antes.
pub unsafe fn start(psci: Option<Psci>, id: u64, slot: usize) -> Result<(), cores::Error> {
    let Some(p) = psci else {
        return Err(cores::Error::NoMechanism);
    };

    let entry = ap_entry as *const () as u64;
    let state = call_it(p.use_hvc, CPU_ON, id, entry, slot as u64);

    // PSCI devuelve 0 en exito y un negativo en error.
    if state != 0 {
        return Err(cores::Error::NeverArrived);
    }
    Ok(())
}

/// Una llamada PSCI.
///
/// Los registros del x4 al x17 se declaran pisados porque la convencion de
/// llamadas de ARM permite que el firmware los use: si no se dijera, el
/// compilador podria dejar algo vivo ahi y encontrarlo cambiado al volver.
unsafe fn call_it(use_hvc: bool, function: u64, a1: u64, a2: u64, a3: u64) -> i64 {
    let outcome: i64;
    if use_hvc {
        core::arch::asm!(
            "hvc #0",
            inout("x0") function => outcome,
            inout("x1") a1 => _, inout("x2") a2 => _, inout("x3") a3 => _,
            lateout("x4") _, lateout("x5") _, lateout("x6") _, lateout("x7") _,
            lateout("x8") _, lateout("x9") _, lateout("x10") _, lateout("x11") _,
            lateout("x12") _, lateout("x13") _, lateout("x14") _, lateout("x15") _,
            lateout("x16") _, lateout("x17") _,
        );
    } else {
        core::arch::asm!(
            "smc #0",
            inout("x0") function => outcome,
            inout("x1") a1 => _, inout("x2") a2 => _, inout("x3") a3 => _,
            lateout("x4") _, lateout("x5") _, lateout("x6") _, lateout("x7") _,
            lateout("x8") _, lateout("x9") _, lateout("x10") _, lateout("x11") _,
            lateout("x12") _, lateout("x13") _, lateout("x14") _, lateout("x15") _,
            lateout("x16") _, lateout("x17") _,
        );
    }
    outcome
}
