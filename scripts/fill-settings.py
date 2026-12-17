#!/usr/bin/env python3
r"""Escribe la configuracion en un programa **ya compilado** (D31).

    ./scripts/fill-settings.py target/payload-x86_64.bin salida.bin \
        --v4 auto --v6 fd00::7/64,fd00::1 --port 51820

Cada direccion es `off`, `auto`, o la direccion con su prefijo y, si hay, el router
detras de una coma.

No recompila nada: el programa sale con un hueco en un lugar fijo y aca se
escriben unos bytes ahi. Es lo mismo que va a hacer el instalador, y esta separado
para poder probarlo. Que es cada byte: `payload/src/settings.rs`.
"""
import argparse
import ipaddress
import struct

from client import enc

OFFSET = 4096
ROOM = 4096
MAGIC = b"KORNELIA-CONFIG\0"
VERSION = 1
HEADER = 24


def fill(image, written):
    """Devuelve el programa con eso escrito en su hueco.

    Comprueba la marca antes de tocar nada: escribir sobre un archivo que no es el
    que se cree lo rompe sin avisar, y se nota recien en la maquina.
    """
    slot = image[OFFSET:OFFSET + ROOM]
    if len(slot) != ROOM or slot[:16] != MAGIC:
        raise SystemExit("esto no es un programa de Kornelia: no tiene el hueco donde va")
    version, = struct.unpack_from("<I", slot, 16)
    if version != VERSION:
        raise SystemExit(f"el hueco es de la version {version}, y aca se sabe la {VERSION}")
    if len(written) > ROOM - HEADER:
        raise SystemExit(f"son {len(written)} bytes y entran {ROOM - HEADER}")
    # El resto del hueco se borra: si lo de antes era mas largo, la punta vieja
    # quedaria ahi, y puede ser un pedazo de una clave.
    new = slot[:20] + struct.pack("<I", len(written)) + written
    return image[:OFFSET] + new.ljust(ROOM, b"\0") + image[OFFSET + ROOM:]


def address(text):
    """De como se escribe una direccion a como la lee `settings.rs`."""
    if text in ("off", "auto"):
        return text
    where, _, router = text.partition(",")
    one = ipaddress.ip_interface(where)
    out = {"address": one.ip.packed, "prefix": one.network.prefixlen}
    if router:
        out["router"] = ipaddress.ip_address(router).packed
    return out


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("program")
    ap.add_argument("out")
    ap.add_argument("--v4", default="auto", type=address)
    ap.add_argument("--v6", default="auto", type=address)
    ap.add_argument("--port", default=51820, type=int, help="en que puerto escucha")
    ap.add_argument("--text", help="en vez de todo eso, escribir esto tal cual")
    args = ap.parse_args()
    with open(args.program, "rb") as f:
        image = f.read()
    written = enc({"v4": args.v4, "v6": args.v6, "port": args.port})
    if args.text is not None:
        written = args.text.encode()
    with open(args.out, "wb") as f:
        f.write(fill(image, written))


if __name__ == "__main__":
    main()
