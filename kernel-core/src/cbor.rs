//! CBOR: el formato binario del protocolo (D6).
//!
//! # Por que CBOR y no JSON
//!
//! Por acá van a viajar código máquina y volcados de memoria. JSON obligaría a
//! base64 (un tercio más de bytes) y a escapar strings. CBOR manda bytes crudos
//! y lo parsea cualquier lenguaje.
//!
//! # Como se sabe donde termina un mensaje
//!
//! No hay capa de framing, y es a propósito: **CBOR ya es autodelimitado**. Un
//! decodificador sabe dónde termina un item sin que nadie le diga el largo.
//! Agregar un prefijo de longitud duplicaría información que la codificación ya
//! lleva, y un prefijo que no coincida con el contenido sería un modo de falla
//! nuevo que hoy no existe.
//!
//! Por eso `scan` puede decir "todavía faltan bytes" sobre un buffer a medio
//! llenar: es lo que permite ir acumulando lo que llega por el UART de a un byte
//! y darse cuenta solo de cuándo el mensaje está entero.
//!
//! # Lo que no se soporta
//!
//! Los largos indefinidos (`0x1f`) se rechazan. Existen para emitir sin saber
//! de antemano cuánto vas a mandar, y acá siempre se sabe. Aceptarlos sería
//! código de más para un caso que este protocolo no genera.

/// El tamaño mas grande que puede tener un encabezado: 1 byte + 8 de valor.
const MAX_HEAD: usize = 9;

/// Hasta donde se permite anidar. Un mensaje del protocolo no pasa de tres o
/// cuatro niveles; el limite existe para que un mensaje hostil no haga
/// recursion infinita.
const MAX_DEPTH: u32 = 16;

// ---------------------------------------------------------------------------
// Escritura
// ---------------------------------------------------------------------------

/// Escribe CBOR en un buffer prestado.
///
/// Si no entra, **no entra en panico y no escribe fuera**: prende una bandera y
/// sigue contando. Quien termina pregunta con `finish()`. Un kernel que se cae
/// porque una respuesta no entro en el buffer seria exactamente lo contrario de
/// P5.
pub struct Writer<'a> {
    buf: &'a mut [u8],
    n: usize,
    overflow: bool,
}

impl<'a> Writer<'a> {
    pub fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, n: 0, overflow: false }
    }

    /// Los bytes escritos, o `None` si en algun momento no entro algo.
    pub fn finish(self) -> Option<&'a [u8]> {
        if self.overflow {
            None
        } else {
            Some(&self.buf[..self.n])
        }
    }

    fn raw(&mut self, b: u8) {
        if self.n < self.buf.len() {
            self.buf[self.n] = b;
            self.n += 1;
        } else {
            self.overflow = true;
        }
    }

    /// El encabezado: tipo mayor en los 3 bits de arriba, y el valor en los 5 de
    /// abajo si entra. Si no entra, esos 5 bits dicen cuantos bytes lo siguen.
    fn head(&mut self, major: u8, value: u64) {
        let m = major << 5;
        if value < 24 {
            self.raw(m | value as u8);
        } else if value <= u8::MAX as u64 {
            self.raw(m | 24);
            self.raw(value as u8);
        } else if value <= u16::MAX as u64 {
            self.raw(m | 25);
            for b in (value as u16).to_be_bytes() {
                self.raw(b);
            }
        } else if value <= u32::MAX as u64 {
            self.raw(m | 26);
            for b in (value as u32).to_be_bytes() {
                self.raw(b);
            }
        } else {
            self.raw(m | 27);
            for b in value.to_be_bytes() {
                self.raw(b);
            }
        }
    }

    pub fn uint(&mut self, v: u64) {
        self.head(0, v);
    }

    /// Bytes crudos. Es lo que va a llevar el codigo maquina que suba el agente.
    pub fn bytes(&mut self, b: &[u8]) {
        self.head(2, b.len() as u64);
        for x in b {
            self.raw(*x);
        }
    }

    /// Una cadena de bytes que se leen de a uno.
    ///
    /// Existe aparte de `bytes` porque leer MMIO con una copia de slice deja
    /// que el compilador reordene o agrupe los accesos, y a un registro de
    /// dispositivo eso lo rompe. Aca cada byte se pide explicitamente.
    pub fn bytes_by(&mut self, len: usize, mut f: impl FnMut(usize) -> u8) {
        self.head(2, len as u64);
        for i in 0..len {
            self.raw(f(i));
        }
    }

    pub fn text(&mut self, s: &str) {
        self.head(3, s.len() as u64);
        for x in s.as_bytes() {
            self.raw(*x);
        }
    }

    /// Abre un arreglo de `len` items. Los items se escriben despues.
    pub fn array(&mut self, len: usize) {
        self.head(4, len as u64);
    }

    /// Abre un mapa de `len` pares. Se escriben clave y valor, alternando.
    pub fn map(&mut self, len: usize) {
        self.head(5, len as u64);
    }

    pub fn bool(&mut self, v: bool) {
        self.raw(if v { 0xf5 } else { 0xf4 });
    }

    pub fn null(&mut self) {
        self.raw(0xf6);
    }
}

