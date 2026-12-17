//! El buffer entre el timbre del cable y el bucle del protocolo.
//!
//! # Por que hace falta
//!
//! Hasta ahora el bucle del protocolo le preguntaba al UART byte por byte, para
//! siempre. Eso quemaba un nucleo entero.
//!
//! Con el timbre —la interrupcion— el nucleo puede dormir. Pero el que atiende
//! el timbre no es el bucle: es un pedazo de codigo aparte que corre en medio de
//! lo que sea que estuviera pasando, y que tiene que ser cortito. Asi que la
//! division es:
//!
//! - **el que atiende el timbre** vacia la cola del UART y deja los bytes aca
//! - **el bucle** los saca de aca cuando despierta
//!
//! # Por que el que atiende tiene que vaciar la cola
//!
//! Porque el UART **mantiene el timbre sonando mientras haya un byte sin leer**.
//! Si el que atiende solo dijera "ya te oi" y no leyera nada, el timbre volveria
//! a sonar de inmediato, para siempre. La maquina no se cuelga pero no avanza.
//!
//! # Por que no hacen falta atomicos
//!
//! Escribe uno solo (el que atiende) y lee uno solo (el bucle), **en el mismo
//! nucleo**. No hay dos CPUs mirando esto a la vez. Lo unico que hay que cuidar
//! es que el bucle no sea interrumpido a mitad de sacar un byte, y de eso se
//! encarga el bucle corriendo con el timbre apagado salvo justo cuando duerme.

/// Cuantos bytes aguanta sin que el bucle los saque.
///
/// **Tiene que entrar un pedido entero, y por eso son 64 KiB y no 4.** El
/// razonamiento viejo era que los bytes llegan de a poco y el bucle los saca
/// enseguida, asi que alcanzaba con aguantar una rafaga entre dos despertadas.
/// Eso valia mientras el kernel volvia rapido al bucle; dejo de valer cuando
/// empezo a hacer cosas lentas —programar el IOMMU espera a que se vacie una
/// cola de comandos— con bytes llegando mientras tanto.
///
/// El sintoma no se parecia a la causa: un `mem.write` de 4 KiB colgaba la
/// maquina. Se perdian bytes, el pedido quedaba incompleto, y el kernel
/// esperaba para siempre el resto de un CBOR que ya no venia. Prometer pedidos
/// de 64 KiB con un buzon de 4 era prometer lo que el buzon no sostiene.
const SIZE: usize = 64 * 1024 + 1;

static mut RING: [u8; SIZE] = [0; SIZE];
/// Donde escribe el que atiende el timbre.
static mut WRITE_AT: usize = 0;
/// Donde lee el bucle.
static mut READ_AT: usize = 0;
/// Cuantos bytes se perdieron por no haber lugar.
///
/// Se cuentan en vez de taparlos: un pedido al que le falta un byte se ve como
/// CBOR malformado, y sin este numero seria un misterio.
static mut DROPPED: u64 = 0;

/// Guarda un byte que acaba de llegar.
///
/// Lo llama el que atiende el timbre.
///
/// # Safety
///
/// Solo desde el nucleo que atiende el cable, y sin que el bucle este a mitad
/// de un `pop`.
pub unsafe fn push(b: u8) {
    let e = WRITE_AT;
    let next_one = (e + 1) % SIZE;
    if next_one == READ_AT {
        // Lleno. Se descarta el que llega y se cuenta.
        DROPPED += 1;
        return;
    }
    (*core::ptr::addr_of_mut!(RING))[e] = b;
    WRITE_AT = next_one;
}

/// Saca el byte mas viejo, si hay.
///
/// # Safety
///
/// Solo desde el bucle, y con el timbre apagado.
pub unsafe fn pop() -> Option<u8> {
    if READ_AT == WRITE_AT {
        return None;
    }
    let b = (*core::ptr::addr_of!(RING))[READ_AT];
    READ_AT = (READ_AT + 1) % SIZE;
    Some(b)
}

/// Anota que el **aparato** perdio un byte, antes de que llegara aca.
///
/// Su cola es de dieciseis. Si el nucleo tarda en atenderla, los que siguen se
/// pierden sin haber pasado por este anillo: el contador decia cero mientras
/// faltaban bytes.
pub fn missed() {
    unsafe { DROPPED += 1 };
}

/// Cuantos bytes se perdieron por falta de lugar, aca o en el aparato.
pub fn dropped() -> u64 {
    unsafe { DROPPED }
}

/// Cuantos bytes aguanta el anillo. Se publica para que el agente sepa contra
/// que esta escribiendo en vez de descubrirlo perdiendo un pedido (P4).
///
/// Uno menos que el arreglo: lleno y vacio se distinguen dejando siempre un
/// lugar sin usar.
pub fn capacity() -> usize {
    SIZE - 1
}

/// Cuantas veces pidieron arrancar de cero, y si hay uno sin mirar.
static mut BREAKS: u64 = 0;
static mut BROKEN: bool = false;

/// Del otro lado cortaron la linea a proposito: lo que estaba llegando no sigue.
///
/// Es la senal de *break* del puerto serie, y existe desde los teletipos: la linea
/// se deja en cero mas de lo que dura un caracter, asi que **no es un byte** y no se
/// puede confundir con ninguno. Por eso sirve para esto. Cualquier marca adentro de
/// los datos podria venir adentro de un pedido —por ahi viaja codigo maquina—, que
/// es lo mismo por lo que el cable va crudo (D26).
///
/// Lo usa quien se engancha sin saber en que quedo el anterior (D14): sin esto, lo
/// primero que decia se le pegaba a medio pedido de otro. Y podia completarlo.
///
/// # Safety
///
/// Lo mismo que `push`.
pub unsafe fn start_over() {
    READ_AT = WRITE_AT;
    BROKEN = true;
    BREAKS += 1;
}

/// Si cortaron desde la ultima vez que se pregunto.
///
/// # Safety
///
/// Lo mismo que `pop`.
pub unsafe fn take_break() -> bool {
    core::mem::replace(&mut *core::ptr::addr_of_mut!(BROKEN), false)
}

pub fn breaks() -> u64 {
    unsafe { BREAKS }
}

/// Pedidos que quedaron por la mitad y se descartaron.
///
/// Pasa cuando el que hablaba se fue en el medio. Se cuentan por lo mismo que los
/// bytes perdidos: sin el numero, un pedido que desaparece es un misterio.
static mut ABANDONED: u64 = 0;

/// Anota uno. Lo llama el bucle, que es uno solo.
pub fn abandon() {
    unsafe { ABANDONED += 1 };
}

pub fn abandoned() -> u64 {
    unsafe { ABANDONED }
}
