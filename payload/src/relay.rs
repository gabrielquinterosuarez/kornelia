//! Entre la conexion del agente y el buzon del kernel (D28).
//!
//! Los dos son un **flujo de bytes**, no una cola de mensajes. Pasar los bytes de un lado
//! al otro alcanza mientras haya una sola conversacion; lo que no alcanza es que el agente
//! se vaya y venga otro. Para eso hay que saber donde termina cada mensaje, y por eso esto
//! lee el CBOR a medida que pasa, sin entenderlo:
//!
//! - **Si el que se fue dejo medio pedido**, el que llega no puede hablar todavia: sus
//!   bytes completarian el pedido del otro. Se espera a que el kernel lo de por abandonado.
//! - **Las respuestas a pedidos del que se fue** no son para el que llega. Se tiran.

/// Lo mas largo que acepta el kernel en un pedido.
pub const LONGEST: u64 = 64 * 1024;
/// Cuanto tarda el kernel en dar por abandonado un pedido a medias, con margen.
pub const ABANDONED_MS: u64 = 3200;

const MAX_DEPTH: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    More,
    Done,
    /// No es CBOR, o no es CBOR que el kernel acepte.
    Broken,
}

/// Donde termina un mensaje, leyendo de a un byte. Es el mismo que usa el kernel.
#[derive(Clone, Copy)]
pub struct Scanner {
    left: [u64; MAX_DEPTH],
    depth: usize,
    skip: u64,
    head_need: u8,
    major: u8,
    value: u64,
    /// Si se leyo algo del mensaje que esta en curso.
    started: bool,
}

impl Scanner {
    pub const fn new() -> Self {
        Self { left: [0; MAX_DEPTH], depth: 0, skip: 0, head_need: 0, major: 0, value: 0,
               started: false }
    }

    /// Si quedo un mensaje por la mitad.
    pub fn is_halfway(&self) -> bool {
        self.started
    }

    pub fn push(&mut self, b: u8) -> Step {
        self.started = true;
        let step = self.step(b);
        if step != Step::More {
            *self = Self::new();
        }
        step
    }

    fn step(&mut self, b: u8) -> Step {
        if self.skip > 0 {
            self.skip -= 1;
            return if self.skip == 0 { self.item_done() } else { Step::More };
        }
        if self.head_need > 0 {
            self.value = (self.value << 8) | b as u64;
            self.head_need -= 1;
            return if self.head_need == 0 { self.head_done() } else { Step::More };
        }
        self.major = b >> 5;
        match b & 0x1f {
            small @ 0..=23 => {
                self.value = small as u64;
                self.head_done()
            }
            wide @ 24..=27 => {
                self.value = 0;
                self.head_need = 1 << (wide - 24);
                Step::More
            }
            _ => Step::Broken,
        }
    }

    fn head_done(&mut self) -> Step {
        let items = match self.major {
            0 | 1 | 7 => 0,
            2 | 3 => {
                if self.value > LONGEST {
                    return Step::Broken;
                }
                self.skip = self.value;
                if self.skip > 0 {
                    return Step::More;
                }
                0
            }
            4 => self.value,
            5 => self.value.saturating_mul(2),
            _ => 1,
        };
        if items == 0 {
            return self.item_done();
        }
        if items > LONGEST || self.depth == MAX_DEPTH {
            return Step::Broken;
        }
        self.left[self.depth] = items;
        self.depth += 1;
        Step::More
    }

    fn item_done(&mut self) -> Step {
        while self.depth > 0 {
            self.left[self.depth - 1] -= 1;
            if self.left[self.depth - 1] > 0 {
                return Step::More;
            }
            self.depth -= 1;
        }
        Step::Done
    }
}

impl Default for Scanner {
    fn default() -> Self {
        Self::new()
    }
}

/// Lo que se le dice al que esta conectado.
#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Que siga.
    Fine,
    /// Mando algo que no es CBOR: hay que cortarle. No se le puede contestar, porque ya no
    /// se sabe donde empieza lo siguiente que diga.
    HangUp,
}

pub struct Relay {
    requests: Scanner,
    responses: Scanner,
    /// Pedidos enteros que se le dieron al kernel, y respuestas enteras que dio.
    asked: u64,
    answered: u64,
    /// Hasta cual respuesta es del anterior.
    owed_to_others: u64,
    /// Hasta cuando no se le pasa nada al kernel.
    quiet_until: u64,
    last_request_byte: u64,
}

impl Relay {
    /// `now` en milisegundos. Al arrancar no se sabe que quedo en el buzon, asi que se
    /// arranca como si recien se hubiera ido alguien que dejo un pedido a medias.
    pub fn new(now: u64) -> Self {
        Self {
            requests: Scanner::new(),
            responses: Scanner::new(),
            asked: 0,
            answered: 0,
            owed_to_others: 0,
            quiet_until: now + ABANDONED_MS,
            last_request_byte: now,
        }
    }

    /// Se fue el que estaba y llego otro.
    pub fn someone_else(&mut self, now: u64) {
        self.owed_to_others = self.asked;
        if self.requests.is_halfway() {
            self.quiet_until = self.last_request_byte + ABANDONED_MS;
            // Si no se pudiera esperar a que pase, igual: vino otro.
            self.quiet_until = self.quiet_until.max(now);
        }
    }

