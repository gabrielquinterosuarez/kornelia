//! Por donde salir a la red, cuando puede haber mas de un lugar (D34).
//!
//! Hay a lo sumo una placa de las de siempre, y varios controladores de USB, donde un
//! adaptador puede aparecer o irse en cualquier momento. Se usa **uno**: el que tenga cable.
//! Los demas se siguen atendiendo, porque ahi puede estar el pendrive.

use crate::driver::{Card, Nic, Received, Sending};
use smoltcp::phy::{Device, DeviceCapabilities};
use smoltcp::time::Instant;

/// Una placa y cuatro controladores de USB.
pub const SLOTS: usize = 5;

/// Lo que hace falta para poner a andar uno. Lo llena `launch.rs`. Con `image` en cero, no
/// hay.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Slot {
    /// Donde esta el binario del driver, cuanto mide, y donde se lo pone a andar.
    pub image: u64,
    pub bytes: u64,
    pub live: u64,
    pub name: [u8; 16],
    pub model: u32,
    /// Con que numero dijo que no pudo.
    pub error: i32,
    pub card: Card,
}

/// Cuanto se espera a que alguno tenga cable antes de conformarse con uno que no.
const SETTLE_MS: u64 = 4000;
/// Cuanto puede estar sin cable el que se usa antes de cambiar por otro.
const LOST_MS: u64 = 3000;

pub struct Cards {
    all: [Option<Nic>; SLOTS],
    /// El que se usa, y con que direccion.
    using: Option<(usize, [u8; 6])>,
    /// Desde cuando el que se usa no tiene cable.
    lost: Option<u64>,
    began: u64,
}

impl Cards {
    /// Arranca todos los que haya. El que no puede queda afuera, con su numero anotado.
    ///
    /// # Safety
    ///
    /// Lo que dice cada lugar esta reclamado, y no lo usa nadie mas.
    pub unsafe fn start(slots: *mut [Slot; SLOTS], now: u64) -> Self {
        let mut all = [const { None }; SLOTS];
        for (i, nic) in all.iter_mut().enumerate() {
            let slot = &raw mut (*slots)[i];
            if (*slot).image == 0 {
                continue;
            }
            match Nic::start((*slot).image, (*slot).bytes, (*slot).live, &raw mut (*slot).card) {
                Ok(started) => *nic = Some(started),
                Err(why) => (&raw mut (*slot).error).write_volatile(why),
            }
        }
        Self { all, using: None, lost: None, began: now }
    }

    /// Si queda alguno en pie.
    pub fn any(&self) -> bool {
        self.all.iter().flatten().next().is_some()
    }

    /// Atiende a los que no se usan.
    pub fn idle(&mut self) {
        let using = self.using.map(|(i, _)| i);
        for (i, nic) in self.all.iter_mut().enumerate() {
            if let (Some(nic), true) = (nic, Some(i) != using) {
                nic.idle();
            }
        }
    }

    /// Mira si hay que cambiar por cual se sale. Verdadero es que cambio, y lo que se haya
    /// armado con la direccion de antes no sirve mas.
    pub fn choose(&mut self, now: u64) -> bool {
        let usable = |nic: &Option<Nic>| nic.as_ref().map(Nic::mac).filter(|m| *m != [0; 6]);
        let linked = |nic: &Option<Nic>| nic.as_ref().is_some_and(Nic::has_link);
        let was = self.using;
        // Sacaron el adaptador, o pusieron otro.
        if was.is_some_and(|(i, mac)| usable(&self.all[i]) != Some(mac)) {
            self.using = None;
        }
        self.lost = match self.using {
            Some((i, _)) if !linked(&self.all[i]) => self.lost.or(Some(now)),
            _ => None,
        };
        let give_up = self.lost.is_some_and(|since| now - since > LOST_MS);
        if self.using.is_none() || give_up {
            let mut best = None;
            for (i, nic) in self.all.iter().enumerate() {
                let Some(mac) = usable(nic) else { continue };
                if linked(nic) {
                    best = Some((i, mac));
                    break;
                }
                // Sin cable solo si no hay ninguno, y despues de esperar un poco.
                if self.using.is_none() && best.is_none() && now - self.began > SETTLE_MS {
                    best = Some((i, mac));
                }
            }
            if best.is_some() {
                self.using = best;
                self.lost = None;
            }
        }
        self.using != was
    }

    /// Cual se usa, y con que direccion.
    pub fn using(&self) -> Option<(usize, [u8; 6])> {
        self.using
    }

    pub fn current(&self) -> Option<&Nic> {
        self.all[self.using?.0].as_ref()
    }

    pub fn get(&mut self, which: usize) -> Option<&mut Nic> {
        self.all.get_mut(which)?.as_mut()
    }

    pub fn stop(self) {
        self.all.into_iter().flatten().for_each(Nic::stop);
    }
}

impl Device for Cards {
    type RxToken<'a> = Received<'a>;
    type TxToken<'a> = Sending<'a>;

    fn receive(&mut self, now: Instant) -> Option<(Received<'_>, Sending<'_>)> {
        self.all[self.using?.0].as_mut()?.receive(now)
    }

    fn transmit(&mut self, now: Instant) -> Option<Sending<'_>> {
        self.all[self.using?.0].as_mut()?.transmit(now)
    }

    fn capabilities(&self) -> DeviceCapabilities {
        Nic::shape()
    }
}
