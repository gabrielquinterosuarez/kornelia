#!/usr/bin/env python3
"""Usa el instalador como lo usaria una persona, en un Firefox sin ventana.

    ./installer/use.py target/kornelia-instalador.html [foto.png]

Un guion hace clics y completa campos adentro de la pagina, y cuenta que vio mal. Lo prueba
ancho como una computadora y angosto como un telefono. A Firefox se le habla por su canal
de automatizacion (Marionette), que es un socket con JSON: no hace falta instalar nada mas.
"""
import base64
import json
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path

SCRIPT = r"""
const done = arguments[arguments.length - 1];
(async () => {
  const $ = id => document.getElementById(id), out = [];
  const type = (id, v) => { $(id).value = v; $(id).dispatchEvent(new Event("input")); };
  const pick = v => document.querySelector(`[value="${v}"]`).click();
  const see = (what, id, want) => { if (!$(id).textContent.includes(want)) out.push(`${what}: ${$(id).textContent}`); };
  const saved = []; const click = HTMLAnchorElement.prototype.click;
  HTMLAnchorElement.prototype.click = function () { this.download ? saved.push(this.download) : click.call(this); };
  const pause = () => new Promise(r => setTimeout(r, 200));
  const until = async f => { for (let i = 0; i < 100 && !f(); i++) await new Promise(r => setTimeout(r, 50)); };
  try {
    type("cards", "I219-V"); see("por nombre", "cards-say", "las maneja");
    type("cards", "PCI\\VEN_10EC&DEV_8168&SUBSYS_1\nPCI\\VEN_8086&DEV_2723"); see("Realtek", "cards-say", "Tiene driver");
    see("un Wi-Fi", "cards-say", "8086:2723. Puede ser");
    type("cards", "Bus 002 Device 003: ID 0b95:1790 ASIX"); see("adaptador USB", "cards-say", "AX88179");
    type("cards", "USB\\VID_0BDA&PID_8153\\1"); see("otro adaptador", "cards-say", "probalo");
    $("add").click(); document.querySelectorAll("[name=how1]")[1].click();
    $("zip").click(); await pause(); see("sin clave", "key1-err", "Falta su clave");
    if (saved.length) out.push("armo un pendrive con la configuracion mal");
    type("key1", "PIw7e4oTyXjKqKbuk4kJJJ0Xh6wSB5KaRhBvR4iC5yM=");
    pick("fixed"); type("v4", "300.1.1.1"); $("zip").click(); await pause(); see("direccion mala", "v4-err", "192.168.1.50/24");
    pick("auto"); $("zip").click(); await until(() => saved.length); see("ZIP", "done", "Bajó el ZIP");
    [...$("files").children].forEach(b => b.click());
    type("where", "nada"); see("cartel malo", "where-err", "Copiala");
    type("where", "192.168.1.88:51820"); if ($("complete").disabled) out.push("no deja completar"); $("complete").click();
    if (saved.join() !== "kornelia-pendrive.zip,kornelia-yo.conf,kornelia-persona-2.conf,kornelia-yo.conf,kornelia-persona-2.conf") out.push(saved.join());
    type("code", "0x816810ecbae3"); see("numero", "code-say", "10ec:8168");
    see("como guardar", "prompt", "KORNENET"); pick("0"); if ($("prompt").textContent.includes("KORNENET")) out.push("explica como guardar sin lugar");
    see("cambio el lugar", "done", "Volvé a armar"); pick("64"); $("zip").click(); await until(() => saved.length > 5); see("otro ZIP", "done", "Bajó el ZIP");
    type("v6", "auto "); see("cambio algo", "done", "Volvé a armar"); if (!$("keys").hidden) out.push("ofrece llaves de otro pendrive");
    if (document.documentElement.scrollWidth > innerWidth) out.push("se pasa de ancho");
    // Copiar directo, contra un pendrive de mentira: Firefox no deja elegir uno de verdad.
    const disk = {}, folder = at => ({
      async *keys() { for (const n of new Set(Object.keys(disk).filter(k => k.startsWith(at)).map(k => k.slice(at.length).split("/")[0]))) yield n; },
      getDirectoryHandle: async n => folder(at + n + "/"),
      getFileHandle: async n => ({
        getFile: async () => new Blob(disk[at + n] || []),
        createWritable: async () => { const got = []; return { write: async p => { got.push(p.slice()); }, close: async () => { disk[at + n] = got; } }; } }) });
    window.showDirectoryPicker = async () => folder("");
    const ready = () => $("done").textContent.includes("está listo") || $("done").textContent.includes("No se pudo");
    const size = n => new Blob(disk[n] || []).size;
    $("usb").click(); await until(ready); see("copiar", "done", "está listo");
    if (Object.keys(disk).sort().join() !== "EFI/BOOT/BOOTX64.EFI,KORNELIA.DAT,blob.bin") out.push(Object.keys(disk).join());
    if (size("KORNELIA.DAT") !== (64 << 20) + 4096) out.push(`mide ${size("KORNELIA.DAT")}`);
    disk["KORNELIA.DAT"][1][0] = 77; const before = disk["KORNELIA.DAT"], program = disk["blob.bin"];
    type("v6", "auto"); $("usb").click(); await until(ready); see("copiar de nuevo", "done", "quedaron como estaban");
    if (disk["KORNELIA.DAT"] !== before) out.push("piso lo guardado");
    if (disk["blob.bin"] === program) out.push("no cambio el programa");
  } catch (e) { out.push(String(e)); }
  done(out.join(" | ") || "ok");
})();
"""


