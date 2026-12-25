/* Prueba lo que no se ve del instalador, y arma con el un pendrive para arrancarlo.
 *
 *     node installer/test.cjs target/kornelia-x86_64.html ... [--usb x86_64 carpeta]
 *
 * Lo ultimo saca los archivos de **la pagina ya armada**, que es lo que se le da a una
 * persona: si algo se rompio al juntarla, se ve aca. */
const assert = require("node:assert/strict");
const { execFileSync } = require("node:child_process");
const fs = require("node:fs"), path = require("node:path"), zlib = require("node:zlib"), crypto = require("node:crypto");
const c = require("./core.js");
const root = path.dirname(__dirname);

const hex = x => Buffer.from(x).toString("hex");

// La clave publica, contra otra implementacion.
for (let i = 0; i < 40; i++) {
  const { publicKey, privateKey } = crypto.generateKeyPairSync("x25519");
  const secret = privateKey.export({ format: "der", type: "pkcs8" }).subarray(-32);
  const s = Uint8Array.from(secret); s[0] &= 248; s[31] = s[31] & 127 | 64;
  assert.equal(hex(c.publicOf(s)), hex(publicKey.export({ format: "der", type: "spki" }).subarray(-32)));
}
const some = c.b64(crypto.randomBytes(32));
assert.equal(c.b64(c.readKey(` ${some} `)), some);
for (const bad of ["", "hola", some.slice(1), some + "=", "A".repeat(43) + "="]) assert.equal(c.readKey(bad), null, bad);

// Lo que se escribe, contra lo que escribe la herramienta de Python con lo mismo.
const made = c.plan({ people: [{ name: "a" }, { name: "b", key: c.readKey(some) }],
  v4: "auto", v6: { address: c.readV6("fd00::7"), prefix: 64, router: c.readV6("fe80::1") }, port: 5555 });
const python = execFileSync("python3", ["-c", `
import sys; sys.path.insert(0, "scripts")
from client import dec
v, end = dec(sys.stdin.buffer.read())
print(sorted(v), v["v6"]["prefix"], v["v6"]["address"].hex(), v["port"], len(v["peers"]), v["peers"][1]["key"].hex(), v["inside"]["address"].hex())`],
  { cwd: root, input: c.cbor(made.settings) }).toString().trim();
assert.equal(python, `['inside', 'peers', 'port', 'secret', 'seed', 'v4', 'v6'] 64 fd${"0".repeat(29)}7 5555 2 ${hex(c.fromB64(some))} 0a4d0001`);

assert.equal(hex(c.readV6("2001:db8::1:0:2")), "20010db8000000000000000100000002");
for (const bad of ["1::2::3", ":::", "12345::", "::", "ff02::1", "1:2:3", "10.0.0.1"]) assert.equal(c.readV6(bad), null, bad);
for (const bad of ["1.2.3", "256.1.1.1", "0.0.0.0", "224.0.0.1", "127.0.0.1", "a.b.c.d"]) assert.equal(c.readV4(bad), null, bad);
assert.equal(c.readFixed("10.0.0.7", c.readV4, 32, 24).prefix, 24);
assert.equal(c.readFixed("10.0.0.7/33", c.readV4, 32, 24), null);

assert.equal(c.readEndpoint("192.168.1.37:51820", 1), "192.168.1.37:51820");
assert.equal(c.readEndpoint("192.168.1.37", 51820), "192.168.1.37:51820");
assert.equal(c.readEndpoint("[FEC0::1]:9", 1), "[fec0::1]:9");
assert.equal(c.readEndpoint("fec0::1", 9), "[fec0::1]:9");
for (const bad of ["", "hola", "1.2.3.4:99999", "[::]:1"]) assert.equal(c.readEndpoint(bad, 9), null, bad);
const conf = c.clientFile(made, made.everyone[0]);
assert.ok(!conf.includes("Endpoint"));
const set = c.withEndpoint(conf, "1.2.3.4:5");
assert.equal(set.match(/Endpoint/g).length, 1);
assert.ok(c.withEndpoint(set, "9.9.9.9:9").includes("\nEndpoint = 9.9.9.9:9\n"));
assert.equal(c.withEndpoint("cualquier cosa", "1.2.3.4:5"), null);

assert.deepEqual(c.readCards("PCI\\VEN_10EC&DEV_8168&SUBSYS_12345678\r\nUSB\\VID_0BDA&PID_8153"), ["10ec:8168"]);
assert.deepEqual(c.readCards("00:1f.6 Ethernet controller [0200]: Intel Corporation I219-V [8086:15bc] (rev 10)"), ["8086:15bc"]);
assert.deepEqual(c.readCards("Bus 002 Device 003: ID 0bda:8153 Realtek"), []);
assert.deepEqual(c.readAdapters("USB\\VID_0BDA&PID_8153\\1\nBus 002 Device 003: ID 0b95:1790 ASIX"), ["0bda:8153", "0b95:1790"]);
assert.deepEqual(c.readCode("0x816810ecbae3"), { card: "10ec:8168" });
assert.deepEqual(c.readCode("191011bae3"), { card: "1011:0019" });
assert.ok(c.readCode("bae4").reason.includes("núcleos"));

(async () => {
const pages = process.argv.slice(2).filter(x => x.endsWith(".html"));
for (const page of pages) {
  const html = fs.readFileSync(page, "utf8");
  const data = JSON.parse(/<script type="application\/json" id="data">([^]*?)<\/script>/.exec(html)[1]);
  const open = x => new Uint8Array(zlib.gunzipSync(Buffer.from(x, "base64")));
  for (const [arch, x] of Object.entries(data.arches)) {
    const files = c.usbFiles(arch, open(x.kernel), c.fill(open(x.program), made.settings), 16);
    // El ZIP lo abre otro.
    const at = path.join(fs.mkdtempSync(path.join(require("node:os").tmpdir(), "usb-")), "k.zip");
    fs.writeFileSync(at, await c.zip(files));
    const listed = execFileSync("python3", ["-c", `
import sys, zipfile
z = zipfile.ZipFile(sys.argv[1]); assert z.testzip() is None
print(" ".join(f"{i.filename}:{i.file_size}" for i in z.infolist()))`, at]).toString().trim();
    assert.equal(listed, files.map(([n, b, size = b.length]) => `${n}:${size}`).join(" "));
    assert.ok(fs.statSync(at).size < files[0][1].length + files[1][1].length + 100000, "el ZIP no comprime los ceros");
    fs.rmSync(path.dirname(at), { recursive: true });
    const want = process.argv.indexOf("--usb");
    if (want > 0 && process.argv[want + 1] === arch) {
      const to = process.argv[want + 2];
      for (const file of files) {
        const name = path.join(to, file[0]);
        fs.mkdirSync(path.dirname(name), { recursive: true });
        fs.writeFileSync(name, Buffer.concat([...c.pieces(file)]));
      }
      fs.writeFileSync(path.join(to, "cliente.conf"), c.clientFile(made, made.everyone[0], "127.0.0.1:5555"));
    }
  }
}
console.log("instalador: ok");
})().catch(e => { console.error(e); process.exit(1); });
