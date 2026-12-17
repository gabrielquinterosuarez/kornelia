//! De donde sale lo impredecible (D32).
//!
//! Hay dos lugares que valen, y alcanza con uno: el generador del firmware, que el kernel
//! pidio al arrancar, y el del procesador. **Si no hay ninguno la red no se abre.** El reloj
//! y lo que grabo el instalador se mezclan siempre, pero no cuentan: el primero se puede
//! adivinar, y lo segundo es igual en cada arranque.

/// Numeros del generador del procesador, si trae uno y anda.
pub fn from_cpu() -> Option<[u64; 4]> {
    if !has_generator() {
        return None;
    }
    let mut out = [0; 4];
    for one in &mut out {
        *one = draw()?;
    }
    // Hubo procesadores que contestaban siempre lo mismo diciendo que andaban.
    let stuck = out.iter().all(|x| *x == out[0]) || out.contains(&u64::MAX) || out.contains(&0);
    (!stuck).then_some(out)
}

/// Puede fallar porque se vacio: se insiste un rato, y despues no hay.
fn draw() -> Option<u64> {
    for _ in 0..1000 {
        if let Some(n) = step() {
            return Some(n);
        }
        core::hint::spin_loop();
    }
    None
}

#[cfg(target_arch = "x86_64")]
fn has_generator() -> bool {
    let (max, features): (u32, u32);
    // SAFETY: `cpuid` no toca memoria. Pisa `rbx`, que el compilador se guarda para el.
    unsafe {
        core::arch::asm!("push rbx", "cpuid", "pop rbx", inout("eax") 0u32 => max,
                         out("ecx") _, out("edx") _);
        if max < 1 {
            return false;
        }
        core::arch::asm!("push rbx", "cpuid", "pop rbx", inout("eax") 1u32 => _,
                         out("ecx") features, out("edx") _);
    }
    features & 1 << 30 != 0
}

#[cfg(target_arch = "x86_64")]
fn step() -> Option<u64> {
    let (n, good): (u64, u8);
    // SAFETY: se comprobo que la instruccion existe.
    unsafe {
        core::arch::asm!("rdrand {}", "setc {}", out(reg) n, out(reg_byte) good,
                         options(nomem, nostack))
    };
    (good != 0).then_some(n)
}

#[cfg(target_arch = "aarch64")]
fn has_generator() -> bool {
    let features: u64;
    // SAFETY: leer que trae el procesador no cambia nada. Pide privilegio, y lo hay: esto
    // corre en el nucleo propio.
    unsafe {
        core::arch::asm!("mrs {}, id_aa64isar0_el1", out(reg) features, options(nomem, nostack))
    };
    features >> 60 & 0xF != 0
}

#[cfg(target_arch = "aarch64")]
fn step() -> Option<u64> {
    let (n, good): (u64, u64);
    // SAFETY: se comprobo que el registro existe. Se lo nombra por su numero porque el
    // ensamblador solo le conoce el nombre si se le dice que el procesador lo trae.
    unsafe {
        core::arch::asm!("mrs {}, s3_3_c2_c4_0", "cset {}, ne", out(reg) n, out(reg) good,
                         options(nomem, nostack))
    };
    (good != 0).then_some(n)
}
