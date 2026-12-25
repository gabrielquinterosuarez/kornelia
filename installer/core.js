/* La parte del instalador que no se ve: claves, configuracion y archivos.
 *
 * Esta aparte de la pagina para poder probarla sin navegador (`installer/test.mjs`), contra
 * `scripts/fill-settings.py`, que hace lo mismo y ya se probo contra la maquina. */
"use strict";

const OFFSET = 4096, ROOM = 4096, HEADER = 24, SLOT_VERSION = 1;
const SLOT_MAGIC = "KORNELIA-CONFIG\0";

const ascii = text => Uint8Array.from(text, c => c.charCodeAt(0));
const join = parts => {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const p of parts) { out.set(p, at); at += p.length; }
  return out;
};
const b64 = bytes => btoa(String.fromCharCode(...bytes));
function fromB64(text) {
  const raw = Uint8Array.from(atob(text), c => c.charCodeAt(0));
  return raw;
}
const random = n => crypto.getRandomValues(new Uint8Array(n));

/* ---- Claves (X25519, RFC 7748) -------------------------------------------------- */

function newSecret() {
  const s = random(32);
  s[0] &= 248;
  s[31] = s[31] & 127 | 64;
  return s;
}

/* No tarda siempre lo mismo, asi que no sirve para algo que atienda a otros. Aca corre una
 * vez, en la maquina de quien instala, y nadie la cronometra. */
function publicOf(secret) {
  const P = 2n ** 255n - 19n, mod = x => ((x % P) + P) % P;
  let k = 0n;
  for (let i = 31; i >= 0; i--) k = k << 8n | BigInt(secret[i]);
  let x2 = 1n, z2 = 0n, x3 = 9n, z3 = 1n, swap = 0n;
  for (let t = 254n; t >= 0n; t--) {
    const bit = k >> t & 1n;
    if (swap ^ bit) { [x2, x3] = [x3, x2]; [z2, z3] = [z3, z2]; }
    swap = bit;
    const a = x2 + z2, b = x2 - z2, c = x3 + z3, d = x3 - z3;
    const da = mod(d * a), cb = mod(c * b), aa = mod(a * a), bb = mod(b * b), e = aa - bb;
    x3 = mod((da + cb) ** 2n);
    z3 = mod(9n * (da - cb) ** 2n);
    x2 = mod(aa * bb);
    z2 = mod(e * (aa + 121665n * e));
  }
  if (swap) { x2 = x3; z2 = z3; }
  let inverse = 1n, base = z2, power = P - 2n;
  for (; power; power >>= 1n, base = mod(base * base)) if (power & 1n) inverse = mod(inverse * base);
  let u = mod(x2 * inverse);
  return Uint8Array.from({ length: 32 }, () => { const b = Number(u & 255n); u >>= 8n; return b; });
}

/** Una clave como la escribe WireGuard, o `null`. */
function readKey(text) {
  const clean = text.trim();
  if (!/^[A-Za-z0-9+/]{42}[AEIMQUYcgkosw048]=$/.test(clean)) return null;
  const key = fromB64(clean);
  return key.some(b => b) ? key : null;
}

/* ---- Direcciones ---------------------------------------------------------------- */

function readV4(text) {
  const m = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(text.trim());
  if (!m) return null;
  const out = Uint8Array.from(m.slice(1), Number);
  if (m.slice(1).some(n => n > 255)) return null;
  return out[0] === 0 || out[0] === 127 || out[0] >= 224 ? null : out;
}

function readV6(text) {
  const halves = text.trim().toLowerCase().split("::");
  if (halves.length > 2 || !text.includes(":")) return null;
  const [head, tail] = halves.map(h => h ? h.split(":") : []);
  const gap = 8 - head.length - (tail ? tail.length : 0);
  if (tail ? gap < 1 : gap !== 0) return null;
  const words = [...head, ...Array(gap).fill("0"), ...(tail || [])];
  if (words.some(w => !/^[0-9a-f]{1,4}$/.test(w))) return null;
  const out = new Uint8Array(16);
  words.forEach((w, i) => { const n = parseInt(w, 16); out[2 * i] = n >> 8; out[2 * i + 1] = n; });
  return out[0] === 255 || out.slice(0, 15).every(b => !b) ? null : out;
}

