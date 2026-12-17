//! `blob.bin`: la distribucion reemplazable de D19/D20.
//!
//! # Que es esto y que no
//!
//! **No es el kernel.** Es codigo del agente pre-armado — exactamente lo que un
//! agente hubiera subido por el cable, pero ya compilado y puesto en la
//! particion, para que la maquina arranque sola sin que haya nadie del otro
//! lado (D20). Por eso no comparte una sola linea con los crates del kernel: lo
//! unico que tiene para pedirle a la maquina son los once verbos.
//!
//! # Como lo llama el kernel
//!
//! El firmware lo trae de la particion (D25: adentro de la ventana, porque solo
//! el firmware sabe leer FAT32), el kernel lo copia a memoria que reclamo y
//! **salta al byte cero**, sin privilegio (D29). El acuerdo es corto:
//!
//! - Entra con **su propia direccion** en el primer registro de argumento. Es
//!   lo unico que recibe, y alcanza: todo lo demas lo pide por la ventanilla.
//! - Para pedirle algo al kernel usa la puerta de servicio, que atiende **un**
//!   pedido y devuelve el control.
//! - Para terminar usa la otra puerta, con el valor que quiera dejar.
//!
//! Ojo con una confusion que quedo escrita en la documentacion vieja: el blob
//! **no** recibe un puntero a una funcion del kernel. Eso era cierto cuando
//! corria con privilegio completo; desde que corre sin privilegio (D29) no
//! puede llamar a una funcion del kernel ni aunque supiera donde esta, y el
//! camino es la puerta.

#![no_std]
#![no_main]

mod cbor;
mod gate;
mod kernel;
mod nvme;

use core::panic::PanicInfo;

/// Lo que deja si su propia direccion no tiene sentido. Distinguirlo importa:
/// significa que el acuerdo de entrada cambio, y eso no se ve como una falla — se
/// ve como un blob que no hace nada.
const BAD_ENTRY: u64 = 0xBADE;
/// Lo que deja si la maquina no informa donde se configura PCIe.
const NO_PCIE: u64 = 0xBADB;
/// Y lo que deja si recorrio el bus y no habia ningun NVMe.
const NO_DISK: u64 = 0xBADD;
/// Lo que deja si el controlador no llego a estar listo.
const NO_START: u64 = 0xBAD7;
/// Y si no dijo de que tamano es.
const NO_SIZE: u64 = 0xBAD6;
/// Si no se le pudo crear una cola de datos.
const NO_QUEUE: u64 = 0xBAD4;
/// Y si el disco no tiene un payload que cargar. **No es una falla**: un disco
/// sin grabar es un caso legitimo, y D20 dice que el blob es ignorable.
const NO_PAYLOAD: u64 = 0xB105;

/// Como se identifica un controlador NVMe en el bus: **no** por fabricante y
/// modelo, sino por lo que hace. Los tres bytes son clase, subclase e interfaz
/// de programacion, y juntos quieren decir "almacenamiento / no volatil / NVMe".
///
/// Buscar asi es lo que hace que este cargador ande contra cualquier NVMe y no
/// contra el de QEMU (P4). Con una placa de red no se puede —`02.00.00` solo
/// dice "ethernet" y cada modelo tiene sus registros—, y por eso D19 pone el
/// disco primero: el driver de disco es el unico que sirve para todos.
const NVME_CLASS: u32 = 0x01_08_02;

/// Cuanto ocupa la ventana de configuracion de un bus.
const BUS_WINDOW: u64 = 1 << 20;

/// Por donde entra. Tiene que ser lo primero del binario porque el kernel salta
/// al byte cero; de eso se encarga `blob.ld`.
///
/// En x86_64 va `win64` **a proposito**: el kernel se compila para UEFI, donde
/// la ABI de C es la de Windows, y el primer argumento viaja en `rcx`. Compilado
/// para bare-metal, un `extern "C"` lo buscaria en `rdi` y leeria basura. La
/// convencion la pone el *target*, no el silicio.
#[cfg(target_arch = "x86_64")]
#[no_mangle]
#[link_section = ".text.entry"]
pub extern "win64" fn blob_entry(base: u64) -> ! {
    run(base)
}