// ---------------------------------------------------------------------------
// Delimitacion
// ---------------------------------------------------------------------------

/// Que se puede decir de los bytes que hay hasta ahora.
#[derive(PartialEq, Eq, Debug)]
pub enum Scan {
    /// Hay un item entero, y ocupa estos bytes. Puede sobrar cola.
    Complete(usize),
    /// Lo que hay es un prefijo valido: falta que llegue mas.
    Incomplete,
    /// Esto no es CBOR. No sirve esperar mas bytes.
    Malformed,
}

/// Mira si en `b` hay un item de CBOR completo, y de que largo.
pub fn scan(b: &[u8]) -> Scan {
    match scan_one(b, 0, 0) {
        Ok(end) => Scan::Complete(end),
        Err(e) => e,
    }
}

/// Lee un encabezado. Devuelve (tipo mayor, valor, posicion siguiente).
fn head(b: &[u8], pos: usize) -> Result<(u8, u64, usize), Scan> {
    let ib = *b.get(pos).ok_or(Scan::Incomplete)?;
    let major = ib >> 5;
    let ai = ib & 0x1f;

    let (length, value) = match ai {
        0..=23 => (0usize, ai as u64),
        24 => (1, 0),
        25 => (2, 0),
        26 => (4, 0),
        27 => (8, 0),
        // 28, 29 y 30 no existen. 31 es largo indefinido, que no se soporta.
        _ => return Err(Scan::Malformed),
    };

    if length == 0 {
        return Ok((major, value, pos + 1));
    }

    let from_at = pos + 1;
    let up_to = from_at + length;
    if up_to > b.len() {
        return Err(Scan::Incomplete);
    }

    let mut v: u64 = 0;
    for x in &b[from_at..up_to] {
        v = (v << 8) | *x as u64;
    }
    Ok((major, v, up_to))
}

/// Recorre un item entero y devuelve donde termina.
fn scan_one(b: &[u8], pos: usize, depth: u32) -> Result<usize, Scan> {
    if depth > MAX_DEPTH {
        return Err(Scan::Malformed);
    }

    let (major, value, mut p) = head(b, pos)?;

    match major {
        // Enteros y valores simples: se agotan en el encabezado.
        0 | 1 | 7 => Ok(p),

        // Cadenas: el valor es cuantos bytes siguen.
        2 | 3 => {
            let end = p.checked_add(value as usize).ok_or(Scan::Malformed)?;
            if end > b.len() {
                Err(Scan::Incomplete)
            } else {
                Ok(end)
            }
        }

        // Arreglo: el valor es cuantos items siguen.
        4 => {
            for _ in 0..value {
                p = scan_one(b, p, depth + 1)?;
            }
            Ok(p)
        }

        // Mapa: el valor es cuantos PARES siguen.
        5 => {
            for _ in 0..value.saturating_mul(2) {
                p = scan_one(b, p, depth + 1)?;
            }
            Ok(p)
        }

        // Etiqueta: la sigue un item.
        6 => scan_one(b, p, depth + 1),

        _ => Err(Scan::Malformed),
    }
}