/** `direccion/prefijo`. El prefijo puede faltar, y ahi es el de siempre. */
function readFixed(text, read, longest, usual) {
  const [address, prefix, more] = text.trim().split("/");
  const bytes = read(address);
  const n = prefix === undefined ? usual : /^\d{1,3}$/.test(prefix) ? Number(prefix) : -1;
  return bytes && more === undefined && n >= 1 && n <= longest ? { address: bytes, prefix: n } : null;
}

/* ---- Lo que se escribe en el programa ------------------------------------------- */

function cbor(value) {
  const head = (major, n) => {
    major <<= 5;
    if (n < 24) return [major | n];
    if (n < 256) return [major | 24, n];
    if (n < 65536) return [major | 25, n >> 8, n & 255];
    return [major | 26, n >>> 24, n >> 16 & 255, n >> 8 & 255, n & 255];
  };
  if (typeof value === "number") return Uint8Array.from(head(0, value));
  if (typeof value === "string") return join([head(3, value.length), ascii(value)]);
  if (value instanceof Uint8Array) return join([head(2, value.length), value]);
  if (Array.isArray(value)) return join([head(4, value.length), ...value.map(cbor)]);
  const pairs = Object.entries(value);
  return join([head(5, pairs.length), ...pairs.flat().map(cbor)]);
}

/** El programa con eso escrito en su hueco. Lanza si no es el programa que se espera. */
function fill(image, settings) {
  const written = cbor(settings), out = image.slice();
  const magic = String.fromCharCode(...image.subarray(OFFSET, OFFSET + 16));
  const view = new DataView(out.buffer);
  if (magic !== SLOT_MAGIC || view.getUint32(OFFSET + 16, true) !== SLOT_VERSION)
    throw new Error("El programa que trae esta página está dañado.");
  if (written.length > ROOM - HEADER) throw new Error("La configuración no entra.");
  out.fill(0, OFFSET + 20, OFFSET + ROOM);
  view.setUint32(OFFSET + 20, written.length, true);
  out.set(written, OFFSET + HEADER);
  return out;
}

const INSIDE = n => Uint8Array.of(10, 77, 0, n);
const dotted = bytes => bytes.join(".");

/** Todo lo de una instalacion, a partir de lo que se eligio. Las claves son nuevas. */
function plan({ people, v4, v6, port }) {
  const secret = newSecret();
  const machine = publicOf(secret);
  const everyone = people.map((person, i) => {
    const own = person.key ? null : newSecret();
    return {
      name: person.name,
      secret: own,
      key: person.key || publicOf(own),
      shared: random(32),
      inside: INSIDE(i + 2),
    };
  });
  return {
    machine, port, everyone,
    settings: {
      v4, v6, port, secret, seed: random(32),
      inside: { address: INSIDE(1), prefix: 24 },
      peers: everyone.map(p => ({ key: p.key, inside: p.inside, shared: p.shared })),
    },
  };
}

/** El archivo que se importa en WireGuard. Sin direccion no lleva `Endpoint`: con una
 * inventada, WireGuard no lo deja importar. */
function clientFile(made, person, endpoint) {
  return [
    "[Interface]",
    person.secret ? `PrivateKey = ${b64(person.secret)}` : "# PrivateKey = la tuya, que hace juego con la que pegaste",
    `Address = ${dotted(person.inside)}/24`,
    "",
    "[Peer]",
    `PublicKey = ${b64(made.machine)}`,
    `PresharedKey = ${b64(person.shared)}`,
    "AllowedIPs = 10.77.0.0/24",
    ...(endpoint ? [`Endpoint = ${endpoint}`] : []),
    "PersistentKeepalive = 25",
    "",
  ].join("\n");
}

