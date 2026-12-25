//! La copia que se queda atendiendo, en su nucleo.
//!
//! Son tres cosas a la vez: la red, por la placa que tenga cable; el pendrive, por si le
//! piden guardar algo; y el cartel. Ninguna espera a otra.
//!
//! Da vueltas en vez de esperar una interrupcion: los drivers preguntan, y un nucleo que
//! gira es justamente para lo que sirve un nucleo propio.

use crate::cards::Cards;
use crate::keeper::Keeper;
use crate::status::{State, Status};
use crate::mailbox::Mailbox;
use crate::panel::{Panel, Shown};
use crate::{entropy, heap, start, SETTINGS};
use core::hint::black_box;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU64, Ordering};
use payload::net::{self, Net};
use payload::random::Random;
use payload::settings::{self, Settings};
use smoltcp::time::Instant;
use verbs::gate;

pub type Room = net::Room;

/// Cada cuanto, por lo menos, se escribe como va.
const REPORT_MS: u64 = 50;
/// Despues de cuantos panicos se rinde, si no llego a estar en pie un rato.
const PATIENCE: u32 = 100;

/// Donde cuenta como le va. Cero en el programa original, que no es residente.
static STATUS: AtomicU64 = AtomicU64::new(0);

/// Escribe un campo del estado. Volatil, porque el que lo lee esta en otro nucleo.
macro_rules! tell {
    ($status:expr, $field:ident, $value:expr) => {
        // SAFETY: `launch.rs` dejo el lugar, y el unico que escribe ahi es este nucleo.
        unsafe { write_volatile(&raw mut (*$status).$field, $value) }
    };
}
macro_rules! ask {
    ($status:expr, $field:ident) => {
        // SAFETY: idem.
        unsafe { read_volatile(&raw const (*$status).$field) }
    };
}