/// Que paso con el byte que se le dio al `Scanner`.
#[derive(PartialEq, Eq, Debug, Clone, Copy)]
pub enum Step {
    /// Falta: lo que hay es un prefijo valido.
    More,
    /// Con este byte el item quedo entero.
    Done,
    /// Esto no es CBOR.
    Malformed,
    /// Es CBOR, pero declara mas de lo que se esta dispuesto a guardar.
    TooLarge,
}

/// Lo mismo que `scan`, pero **de a un byte y sin volver a empezar**.
///
/// El bucle del protocolo recibe bytes de a uno. Preguntarle a `scan` con cada
/// uno recorria el pedido entero cada vez: con muchos items, el costo crecia con
/// el cuadrado del largo.
///
/// Y como entiende lo que lee, sabe apenas lo lee que un item **no va a
/// entrar**. Antes una cabecera que declaraba un largo imposible dejaba al
/// kernel esperando sesenta y cuatro mil bytes que no iban a venir.
#[derive(Clone, Copy)]
pub struct Scanner {
    /// Cuantos items faltan en cada nivel abierto.
    left: [u64; MAX_DEPTH as usize],
    depth: usize,
    /// Bytes de una cadena que faltan, que no hay que mirar.
    skip: u64,
    /// Bytes de una cabecera que faltan, y lo que se lleva leido de ella.
    head_need: u8,
    major: u8,
    value: u64,
}

impl Scanner {
    /// Todo en cero a proposito: vive en un estatico, y uno que arranca en cero no
    /// ocupa lugar en el archivo del kernel.
    pub const fn new() -> Self {
        Self {
            left: [0; MAX_DEPTH as usize],
            depth: 0,
            skip: 0,
            head_need: 0,
            major: 0,
            value: 0,
        }
    }

    /// Vuelve a empezar, para el item siguiente.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Un byte mas. `limit` es lo mas largo que se acepta.
    pub fn push(&mut self, b: u8, limit: u64) -> Step {
        if self.skip > 0 {
            self.skip -= 1;
            return if self.skip == 0 { self.item_done() } else { Step::More };
        }
        if self.head_need > 0 {
            self.value = (self.value << 8) | b as u64;
            self.head_need -= 1;
            return if self.head_need == 0 { self.head_done(limit) } else { Step::More };
        }
        self.major = b >> 5;
        match b & 0x1f {
            small @ 0..=23 => {
                self.value = small as u64;
                self.head_done(limit)
            }
            wide @ 24..=27 => {
                self.value = 0;
                self.head_need = 1 << (wide - 24);
                Step::More
            }
            // 28, 29 y 30 no existen, y 31 es largo indefinido.
            _ => Step::Malformed,
        }
    }

    fn head_done(&mut self, limit: u64) -> Step {
        let items = match self.major {
            0 | 1 | 7 => 0,
            2 | 3 => {
                if self.value > limit {
                    return Step::TooLarge;
                }
                self.skip = self.value;
                if self.skip > 0 {
                    return Step::More;
                }
                0
            }
            4 => self.value,
            5 => self.value.saturating_mul(2),
            // La etiqueta: la sigue un item.
            _ => 1,
        };
        if items == 0 {
            return self.item_done();
        }
        // Cada item ocupa al menos un byte, asi que mas items que bytes no entran.
        if items > limit {
            return Step::TooLarge;
        }
        if self.depth == self.left.len() {
            return Step::Malformed;
        }
        self.left[self.depth] = items;
        self.depth += 1;
        Step::More
    }