/** Lo que muestra el cartel de la maquina, como lo quiere WireGuard. */
function readEndpoint(text, usualPort) {
  const t = text.trim();
  const six = /^\[([^\]]+)\](?::(\d+))?$/.exec(t);
  const four = /^([\d.]+)(?::(\d+))?$/.exec(t);
  const [, address, port] = six || four || [, t];
  const n = port === undefined ? usualPort : Number(port);
  if (!(n >= 1 && n <= 65535)) return null;
  if (readV4(address || "")) return `${address}:${n}`;
  if (readV6(address || "")) return `[${address.toLowerCase()}]:${n}`;
  return null;
}

/** Pone o cambia la direccion en un archivo de WireGuard ya hecho. */
function withEndpoint(conf, endpoint) {
  if (!/^\[Peer\]/m.test(conf) || !/^PublicKey *=/m.test(conf)) return null;
  const line = `Endpoint = ${endpoint}`;
  return /^Endpoint *=.*$/m.test(conf)
    ? conf.replace(/^Endpoint *=.*$/m, line)
    : conf.replace(/^(AllowedIPs *=.*)$/m, `$1\n${line}`);
}

/* ---- Placas de red --------------------------------------------------------------- */

/** Las placas que nombra un texto pegado, sea de Windows, de Linux o escrito a mano. */
function readCards(text) {
  const found = new Set();
  for (const m of text.matchAll(/VEN_([0-9a-f]{4})&(?:amp;)?DEV_([0-9a-f]{4})/gi)) found.add(m[1] + ":" + m[2]);
  for (const m of text.matchAll(/(?<!\bID )\b([0-9a-f]{4}):([0-9a-f]{4})\b(?!:)/gi)) found.add(m[1] + ":" + m[2]);
  return [...found].map(x => x.toLowerCase());
}

/** Y los adaptadores USB, como los escriben Windows y `lsusb`. */
function readAdapters(text) {
  const found = [...text.matchAll(/VID_([0-9a-f]{4})&(?:amp;)?PID_([0-9a-f]{4})/gi),
    ...text.matchAll(/\bID ([0-9a-f]{4}):([0-9a-f]{4})\b/gi)];
  return [...new Set(found.map(m => `${m[1]}:${m[2]}`.toLowerCase()))];
}

/** Que quiere decir el numero que el kernel deja en la pantalla cuando el programa no
 * pudo arrancar. */
function readCode(text) {
  const hex = text.trim().toLowerCase().replace(/^0x/, "");
  if (!/^[0-9a-f]{3,16}$/.test(hex)) return null;
  if (hex.length > 8 && hex.endsWith("bae3")) {
    const id = hex.slice(0, -4).padStart(8, "0");
    return { card: `${id.slice(4)}:${id.slice(0, 4)}` };
  }
  return { reason: {
    bae1: "La PC no dice a qué velocidad corre su reloj, y sin eso no hay red.",
    bae2: "La PC no informa dónde están sus placas. Es raro: puede ser un firmware muy viejo.",
    bae3: "No hay ninguna placa de red por cable, ni USB donde enchufar una.",
    bae4: "Hace falta un procesador con dos núcleos o más.",
    bae5: "No alcanzó la memoria.",
    bae6: "La PC no dejó que la placa de red use su memoria.",
    baea: "Al programa le faltan los drivers. Volvé a armar el pendrive.",
    bad7: "La configuración del pendrive no se entiende. Volvé a armarlo.",
    "5011d0": "El pendrive no tiene configuración. Volvé a armarlo.",
  }[hex] || null };
}

/* ---- Donde se guarda (D34) ------------------------------------------------------- */

const STORE_NAME = "KORNELIA.DAT", STORE_BLOCK = 4096;

/** El archivo donde se guarda lo que sobrevive a un reinicio. Solo se arma el principio, que
 * es lo que mira `payload/src/store.rs`: lo demas son ceros, y tenerlos en memoria seria
 * tener en memoria medio pendrive. */
function storeFile(megabytes) {
  const head = new Uint8Array(STORE_BLOCK), v = new DataView(head.buffer), blocks = megabytes * 256;
  head.set(ascii("KORNELIA-STORAGE"));
  v.setUint32(16, 1, true);
  v.setUint32(20, STORE_BLOCK, true);
  v.setBigUint64(24, BigInt(blocks), true);
  head.set(random(16), 32);
  return [STORE_NAME, head, STORE_BLOCK * (blocks + 1)];
}
const isStore = bytes => String.fromCharCode(...bytes.subarray(0, 16)) === "KORNELIA-STORAGE";

