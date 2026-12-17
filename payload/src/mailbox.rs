//! El buzon de `listen` (D28), del lado del agente.
//!
//! Lo armo `launch.rs` y se lo entrego al kernel; de aca en mas se le escribe y se le lee
//! directo, sin verbos: este nucleo corre con privilegio y la memoria es suya.
//!
//! Los indices dan la vuelta: son contadores de 32 bits que solo suben, y la posicion es el
//! resto. Se restan con `wrapping_sub` y en 32 bits, que es lo que hace el kernel. En 64
//! bits daria, justo despues de la vuelta, un numero enorme en vez de una diferencia chica.

use core::sync::atomic::{AtomicU32, Ordering};
use payload::inside::Kernel;
use verbs::gate;
use verbs::kernel::Channel;

pub struct Mailbox {
    base: u64,
    capacity: u32,
    channel: Channel,
}

impl Mailbox {
    /// # Safety
    ///
    /// `base` es un buzon ya armado y adoptado con ese acuerdo, de nadie mas que el kernel.
    pub unsafe fn new(base: u64, capacity: u32, channel: Channel) -> Self {
        Self { base, capacity, channel }
    }

    fn index(&self, which: usize) -> &AtomicU32 {
        // SAFETY: el acuerdo dice que ahi hay un entero alineado, y el buzon esta vivo.
        unsafe { &*((self.base + self.channel.layout[which] as u64) as *const AtomicU32) }
    }

    fn ring_at(&self, second: bool, pos: u32) -> *mut u8 {
        let rings = self.base + self.channel.layout[Channel::RINGS] as u64;
        (rings + second as u64 * self.capacity as u64 + (pos & (self.capacity - 1)) as u64)
            as *mut u8
    }
}

impl Kernel for Mailbox {
    fn ask(&mut self, bytes: &[u8]) -> usize {
        let head = self.index(Channel::REQUEST_HEAD).load(Ordering::Relaxed);
        let tail = self.index(Channel::REQUEST_TAIL).load(Ordering::Acquire);
        let room = self.capacity - head.wrapping_sub(tail);
        let n = bytes.len().min(room as usize);
        for (i, b) in bytes[..n].iter().enumerate() {
            // SAFETY: cae adentro del anillo de pedidos.
            unsafe { self.ring_at(false, head.wrapping_add(i as u32)).write_volatile(*b) };
        }
        // `Release`: los bytes se ven antes que el indice que los anuncia.
        self.index(Channel::REQUEST_HEAD).store(head.wrapping_add(n as u32), Ordering::Release);
        n
    }

    fn answers(&mut self, out: &mut [u8]) -> usize {
        let head = self.index(Channel::RESPONSE_HEAD).load(Ordering::Acquire);
        let tail = self.index(Channel::RESPONSE_TAIL).load(Ordering::Relaxed);
        let n = (head.wrapping_sub(tail) as usize).min(out.len());
        for (i, b) in out[..n].iter_mut().enumerate() {
            // SAFETY: cae adentro del anillo de respuestas, en la parte ya escrita.
            *b = unsafe { self.ring_at(true, tail.wrapping_add(i as u32)).read_volatile() };
        }
        self.index(Channel::RESPONSE_TAIL).store(tail.wrapping_add(n as u32), Ordering::Release);
        n
    }

    fn forget_answers(&mut self) {
        let head = self.index(Channel::RESPONSE_HEAD).load(Ordering::Acquire);
        self.index(Channel::RESPONSE_TAIL).store(head, Ordering::Release);
    }

    /// Las escrituras que publico el kernel, en orden y sin saber a que controlador van.
    fn ring(&mut self) {
        gate::settle();
        for &(at, value, width) in &self.channel.bell[..self.channel.bells as usize] {
            // SAFETY: son las escrituras que el kernel dijo que hay que hacer.
            unsafe {
                if self.channel.bell_by_register {
                    write_register(at, value);
                } else {
                    match width {
                        8 => (at as *mut u64).write_volatile(value),
                        2 => (at as *mut u16).write_volatile(value as u16),
                        1 => (at as *mut u8).write_volatile(value as u8),
                        _ => (at as *mut u32).write_volatile(value as u32),
                    }
                }
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
unsafe fn write_register(at: u64, value: u64) {
    core::arch::asm!("wrmsr", in("ecx") at as u32, in("eax") value as u32,
                     in("edx") (value >> 32) as u32, options(nostack));
}

/// En aarch64 el timbre del buzon se toca siempre escribiendo en memoria, tambien con un
/// GIC 3: se marca la interrupcion como pendiente en el redistribuidor.
#[cfg(target_arch = "aarch64")]
unsafe fn write_register(_: u64, _: u64) {}