/// # Safety
///
/// La llama `start.rs` con las direcciones corregidas, en el nucleo que reclamo
/// `launch.rs`, y despues de un panico la vuelve a llamar desde cero.
#[no_mangle]
unsafe extern "C" fn resident_main(base: u64) -> u64 {
    let status_at = (base + start::image_bytes()).next_multiple_of(4096);
    let status = status_at as *mut Status;
    STATUS.store(status_at, Ordering::Relaxed);
    tell!(status, state, State::Starting as u32);

    let hz = ask!(status, hz);
    let began = gate::ticks();
    let ms = move || (gate::ticks().wrapping_sub(began) as u128 * 1000 / hz as u128) as u64;

    let Settings::Written(written) = settings::read(black_box(&SETTINGS)) else { return 0 };
    let Some(wanted) = settings::network(written) else { return 0 };
    // El azar, antes que la placa: sin el no hay red que abrir.
    let mut random = Random::new(ask!(status, seed));
    random.stir(&gate::ticks().to_le_bytes());
    let cpu = entropy::from_cpu();
    for word in cpu.iter().flatten() {
        random.stir(&word.to_le_bytes());
    }
    if cpu.is_none() && ask!(status, seeded) == 0 {
        tell!(status, state, State::NoRandomness as u32);
        return 0;
    }
    tell!(status, seed, random.array());
    tell!(status, seeded, 1);

    let mut cards = Cards::start(&raw mut (*status).slots, ms());
    if !cards.any() {
        let errors = ask!(status, slots).map(|slot| slot.error);
        tell!(status, card_error, errors.into_iter().find(|e| *e != 0).unwrap_or(0));
        tell!(status, state, State::CardBroken as u32);
        return 0;
    }
    tell!(status, port, wanted.port as u32);
    let mut keeper = Keeper::new(&raw mut (*status).desk);

    let room_at = status_at + 4096;
    let now = || Instant::from_millis(ms() as i64);
    let panics = ask!(status, panics);
    let mut kernel =
        Mailbox::new(ask!(status, mailbox), ask!(status, capacity) as u32, ask!(status, channel));
    let mut panel = Panel::new(ask!(status, screen));
    let mut net: Option<Net> = None;
    let mut turns = 0u64;
    let mut reported = 0;
    let mut stop = false;
    while !stop {
        if cards.choose(ms()) {
            // Otra placa es otra direccion: la red se arma de nuevo desde cero. El que estaba
            // conectado vuelve a entrar solo, cuando su WireGuard insista.
            drop(net.take());
            if let Some((which, mac)) = cards.using() {
                // El lugar de trabajo, vacio. Lo que haya ahi es de la vuelta anterior.
                let room = Room::place(room_at as *mut Room);
                heap::HEAP.open(room_at + (size_of::<Room>() as u64).next_multiple_of(4096));
                let Some(door) = settings::door(written) else { return 0 };
                let random = Random::new(random.array());
                net = Net::new(&mut cards, mac, random, now(), &wanted, door, room);
                if net.is_none() {
                    return 0;
                }
                let slot = ask!(status, slots)[which];
                tell!(status, model, slot.model);
                tell!(status, driver, slot.name);
                tell!(status, mac, mac);
                tell!(status, state, State::Running as u32);
            } else {
                tell!(status, state, State::NoCard as u32);
            }
        }
        cards.idle();
        keeper.step(&mut cards);
        if let Some(net) = &mut net {
            net.step(&mut cards, now(), &mut kernel);
        }
        turns += 1;
        match ask!(status, stop) {
            0 => {}
            2 => {
                tell!(status, stop, 0);
                panic!();
            }
            _ => stop = true,
        }

        let at = ms();
        if !stop && at.wrapping_sub(reported) < REPORT_MS {
            core::hint::spin_loop();
            continue;
        }
        reported = at;
        let got = net.as_ref().map(Net::addresses).unwrap_or_default();
        let link = cards.current().is_some_and(|card| card.has_link());
        let connected = net.as_ref().map_or(0, |net| net.connected(now()));
        panel.show(at, Shown {
            card: cards.current().is_some(),
            unknown: ask!(status, unknown),
            link,
            addresses: got,
            port: wanted.port,
            connected,
            room: keeper.room(),
        });
        tell!(status, link, link as u32);
        tell!(status, v4, got.v4);
        tell!(status, v4_prefix, got.v4_prefix);
        tell!(status, v6, got.v6);
        tell!(status, v6_prefix, got.v6_prefix);
        tell!(status, local, got.local);
        if let Some(card) = cards.current() {
            tell!(status, received, card.received);
            tell!(status, sent, card.sent);
            tell!(status, dropped, card.dropped());
        }
        if let Some(net) = &net {
            tell!(status, heard, net.heard);
            tell!(status, trusted, net.trusted);
            tell!(status, conversations, net.conversations());
        }
        tell!(status, connected, connected as u64);
        tell!(status, turns, turns);
        // Estuvo en pie un minuto: los panicos de antes no cuentan para rendirse.
        if at > 60_000 && panics != 0 && ask!(status, panics) == panics {
            tell!(status, panics, 0);
        }
    }
    cards.stop();
    tell!(status, state, State::Stopped as u32);
    0
}

/// Si el que entro en panico es el residente, lo vuelve a empezar. Si no, vuelve.
///
/// Un error en como se lee un paquete lo puede provocar **cualquiera** en la red. Si eso
/// terminara el programa, un solo paquete dejaria a la maquina sin red hasta que alguien
/// fuera a reiniciarla.
pub fn start_over() {
    let status_at = STATUS.load(Ordering::Relaxed);
    if status_at == 0 {
        return;
    }
    let status = status_at as *mut Status;
    let panics = ask!(status, panics) + 1;
    tell!(status, panics, panics);
    if panics >= PATIENCE {
        tell!(status, state, State::GaveUp as u32);
        gate::give_up();
    }
    // SAFETY: la pila de la copia residente esta puesta desde que entro.
    unsafe { start::resident_again() }
}