/// En aarch64 hay una sola convencion y el primer argumento va en `x0`.
#[cfg(target_arch = "aarch64")]
#[no_mangle]
#[link_section = ".text.entry"]
pub extern "C" fn blob_entry(base: u64) -> ! {
    run(base)
}

/// Recorre PCIe y devuelve el primer NVMe: como lo nombra el bus, y donde estan
/// sus registros.
///
/// **No alcanza con mirar el primer bus.** En una maquina de verdad el disco suele
/// colgar de un puente, en un bus propio, y en el cero no hay ninguno. Se empieza
/// por el primero y cada puente que aparece suma el que tiene del otro lado.
///
/// Y si asi no aparece, los demas. Una maquina grande tiene **varias raices**, y a
/// las otras no se llega por ningun puente de esta: cuales son lo dice ACPI en un
/// lenguaje que no se interpreta, asi que se miran todos. Cuesta, y por eso va
/// segundo.
fn find_nvme(k: &mut kernel::Session, pcie: &kernel::Bus) -> Option<(u64, u64)> {
    // Que buses falta mirar, un bit cada uno. Cuatro numeros y no un arreglo: son
    // 256 bits, y poner un arreglo en cero puede terminar en un `memset`, que en
    // un blob no existe.
    let (mut b0, mut b1, mut b2, mut b3) = (0u64, 0u64, 0u64, 0u64);
    let mark = |words: (&mut u64, &mut u64, &mut u64, &mut u64), bus: u64| {
        let bit = 1u64 << (bus % 64);
        match bus / 64 {
            0 => *words.0 |= bit,
            1 => *words.1 |= bit,
            2 => *words.2 |= bit,
            _ => *words.3 |= bit,
        }
    };
    mark((&mut b0, &mut b1, &mut b2, &mut b3), pcie.first);

    let mut bus = pcie.first;
    let mut everywhere = false;
    loop {
        if bus > pcie.last {
            if everywhere {
                return None;
            }
            everywhere = true;
            bus = pcie.first;
        }
        let word = match bus / 64 {
            0 => b0,
            1 => b1,
            2 => b2,
            _ => b3,
        };
        // En la segunda vuelta, justo los que la primera salteo.
        if (word & (1 << (bus % 64)) == 0) != everywhere {
            bus += 1;
            continue;
        }
        let cfg = k.claim_at(pcie.base + (bus - pcie.first) * BUS_WINDOW, BUS_WINDOW)?;
        let mut slot = 0u64; // dispositivo y funcion juntos
        while slot < 256 {
            let at = slot << 12;
            // Un lugar vacio del bus se lee como todos unos: no hay nadie que
            // conteste y el bus devuelve eso en vez de fallar.
            let who = k.read_u32(cfg.handle, at).unwrap_or(0xFFFF_FFFF);
            if who == 0xFFFF_FFFF || who == 0 {
                // Sin la funcion cero no hay ninguna de las otras.
                slot += if slot % 8 == 0 { 8 } else { 1 };
                continue;
            }
            let class = k.read_u32(cfg.handle, at + 8).unwrap_or(0) >> 8;
            let header = k.read_u32(cfg.handle, at + 12).unwrap_or(0) >> 16;

            if class == NVME_CLASS {
                // Que responda a accesos de memoria y que pueda ser maestro del
                // bus: sin lo segundo no puede leer sus propias colas, que viven
                // en RAM.
                k.write_u16(cfg.handle, at + 4, 0x0006);
                let window = bar0(k, cfg.handle, at);
                k.release(cfg.handle);
                return Some((bus << 8 | slot, window?));
            }
            if header & 0x7F == 1 {
                // Un puente: del otro lado hay un bus, y su numero lo dice el.
                let next = k.read_u32(cfg.handle, at + 0x18).unwrap_or(0) >> 8 & 0xFF;
                if next as u64 > bus && !everywhere {
                    mark((&mut b0, &mut b1, &mut b2, &mut b3), next as u64);
                }
            }
            // El bit 7 del encabezado dice si tiene mas funciones.
            slot += if slot % 8 == 0 && header & 0x80 == 0 { 8 } else { 1 };
        }
        // La ventana de configuracion se devuelve siempre: encontrar o no
        // encontrar no cambia que se la habia pedido prestada.
        k.release(cfg.handle);
        bus += 1;
    }
}

