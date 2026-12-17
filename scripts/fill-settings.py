#!/usr/bin/env python3
r"""Escribe la configuracion en un programa **ya compilado** (D31).

    ./scripts/fill-settings.py target/payload-x86_64.bin salida.bin \
        --v4 auto --v6 fd00::7/64,fd00::1 --port 51820 --client cliente.conf

`--client` deja ademas el archivo que se importa en WireGuard del lado del que se conecta.
**Tiene su clave privada**: es lo que hay que cuidar. Quien ya tenga una clave hecha pasa la
publica con `--peer`, y la privada no sale de su maquina.

Cada direccion es `off`, `auto`, o la direccion con su prefijo y, si hay, el router
detras de una coma.

No recompila nada: el programa sale con un hueco en un lugar fijo y aca se
escriben unos bytes ahi. Es lo mismo que va a hacer el instalador, y esta separado
para poder probarlo. Que es cada byte: `payload/src/settings.rs`.
"""
import argparse
import base64
import ipaddress
import os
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


def clamp(secret):
    """Los bits que X25519 pide fijos en cualquier clave privada."""
    s = bytearray(secret)
    s[0] &= 248
    s[31] = s[31] & 127 | 64
    return bytes(s)


def public_of(secret):
    """La clave publica que le corresponde a una privada (X25519, RFC 7748).

    Escrita aca para no pedirle a nadie que instale algo, y solo sirve aca: no tarda
    siempre lo mismo, asi que en algo que atiende a otros dejaria adivinar la clave.
    """
    p = 2**255 - 19
    k = int.from_bytes(clamp(secret), "little")
    x1, x2, z2, x3, z3, swap = 9, 1, 0, 9, 1, 0
    for t in reversed(range(255)):
        bit = k >> t & 1
        if swap ^ bit:
            x2, x3, z2, z3 = x3, x2, z3, z2
        swap = bit
        a, b, c, d = x2 + z2, x2 - z2, x3 + z3, x3 - z3
        da, cb, aa, bb = d * a % p, c * b % p, a * a % p, b * b % p
        x3, z3 = (da + cb) ** 2 % p, x1 * (da - cb) ** 2 % p
        e = aa - bb
        x2, z2 = aa * bb % p, e * (aa + 121665 * e) % p
    if swap:
        x2, z2 = x3, z3
    return (x2 * pow(z2, p - 2, p) % p).to_bytes(32, "little")


def key(text):
    """Una clave como la escribe WireGuard."""
    raw = base64.b64decode(text, validate=True)
    if len(raw) != 32:
        raise argparse.ArgumentTypeError("una clave son 32 bytes en base64")
    return raw


def b64(raw):
    return base64.b64encode(raw).decode()


def client_file(secret, shared, machine, inside, network, endpoint):
    """Lo que se importa del lado del que se conecta."""
    return f"""[Interface]
PrivateKey = {b64(secret)}
Address = {inside}/{network.prefixlen}

[Peer]
PublicKey = {b64(machine)}
PresharedKey = {b64(shared)}
AllowedIPs = {network}
Endpoint = {endpoint}
"""


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("program")
    ap.add_argument("out")
    ap.add_argument("--v4", default="auto", type=address)
    ap.add_argument("--v6", default="auto", type=address)
    ap.add_argument("--port", default=51820, type=int, help="en que puerto escucha")
    ap.add_argument("--inside", default="10.77.0.1/24", type=ipaddress.ip_interface,
                    help="que direccion tiene la maquina adentro del tunel")
    ap.add_argument("--peer", action="append", default=[], type=key, metavar="CLAVE",
                    help="una clave publica que puede entrar; se puede repetir")
    ap.add_argument("--client", metavar="RUTA",
                    help="inventa una clave mas que puede entrar, y deja aca su archivo")
    ap.add_argument("--endpoint", default="PONER-ACA-LA-DIRECCION",
                    help="donde va a encontrar el cliente a la maquina")
    ap.add_argument("--secret", type=key, help="la privada de la maquina; si no, se inventa")
    ap.add_argument("--text", help="en vez de todo eso, escribir esto tal cual")
    args = ap.parse_args()
    with open(args.program, "rb") as f:
        image = f.read()
    if args.text is not None:
        written = args.text.encode()
    else:
        if not args.peer and not args.client:
            ap.error("falta quien puede entrar: --peer o --client")
        secret = args.secret or clamp(os.urandom(32))
        machine = public_of(secret)
        # Las direcciones de adentro, una despues de la otra.
        free = (args.inside.ip + n for n in range(1, 200))
        peers = [{"key": one, "inside": next(free).packed} for one in args.peer]
        if args.client:
            theirs, shared, at = clamp(os.urandom(32)), os.urandom(32), next(free)
            peers.append({"key": public_of(theirs), "inside": at.packed, "shared": shared})
            where = args.endpoint
            if ":" not in where:
                where = f"{where}:{args.port}"
            # Que no lo lea otro usuario de esta maquina: es una llave.
            fd = os.open(args.client, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
            with os.fdopen(fd, "w") as f:
                f.write(client_file(theirs, shared, machine, at, args.inside.network, where))
        written = enc({
            "v4": args.v4, "v6": args.v6, "port": args.port,
            "secret": secret, "seed": os.urandom(32),
            "inside": {"address": args.inside.ip.packed,
                       "prefix": args.inside.network.prefixlen},
            "peers": peers,
        })
        print(f"la clave publica de la maquina: {b64(machine)}")
    filled = fill(image, written)
    fd = os.open(args.out, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "wb") as f:
        f.write(filled)


if __name__ == "__main__":
    main()