/** Un archivo de a pedazos: lo que trae, y ceros hasta donde mide. */
function* pieces([, bytes, size = bytes.length]) {
  yield bytes;
  const zeros = new Uint8Array(1 << 20);
  for (let left = size - bytes.length; left > 0; left -= zeros.length)
    yield left < zeros.length ? zeros.subarray(0, left) : zeros;
}

/* ---- ZIP ------------------------------------------------------------------------- */

const CRC = Uint32Array.from({ length: 256 }, (_, n) => {
  for (let i = 0; i < 8; i++) n = n & 1 ? 0xEDB88320 ^ n >>> 1 : n >>> 1;
  return n;
});
/** `before` es la de lo que venia antes, para sacarla de a pedazos. */
function crc32(bytes, before = 0) {
  let c = ~before;
  for (const b of bytes) c = CRC[(c ^ b) & 255] ^ c >>> 8;
  return ~c >>> 0;
}

/** La suma y lo comprimido, sin tener nunca el archivo entero. */
async function squeeze(file) {
  let crc = 0;
  const source = pieces(file);
  const stream = new ReadableStream({
    pull(to) {
      const { done, value } = source.next();
      if (done) return to.close();
      crc = crc32(value, crc);
      to.enqueue(value.slice());
    },
  });
  const packed = await new Response(stream.pipeThrough(new CompressionStream("deflate-raw"))).arrayBuffer();
  return { crc, packed: new Uint8Array(packed) };
}

/** Lo unico que va comprimido es lo que son todos ceros: lo demas casi no se achica. */
async function zip(files, when = new Date()) {
  const time = when.getHours() << 11 | when.getMinutes() << 5 | when.getSeconds() >> 1;
  const day = when.getFullYear() - 1980 << 9 | when.getMonth() + 1 << 5 | when.getDate();
  const parts = [], index = [];
  let at = 0;
  for (const file of files) {
    const [name, plain, size = plain.length] = file, small = size !== plain.length;
    const { crc, packed: bytes } = small ? await squeeze(file) : { crc: crc32(plain), packed: plain };
    const common = new Uint8Array(26), v = new DataView(common.buffer);
    v.setUint16(0, 20, true);
    v.setUint16(4, small ? 8 : 0, true);
    v.setUint16(6, time, true);
    v.setUint16(8, day, true);
    v.setUint32(10, crc, true);
    v.setUint32(14, bytes.length, true);
    v.setUint32(18, size, true);
    v.setUint16(22, name.length, true);
    const entry = new Uint8Array(46), e = new DataView(entry.buffer);
    e.setUint32(0, 0x02014B50, true);
    e.setUint16(4, 20, true);
    entry.set(common, 6);
    e.setUint32(42, at, true);
    index.push(entry, ascii(name));
    parts.push(Uint8Array.of(0x50, 0x4B, 3, 4), common, ascii(name), bytes);
    at += 30 + name.length + bytes.length;
  }
  const list = join(index), end = new Uint8Array(22), v = new DataView(end.buffer);
  v.setUint32(0, 0x06054B50, true);
  v.setUint16(8, files.length, true);
  v.setUint16(10, files.length, true);
  v.setUint32(12, list.length, true);
  v.setUint32(16, at, true);
  return join([...parts, list, end]);
}

/** Donde va cada archivo en el pendrive. `room` es cuantos MB lleva para guardar. */
const BOOT_FILE = { x86_64: "BOOTX64.EFI", aarch64: "BOOTAA64.EFI" };
const usbFiles = (arch, kernel, program, room = 0) =>
  [[`EFI/BOOT/${BOOT_FILE[arch]}`, kernel], ["blob.bin", program], ...(room ? [storeFile(room)] : [])];

if (typeof module !== "undefined")
  module.exports = { publicOf, readKey, readV4, readV6, readFixed, cbor, fill, plan, clientFile, readEndpoint,
    withEndpoint, readCards, readAdapters, readCode, zip, isStore, pieces, usbFiles, b64, fromB64 };
