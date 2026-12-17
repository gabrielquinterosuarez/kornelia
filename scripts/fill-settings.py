#!/usr/bin/env python3
"""Escribe la configuracion en un programa **ya compilado** (D31).

    ./scripts/fill-settings.py target/payload-x86_64.bin salida.bin --text prueba

No recompila nada: el programa sale con un hueco en un lugar fijo y aca se
escriben unos bytes ahi. Es lo mismo que va a hacer el instalador, y esta separado
para poder probarlo. Que es cada byte: `payload/src/settings.rs`.
"""
import argparse
import struct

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


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("program")
    ap.add_argument("out")
    ap.add_argument("--text", required=True, help="que escribir, tal cual")
    args = ap.parse_args()
    with open(args.program, "rb") as f:
        image = f.read()
    with open(args.out, "wb") as f:
        f.write(fill(image, args.text.encode()))


if __name__ == "__main__":
    main()
