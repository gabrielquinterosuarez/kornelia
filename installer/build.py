#!/usr/bin/env python3
"""Arma el instalador: **un solo archivo HTML**, que se abre sin internet.

    ./installer/build.py [salida]        # por omision, target/kornelia-instalador.html

Adentro van el kernel y el programa de red de las dos arquitecturas, ya compilados. La
pagina solo les escribe la configuracion, asi que quien instala no compila nada.
"""
import base64
import gzip
import json
import re
import struct
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
sys.path.insert(0, str(ROOT / "drivers"))
from build import USB  # noqa: E402

# Las que se vieron andar, y solo contra las que emula QEMU: ver `drivers/README.md`.
TESTED = {"8086:100e", "8086:10d3", "8086:1229", "10ec:8139", "1af4:1000", "15ad:07b0"}


def packed(path):
    return base64.b64encode(gzip.compress(path.read_bytes(), 9, mtime=0)).decode()


def names():
    """Como se llama cada placa, segun el driver que la maneja."""
    out = {}
    for source in (ROOT / "drivers/ipxe/src/drivers/net").rglob("*.c"):
        text = source.read_text(errors="replace")
        for vendor, device, name in re.findall(
                r'PCI_ROM\s*\(\s*0x(\w+),\s*0x(\w+),\s*"[^"]*",\s*"([^"]*)"', text):
            out[f"{vendor:0>4}:{device:0>4}".lower()] = name
    return out


def cards(pack):
    """Que placas lleva el paquete: `{"8086:15bc": "I219-V (7)"}`."""
    data = pack.read_bytes()
    drivers, count = struct.unpack_from("<II", data, 12)
    known = names()
    ids = struct.unpack_from(f"<{count}I", data, 24 + 32 * drivers)
    return {k: known.get(k, "") for k in (f"{i & 0xFFFF:04x}:{i >> 16:04x}" for i in ids)}


def adapters():
    """Los adaptadores USB que se conocen por su nombre. Los que hablan el idioma comun de USB
    andan sin figurar aca: el driver los reconoce por lo que dicen hacer."""
    out = {}
    for source in USB:
        for vendor, device, name in re.findall(
                r'USB_ROM\s*\(\s*0x(\w+),\s*0x(\w+),\s*"[^"]*",\s*"([^"]*)"',
                (ROOT / "drivers/ipxe/src" / source).read_text(errors="replace")):
            if vendor != "ffff":
                out[f"{vendor}:{device}".lower()] = name
    return out


def glyphs():
    text = (ROOT / "kernel-core/src/font.rs").read_text()
    rows = re.findall(r"^    \[([^\]]*)\],", text[text.index("pub static GLYPHS"):], re.M)
    return base64.b64encode(bytes(int(b, 16) for r in rows for b in r.split(", "))).decode()


def main():
    out = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "target/kornelia-instalador.html"
    arches = {}
    for arch in ("x86_64", "aarch64"):
        arches[arch] = {
            "kernel": packed(ROOT / f"target/{arch}-unknown-uefi/release/kernel.efi"),
            "program": packed(ROOT / f"target/payload-{arch}.bin"),
            "cards": cards(ROOT / f"target/drivers-{arch}.pack"),
        }
    version = subprocess.run(["git", "describe", "--always", "--dirty"], cwd=ROOT, text=True,
                             capture_output=True).stdout.strip()
    data = {"arches": arches, "adapters": adapters(), "glyphs": glyphs(), "tested": sorted(TESTED), "version": version}
    page = (HERE / "index.html").read_text()
    for mark, text in (("/*CORE*/", (HERE / "core.js").read_text()),
                       ("/*DATA*/", json.dumps(data, separators=(",", ":")))):
        if page.count(mark) != 1:
            raise SystemExit(f"index.html tiene que tener {mark} una sola vez")
        page = page.replace(mark, text)
    out.write_text(page)
    print(f"{out} ({out.stat().st_size // 1024} KB)")


if __name__ == "__main__":
    main()