/// Donde tiene sus registros el aparato: su primer BAR.
///
/// Un BAR de 64 bits ocupa **dos** ranuras —los bits 2:1 en `10` dicen que la
/// mitad de arriba esta en la siguiente— y leer solo la primera da una direccion
/// truncada, que es peor que ninguna.
fn bar0(k: &mut kernel::Session, cfg: u64, at: u64) -> Option<u64> {
    let low = k.read_u32(cfg, at + 0x10)?;
    let wide = (low & 0x6) == 0x4;
    let high = if wide { k.read_u32(cfg, at + 0x14)? } else { 0 };
    Some(((high as u64) << 32) | ((low & !0xF) as u64))
}

fn run(base: u64) -> ! {
    // Que la direccion propia haya llegado se comprueba, no se supone: si el
    // acuerdo de entrada se rompiera, todo lo que sigue apuntaria a cualquier
    // lado y el sintoma no se pareceria a la causa.
    if base == 0 || base % 4096 != 0 {
        gate::finish(BAD_ENTRY);
    }

    let mut k = kernel::Session::new();
    k.learn_the_clock();

    // Lo primero que necesita cualquier driver: donde preguntarle al bus. El
    // kernel publica la ventana de configuracion, no lo que hay conectado (D4).
    let Some(pcie) = k.pcie() else {
        gate::finish(NO_PCIE);
    };
    let Some((bdf, window)) = find_nvme(&mut k, &pcie) else {
        gate::finish(NO_DISK);
    };
    let Some(mut disk) = nvme::Nvme::start(&mut k, bdf, window) else {
        gate::finish(NO_START);
    };

    // Y aca el blob deja de ser una demostracion y es **el cargador de D19**:
    // trae del disco un programa que no estaba en la particion y comprueba que
    // llego entero.
    let loaded = fetch(&mut k, &mut disk);

    // El disco se apaga y se devuelve todo lo que se le habia reclamado, haya
    // salido bien o no. El que venga despues —el agente, por el cable— se
    // encontraba los registros del disco tomados por alguien que ya no existia.
    disk.stop(&mut k);

    match loaded {
        Err(why) => gate::finish(why),
        Ok(payload) => {
            gate::make_runnable(payload.start, payload.bytes);
            // Se lo llama como una funcion y se devuelve lo que deje. Puede
            // volver porque corre con el mismo privilegio que el blob y en su
            // misma pila: es codigo del agente llamando a codigo del agente, que
            // es exactamente lo que D20 dice que es el blob.
            //
            // **Su memoria no se devuelve.** Lo que cargo puede haber dejado algo
            // funcionando ahi —un handler, un trabajo en otro nucleo— y eso no lo
            // sabe el cargador.
            //
            // SAFETY: la direccion salio de la cabecera, cae adentro de lo que se
            // reclamo, y la suma dio bien. Si igual estuviera mal, el fault vuelve
            // como dato y el arranque sigue (P5).
            let program: extern "C" fn() -> u64 = unsafe { core::mem::transmute(payload.entry) };
            gate::finish(program())
        }
    }
}

/// Del disco a la memoria. Si no se puede, con que valor contarlo.
fn fetch(k: &mut kernel::Session, disk: &mut nvme::Nvme) -> Result<nvme::Payload, u64> {
    let ns = disk.namespace(k, 1).ok_or(NO_SIZE)?;
    disk.data_queue(k).ok_or(NO_QUEUE)?;
    disk.load(k, &ns).ok_or(NO_PAYLOAD)
}

/// Un panic no puede contar nada —no hay por donde—, asi que sale por la misma
/// puerta con un valor distinto. Que el arranque siga es cosa del kernel: un
/// blob que falla vuelve como fault y la maquina sigue hasta el protocolo (P5).
#[panic_handler]
fn panicked(_: &PanicInfo) -> ! {
    gate::finish(0xDEAD)
}
