//! UART 16550 en COM1. El cordón umbilical (D5).
//!
//! Puertos de E/S fijos, sin enumeración PCI: es el driver más chico que existe
//! y por eso es el único que el kernel lleva adentro (D4).

const COM1: u16 = 0x3F8;

const DATA: u16 = COM1; // + Divisor Latch Low cuando DLAB=1
const IER: u16 = COM1 + 1; // + Divisor Latch High cuando DLAB=1
const FCR: u16 = COM1 + 2;
const LCR: u16 = COM1 + 3;
const MCR: u16 = COM1 + 4;
const LSR: u16 = COM1 + 5;

/// Un byte de memoria del aparato que no hace nada: sirve para saber si hay uno.
const SCRATCH: u16 = COM1 + 7;

const LSR_OVERRUN: u8 = 1 << 1; // llego un byte y no habia donde ponerlo
const LSR_BREAK: u8 = 1 << 4; // cortaron la linea: no es un byte
const LSR_DATA_READY: u8 = 1 << 0; // hay un byte esperando en la FIFO de entrada
const LSR_THR_EMPTY: u8 = 1 << 5; // el registro de salida quedo libre

unsafe fn outb(port: u16, value: u8) {
    core::arch::asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack));
}

unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    core::arch::asm!("in al, dx", out("al") value, in("dx") port, options(nomem, nostack));
    value
}

/// Si del otro lado de los puertos hay un UART.
///
/// Una PC de hoy puede no traer ninguno, y entonces todo lo que se lee son unos:
/// "hay un byte esperando", siempre. El blob no arrancaba nunca, cancelado por
/// alguien que no existia.
static mut PRESENT: bool = false;

pub fn present() -> bool {
    unsafe { PRESENT }
}

/// Si cortaron la linea y todavia no se atendio.
static mut BROKEN: bool = false;

/// El estado de la linea.
///
/// Se lee siempre por aca porque leerlo **borra** el aviso de que se perdio un
/// byte, y ese numero se cuenta: un pedido incompleto sin explicacion es un
/// misterio.
///
/// Por lo mismo se anota aca si cortaron la linea: leerlo tambien borra eso, y
/// quien lee para escribir no puede comerse un aviso que es del que recibe.
unsafe fn line_status() -> u8 {
    let s = inb(LSR);
    if s & LSR_BREAK != 0 {
        BROKEN = true;
    }
    if s & LSR_OVERRUN != 0 {
        kernel_core::serial::missed();
    }
    s
}

pub fn init() {
    unsafe {
        // Dos valores distintos: un puerto vacio puede devolver uno cualquiera,
        // pero no los dos que se escribieron.
        outb(SCRATCH, 0x5A);
        let first = inb(SCRATCH) == 0x5A;
        outb(SCRATCH, 0xA5);
        PRESENT = first && inb(SCRATCH) == 0xA5;
        if !PRESENT {
            return;
        }
        outb(IER, 0x00); // sin interrupciones: por ahora se sondea
        outb(LCR, 0x80); // DLAB=1 para fijar la velocidad
        outb(DATA, 0x01); // divisor = 1  ->  115200 baud
        outb(IER, 0x00);
        outb(LCR, 0x03); // 8 bits, sin paridad, 1 stop; DLAB=0
        outb(FCR, 0xC7); // FIFO encendida y vaciada, umbral 14 bytes
        outb(MCR, 0x0B); // DTR + RTS + OUT2
    }
}

pub fn write_byte(b: u8) {
    if !present() {
        return;
    }
    unsafe {
        while line_status() & LSR_THR_EMPTY == 0 {
            core::hint::spin_loop();
        }
        outb(DATA, b);
    }
}

/// Le dice al UART que levante la mano cuando llegue un byte.
///
/// Hasta que no se llama esto, el UART recibe en silencio y hay que preguntarle.
pub fn enable_rx_interrupt() {
    if !present() {
        return;
    }
    // Bit 0 del registro de habilitacion: avisar cuando haya dato disponible. Bit 2:
    // cuando pase algo en la linea, que es como llega el corte. Sin el, el corte no
    // despertaba a nadie: se lo veia recien con el byte siguiente, y para entonces
    // ya no se sabia cuales eran de antes y cuales de despues.
    unsafe { outb(IER, 0x05) };
}

/// Levanta un byte si hay alguno esperando. No bloquea.
pub fn read_byte() -> Option<u8> {
    if !present() {
        return None;
    }
    unsafe {
        loop {
            let ready = line_status() & LSR_DATA_READY != 0;
            if BROKEN {
                // El corte deja un cero en la cola, que nadie mando, y puede haber
                // algo de antes adelante. Se vacia entera: lo que siga al corte llega
                // despues, porque el que corta espera un momento.
                BROKEN = false;
                while inb(LSR) & LSR_DATA_READY != 0 {
                    inb(DATA);
                }
                kernel_core::serial::start_over();
                continue;
            }
            return if ready { Some(inb(DATA)) } else { None };
        }
    }
}
