//! El cartel: lo que la maquina le muestra a quien este parado adelante.
//!
//! Es lo unico de este programa que es **para una persona**, y por eso va en espanol y dice
//! poco: a que direccion hay que conectarse, o que falta para que haya una. Sin esto, al que
//! le toco una direccion automatica no tenia como enterarse de cual.
//!
//! La pantalla es del kernel, que escribe ahi lo que dice por el cable (D5). El cartel va a
//! la derecha, donde sus renglones casi nunca llegan, y se vuelve a dibujar cada tanto por si
//! alguno le paso por encima.
//!
//! `installer/` dibuja el mismo, con las mismas letras: si se cambia aca, se cambia alla.

use core::fmt::{self, Write};
use payload::net::Addresses;
use smoltcp::wire::{Ipv4Address, Ipv6Address};

// La tipografia es la misma con la que escribe el kernel. Son datos de dominio publico, y
// tenerla dos veces seria tener dos.
#[path = "../../kernel-core/src/font.rs"]
mod font;

/// Cuantas letras de ancho tiene, con los margenes.
const COLUMNS: usize = 32;
const MARGIN: usize = 2;
const INK: u32 = 0;
const PAPER: u32 = 0xFFFF_FFFF;
/// Cada cuanto se vuelve a dibujar aunque no haya cambiado nada.
const AGAIN_MS: u64 = 5000;

/// Donde esta la pantalla. Todo en cero es que no hay.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Screen {
    pub base: u64,
    pub width: u32,
    pub height: u32,
    /// Cuantos pixeles hay de una fila a la siguiente.
    pub stride: u32,
    pub reserved: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Shown {
    /// Si hay por donde salir a la red. Si no, quiza haya una placa que no se sabe manejar.
    pub card: bool,
    pub unknown: u32,
    pub link: bool,
    pub addresses: Addresses,
    pub port: u16,
    pub connected: u32,
    /// Cuanto hay en el pendrive para guardar, en bytes.
    pub room: Option<u64>,
}

pub struct Panel {
    screen: Screen,
    last: Option<Shown>,
    drawn: u64,
}

/// Un renglon, armado en su lugar. Lo que no entra se corta.
struct Line {
    text: [u8; 64],
    used: usize,
}

impl Write for Line {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            if self.used < self.text.len() {
                self.text[self.used] = b;
                self.used += 1;
            }
        }
        Ok(())
    }
}

impl Panel {
    pub fn new(screen: Screen) -> Self {
        Self { screen, last: None, drawn: 0 }
    }

    pub fn show(&mut self, now: u64, what: Shown) {
        if self.screen.base == 0 || (self.last == Some(what) && now - self.drawn < AGAIN_MS) {
            return;
        }
        // Se borra solo si cambio: repintar todo cada vez se ve como un parpadeo.
        let changed = self.last != Some(what);
        self.last = Some(what);
        self.drawn = now;
        self.draw(&what, changed);
    }

    fn draw(&self, what: &Shown, clear: bool) {
        // Que se lea igual en una pantalla chica que en una enorme.
        let scale = (self.screen.width as usize / 640).clamp(1, 6);
        let width = COLUMNS * font::WIDTH * scale;
        let height = 15 * font::HEIGHT * scale;
        let left = (self.screen.width as usize).saturating_sub(width + 16 * scale);
        let top = 16 * scale;
        if clear {
            self.fill(left, top, width, height, PAPER);
        }
        let mut row = 1;
        let mut say = |text: fmt::Arguments| {
            let mut line = Line { text: [b' '; 64], used: 0 };
            let _ = line.write_fmt(text);
            // Una IPv6 larga ocupa dos renglones: cortarla la haria inservible.
            for piece in line.text[..line.used].chunks(COLUMNS - 2 * MARGIN) {
                for column in 0..COLUMNS - 2 * MARGIN {
                    let letter = piece.get(column).copied().unwrap_or(b' ');
                    let x = left + (MARGIN + column) * font::WIDTH * scale;
                    self.letter(x, top + row * font::HEIGHT * scale, scale, letter);
                }
                row += 1;
            }
        };
        say(format_args!("KORNELIA"));
        say(format_args!(" "));
        let a = &what.addresses;
        let (v4, v6) = (a.v4 != [0; 4], a.v6 != [0; 16]);
        if !what.card {
            match what.unknown {
                0 => say(format_args!("No encuentro la red.")),
                // Como lo escriben todos: fabricante y modelo.
                n => say(format_args!("No se usar la placa {:04x}:{:04x}", n & 0xFFFF, n >> 16)),
            }
            say(format_args!("Enchufa un adaptador de red"));
            say(format_args!("USB y espera un momento."));
        } else if !what.link {
            say(format_args!("Falta el cable de red."));
            say(format_args!("Enchufalo y espera un momento."));
        } else if !v4 && !v6 {
            say(format_args!("Buscando una direccion..."));
            say(format_args!("Si tarda, tu red no reparte:"));
            say(format_args!("ponele una fija."));
        } else {
            say(format_args!("Lista. Conectate a:"));
            say(format_args!(" "));
            if v4 {
                say(format_args!("{}:{}", Ipv4Address::from(a.v4), what.port));
            }
            if v6 {
                say(format_args!("[{}]:{}", Ipv6Address::from(a.v6), what.port));
            }
            say(format_args!(" "));
            match what.connected {
                0 => say(format_args!("Nadie conectado todavia.")),
                1 => say(format_args!("Hay alguien conectado.   ")),
                n => say(format_args!("Hay {n} conectados.")),
            }
        }
        if let Some(bytes) = what.room {
            say(format_args!(" "));
            say(format_args!("Lugar para guardar: {} MB", bytes >> 20));
        }
    }

    fn letter(&self, x: usize, y: usize, scale: usize, letter: u8) {
        let letter = if (font::FIRST..=font::LAST).contains(&letter) { letter } else { b'?' };
        let glyph = &font::GLYPHS[(letter - font::FIRST) as usize];
        for (row, bits) in glyph.iter().enumerate() {
            for column in 0..font::WIDTH {
                let color = if bits & 0x80 >> column != 0 { INK } else { PAPER };
                self.fill(x + column * scale, y + row * scale, scale, scale, color);
            }
        }
    }

    fn fill(&self, x: usize, y: usize, width: usize, height: usize, color: u32) {
        let right = (x + width).min(self.screen.width as usize);
        let bottom = (y + height).min(self.screen.height as usize);
        for y in y..bottom {
            let row = self.screen.base + (y * self.screen.stride as usize * 4) as u64;
            for x in x..right {
                // SAFETY: cae adentro de lo que el firmware dijo que es la pantalla, y el
                // kernel la tiene mapeada porque tambien escribe ahi.
                unsafe { ((row + x as u64 * 4) as *mut u32).write_volatile(color) };
            }
        }
    }
}