    /// Termino un item: si era el ultimo de su nivel, ese nivel tambien termino.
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

// ---------------------------------------------------------------------------
// Lectura
// ---------------------------------------------------------------------------

/// Recorre un mensaje ya completo.
///
/// Cada metodo devuelve `None` si lo que hay no es del tipo que se pidio, para
/// que un mensaje mal armado se conteste con un error en vez de tumbar nada.
pub struct Reader<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        Self { b, pos: 0 }
    }

    fn head(&mut self) -> Option<(u8, u64)> {
        let (major, value, p) = head(self.b, self.pos).ok()?;
        self.pos = p;
        Some((major, value))
    }

    fn expect(&mut self, major: u8) -> Option<u64> {
        let saved = self.pos;
        match self.head() {
            Some((m, v)) if m == major => Some(v),
            _ => {
                self.pos = saved;
                None
            }
        }
    }

    /// Abre un arreglo y devuelve cuantos items tiene.
    pub fn array(&mut self) -> Option<u64> {
        self.expect(4)
    }

    /// Abre un mapa y devuelve cuantos pares tiene.
    pub fn map(&mut self) -> Option<u64> {
        self.expect(5)
    }

    pub fn uint(&mut self) -> Option<u64> {
        self.expect(0)
    }

    pub fn text(&mut self) -> Option<&'a str> {
        let saved = self.pos;
        let n = self.expect(3)? as usize;
        let end = self.pos.checked_add(n)?;
        let s = self.b.get(self.pos..end).and_then(|x| core::str::from_utf8(x).ok());
        match s {
            Some(s) => {
                self.pos = end;
                Some(s)
            }
            None => {
                self.pos = saved;
                None
            }
        }
    }

    /// Una cadena de bytes cruda: es lo que trae el codigo maquina que sube el
    /// agente.
    pub fn bytes(&mut self) -> Option<&'a [u8]> {
        let saved = self.pos;
        let n = self.expect(2)? as usize;
        let end = self.pos.checked_add(n)?;
        match self.b.get(self.pos..end) {
            Some(x) => {
                self.pos = end;
                Some(x)
            }
            None => {
                self.pos = saved;
                None
            }
        }
    }

    /// Un `true` o un `false`.
    pub fn bool(&mut self) -> Option<bool> {
        let saved = self.pos;
        match self.head() {
            Some((7, 21)) => Some(true),
            Some((7, 20)) => Some(false),
            _ => {
                self.pos = saved;
                None
            }
        }
    }

    /// El item que viene, **sin interpretar**, y avanza.
    ///
    /// Existe para guardar un pedazo del mensaje y leerlo mas tarde, cuando
    /// quien sabe interpretarlo no es quien esta recorriendo: los registros que
    /// trae `exec` se nombran con los nombres de **esta** maquina (D3), y el
    /// que los conoce es el codigo de la arquitectura, no el del protocolo.
    pub fn raw(&mut self) -> Option<&'a [u8]> {
        let start = self.pos;
        let end = scan_one(self.b, self.pos, 0).ok()?;
        self.pos = end;
        self.b.get(start..end)
    }

    /// Saltea el item que viene, sea lo que sea.
    ///
    /// Es lo que permite ignorar una clave que este kernel no conoce sin perder
    /// el hilo del resto del mensaje.
    pub fn skip(&mut self) -> Option<()> {
        let end = scan_one(self.b, self.pos, 0).ok()?;
        self.pos = end;
        Some(())
    }
}

/// Cuanto ocupa el encabezado de un valor. Sirve para calcular de antemano si
/// una respuesta va a entrar.
pub const fn head_len(value: u64) -> usize {
    if value < 24 {
        1
    } else if value <= u8::MAX as u64 {
        2
    } else if value <= u16::MAX as u64 {
        3
    } else if value <= u32::MAX as u64 {
        5
    } else {
        MAX_HEAD
    }
}