    /// Cuanto se puede pasar ahora al kernel. Cero mientras se espera.
    pub fn may_ask(&mut self, now: u64) -> bool {
        if now < self.quiet_until {
            return false;
        }
        if self.requests.is_halfway() && self.quiet_until != 0 {
            // Ya paso el plazo: el kernel tiro lo que habia, y aca tambien.
            self.requests = Scanner::new();
        }
        self.quiet_until = 0;
        true
    }

    /// Bytes que efectivamente entraron en el buzon.
    pub fn asked_bytes(&mut self, now: u64, bytes: &[u8]) -> Verdict {
        self.last_request_byte = now;
        for b in bytes {
            match self.requests.push(*b) {
                Step::More => {}
                Step::Done => self.asked += 1,
                Step::Broken => {
                    // El kernel lo va a tirar a los tres segundos; hasta entonces no
                    // se le pasa nada mas, a nadie.
                    self.requests = Scanner::new();
                    self.requests.started = true;
                    self.quiet_until = now + ABANDONED_MS;
                    return Verdict::HangUp;
                }
            }
        }
        Verdict::Fine
    }

    /// Bytes que dio el kernel: cuantos de los primeros son para el que esta.
    ///
    /// Los devuelve como dos largos —cuantos tirar, cuantos dar— porque de una tirada
    /// puede venir el final de una respuesta vieja y el principio de una nueva.
    pub fn answered_bytes(&mut self, bytes: &[u8]) -> (usize, usize) {
        let mut drop = 0;
        for (i, b) in bytes.iter().enumerate() {
            let old = self.answered < self.owed_to_others;
            if self.responses.push(*b) == Step::Done {
                self.answered += 1;
            }
            if old {
                drop = i + 1;
            }
        }
        (drop, bytes.len() - drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    /// `[id, "describe", {}]`
    fn ask(id: u8) -> Vec<u8> {
        std::vec![0x83, id, 0x68, b'd', b'e', b's', b'c', b'r', b'i', b'b', b'e', 0xA0]
    }
    /// `[id, true, {"x": <largo>}]`: mide 9 bytes mas `long`.
    fn answer(id: u8, long: usize) -> Vec<u8> {
        let mut a = std::vec![0x83, id, 0xF5, 0xA1, 0x61, b'x', 0x59];
        a.extend((long as u16).to_be_bytes());
        a.extend(std::iter::repeat_n(0xAB, long));
        a
    }

    #[test]
    fn it_finds_where_each_message_ends() {
        let mut s = Scanner::new();
        let all = [ask(1), answer(2, 300), ask(3)].concat();
        let ends: Vec<usize> =
            all.iter().enumerate().filter(|(_, b)| s.push(**b) == Step::Done).map(|(i, _)| i).collect();
        assert_eq!(ends, [11, 11 + 309, 11 + 309 + 12]);
        assert!(!s.is_halfway());
        s.push(0x83);
        assert!(s.is_halfway());
        // Lo que no es CBOR, y un largo que el kernel no aceptaria nunca.
        assert_eq!(Scanner::new().push(0xFF), Step::Broken);
        let mut big = Scanner::new();
        for b in [0x5A, 0, 2, 0, 0] {
            if big.push(b) == Step::Broken {
                return;
            }
        }
        panic!("acepto un pedido mas largo que lo que acepta el kernel");
    }

    #[test]
    fn whoever_comes_next_does_not_get_answers_that_are_not_theirs() {
        let mut r = Relay::new(0);
        assert!(r.may_ask(ABANDONED_MS));
        assert_eq!(r.asked_bytes(4000, &[ask(1), ask(2)].concat()), Verdict::Fine);
        // Llego la primera respuesta, y el que pregunto se fue.
        assert_eq!(r.answered_bytes(&answer(1, 5)), (0, 14));
        r.someone_else(4100);
        // Los dos pedidos estaban enteros: no hay que esperar a nadie.
        assert!(r.may_ask(4100));
        r.asked_bytes(4100, &ask(9));
        // Llega la del 2 —que era del otro—, pegada al principio de la del 9.
        let both = [answer(2, 400), answer(9, 3)].concat();
        assert_eq!(r.answered_bytes(&both[..200]), (200, 0));
        assert_eq!(r.answered_bytes(&both[200..]), (209, 12));
    }

    #[test]
    fn half_a_request_makes_the_next_one_wait() {
        let mut r = Relay::new(0);
        r.may_ask(ABANDONED_MS);
        let half = &ask(1)[..5];
        r.asked_bytes(5000, half);
        r.someone_else(5100);
        assert!(!r.may_ask(5100));
        assert!(!r.may_ask(5000 + ABANDONED_MS - 1));
        assert!(r.may_ask(5000 + ABANDONED_MS));
        // Y lo que diga despues cuenta desde cero, no desde la mitad que quedo.
        r.asked_bytes(9000, &ask(2));
        assert_eq!(r.answered_bytes(&answer(2, 1)), (0, 10));
    }

    #[test]
    fn at_the_start_nobody_knows_what_was_left() {
        let mut r = Relay::new(100);
        assert!(!r.may_ask(100));
        assert!(r.may_ask(100 + ABANDONED_MS));
    }

    #[test]
    fn whoever_does_not_speak_cbor_is_cut_off() {
        let mut r = Relay::new(0);
        r.may_ask(ABANDONED_MS);
        assert_eq!(r.asked_bytes(4000, &[0x83, 1, 0xFF]), Verdict::HangUp);
        // Y nadie habla con el kernel hasta que tire lo que le llego.
        r.someone_else(4001);
        assert!(!r.may_ask(4001));
        assert!(r.may_ask(4000 + ABANDONED_MS));
    }
}