class Browser:
    def __init__(self, profile):
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            port = s.getsockname()[1]
        (Path(profile) / "user.js").write_text(f'user_pref("marionette.port", {port});\n')
        self.process = subprocess.Popen(
            ["firefox", "--headless", "--marionette", "--no-remote", "--profile", profile],
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        deadline = time.time() + 40
        while True:
            try:
                self.sock = socket.create_connection(("127.0.0.1", port), timeout=60)
                break
            except OSError:
                if time.time() > deadline:
                    raise
                time.sleep(0.2)
        self.file = self.sock.makefile("rb")
        self.read()
        self.count = 0
        self.ask("WebDriver:NewSession", {})
        self.ask("WebDriver:SetTimeouts", {"script": 40000})

    def read(self):
        """Cada mensaje es su largo, dos puntos, y JSON."""
        size = b""
        while (c := self.file.read(1)) != b":":
            size += c
        return json.loads(self.file.read(int(size)))

    def ask(self, name, args):
        self.count += 1
        raw = json.dumps([0, self.count, name, args]).encode()
        self.sock.sendall(str(len(raw)).encode() + b":" + raw)
        _, _, error, value = self.read()
        if error:
            raise RuntimeError(f"{name}: {error['message']}")
        return value.get("value") if isinstance(value, dict) else value


def main():
    page = Path(sys.argv[1]).resolve()
    failed = 0
    with tempfile.TemporaryDirectory() as profile:
        browser = Browser(profile)
        try:
            for width in (1280, 400):
                browser.ask("WebDriver:SetWindowRect", {"width": width, "height": 900})
                browser.ask("WebDriver:Navigate", {"url": page.as_uri()})
                said = browser.ask("WebDriver:ExecuteAsyncScript",
                                   {"script": SCRIPT, "args": [], "sandbox": None})
                print(f"  a {width} de ancho: {said}")
                failed |= said != "ok"
                if len(sys.argv) > 2:
                    shot = browser.ask("WebDriver:TakeScreenshot", {"full": True})
                    photo = Path(sys.argv[2])
                    photo.with_stem(f"{photo.stem}-{width}").write_bytes(base64.b64decode(shot))
        finally:
            browser.process.terminate()
            browser.process.wait(20)
    print("usar el instalador: " + ("FALLA" if failed else "ok"))
    return failed


if __name__ == "__main__":
    sys.exit(main())
