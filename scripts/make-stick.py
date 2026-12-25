#!/usr/bin/env python3
r"""Arma la imagen de un pendrive para probar (D34).

    ./scripts/make-stick.py salida.img --room 16 EFI/BOOT/BOOTX64.EFI=target/.../kernel.efi \
        blob.bin=/tmp/red.bin

`--room` es cuantos MB lleva `KORNELIA.DAT`, el archivo donde se guarda; cero es que no va.

Lo formatea `mkfs.vfat` y lo revisa `fsck.vfat`, que no son nuestros: si los tres entienden
lo mismo del FAT, no es porque se equivoquen igual. Los archivos los pone este script, como
los dejaria copiarlos a un pendrive vacio: uno atras del otro.
"""
import argparse
import os
import re
import shutil
import struct
import subprocess
from pathlib import Path

BLOCK = 4096
START = 2048  # donde empieza la particion, en sectores


def tool(name):
    # En Debian no estan en el PATH de un usuario comun.
    found = shutil.which(name) or shutil.which(name, path="/usr/sbin:/sbin")
    if not found:
        raise SystemExit(f"falta {name} (paquete dosfstools)")
    return found


def store(blocks, ident):
    """La primera parte del archivo donde se guarda. Es lo que lee `payload/src/store.rs`."""
    return struct.pack("<16sIIQ16s", b"KORNELIA-STORAGE", 1, BLOCK, blocks, ident).ljust(BLOCK, b"\0")


class Fat:
    """Lo justo de un FAT32 recien hecho para poner archivos nuevos."""

    def __init__(self, f, base):
        self.f, self.base = f, base
        f.seek(base)
        b = f.read(512)
        self.sector, self.per, reserved, self.copies = struct.unpack_from("<HBHB", b, 11)
        self.table_bytes = struct.unpack_from("<I", b, 36)[0] * self.sector
        self.root, = struct.unpack_from("<I", b, 44)
        self.table = base + reserved * self.sector
        self.data = self.table + self.copies * self.table_bytes
        self.cluster = self.per * self.sector
        self.next = self.root + 1
        self.dirs = {"": self.root}
        self.used = {self.root: 1 if self.look(self.at(self.root), 1) != b"\0" else 0}

    def look(self, at, n):
        self.f.seek(at)
        return self.f.read(n)

    def at(self, cluster):
        return self.data + (cluster - 2) * self.cluster

    def chain(self, size):
        """Reserva clusters seguidos y devuelve el primero."""
        n, first = max(1, -(-size // self.cluster)), self.next
        self.next += n
        links = [*range(first + 1, first + n), 0x0FFFFFFF]
        for copy in range(self.copies):
            self.f.seek(self.table + copy * self.table_bytes + 4 * first)
            self.f.write(struct.pack(f"<{n}I", *links))
        return first

    def entry(self, where, name, kind, first, size):
        stem, _, ext = name.upper().partition(".")
        if len(stem) > 8 or len(ext) > 3:
            raise SystemExit(f"{name}: solo nombres de ocho y tres")
        slot = self.used[where]
        if slot * 32 >= self.cluster:
            raise SystemExit("demasiados archivos en una carpeta")
        self.used[where] = slot + 1
        self.f.seek(self.at(where) + 32 * slot)
        self.f.write(struct.pack("<11sB8xHHHHI", f"{stem:<8}{ext:<3}".encode(), kind,
                                 first >> 16, 0x6000, 0x5D99, first & 0xFFFF, size))

    def folder(self, path):
        if path in self.dirs:
            return self.dirs[path]
        above, _, name = path.rpartition("/")
        parent = self.folder(above)
        first = self.chain(1)
        self.dirs[path], self.used[first] = first, 0
        self.f.seek(self.at(first))
        self.f.write(bytes(self.cluster))
        self.entry(first, "", 0x10, first, 0)
        self.f.seek(self.at(first))
        self.f.write(b".")
        self.entry(first, "", 0x10, 0 if above == "" else parent, 0)
        self.f.seek(self.at(first) + 32)
        self.f.write(b"..")
        self.entry(parent, name, 0x10, first, 0)
        return first

    def add(self, path, data, size=None):
        """`size` puede ser mas que `data`: lo demas queda en cero."""
        size = size or len(data)
        above, _, name = path.rpartition("/")
        where, first = self.folder(above), self.chain(size)
        self.f.seek(self.at(first))
        self.f.write(data)
        self.entry(where, name, 0x20, first, size)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawTextHelpFormatter)
    ap.add_argument("out")
    ap.add_argument("files", nargs="*", metavar="nombre=archivo")
    ap.add_argument("--size", type=int, default=64, help="MB del pendrive")
    ap.add_argument("--room", type=int, default=16, help="MB para guardar")
    ap.add_argument("--compare", metavar="ANTES",
                    help="en vez de armarla: que solo cambio lo que tenia que cambiar")
    args = ap.parse_intermixed_args()
    if args.compare:
        return compare(args.compare, args.out)
    out = Path(args.out)
    out.unlink(missing_ok=True)
    sectors = args.size * 2048
    with open(out, "wb") as f:
        f.truncate(sectors * 512)
        f.seek(446)
        f.write(struct.pack("<B3sB3sII", 0x80, b"\xFE" * 3, 0x0C, b"\xFE" * 3, START,
                            sectors - START))
        f.seek(510)
        f.write(b"\x55\xAA")
    subprocess.run([tool("mkfs.vfat"), "-F", "32", "-s", "1", "-n", "KORNELIA", "--offset",
                    str(START), str(out), str((sectors - START) // 2)],
                   check=True, stdout=subprocess.DEVNULL)
    with open(out, "r+b") as f:
        fat = Fat(f, START * 512)
        for one in args.files:
            name, _, source = one.partition("=")
            fat.add(name, Path(source).read_bytes())
        if args.room:
            size = args.room << 20
            fat.add("KORNELIA.DAT", store(size // BLOCK - 1, os.urandom(16)), size)
    check(out)


def check(image):
    """Que el FAT este sano, dicho por otro."""
    part = Path(f"{image}.part")
    with open(image, "rb") as f, open(part, "wb") as to:
        f.seek(START * 512)
        shutil.copyfileobj(f, to, 1 << 20)
    done = subprocess.run([tool("fsck.vfat"), "-n", str(part)], capture_output=True, text=True)
    part.unlink()
    # Lo unico que se le perdona es la cuenta de lugar libre, que es un dato para apurarse
    # y un pendrive de verdad tambien la trae vieja.
    wrong = [x for x in done.stdout.splitlines()[1:]
             if x and "ree cluster summary" not in x and "Leaving filesystem" not in x
             and "files," not in x and "clusters" not in x and "Auto-correct" not in x]
    if done.returncode not in (0, 1) or wrong:
        raise SystemExit(f"fsck.vfat no quedo conforme con {image}:\n{done.stdout}{done.stderr}")


def compare(before, after):
    """Que entre las dos imagenes cambio **solo** lo de adentro del archivo, y algo cambio.

    Donde esta el archivo se busca por su marca, sin leer el FAT: si se lo leyera igual que
    el programa, los dos podrian equivocarse juntos.
    """
    old, new = Path(before).read_bytes(), Path(after).read_bytes()
    marks = [m.start() for m in re.finditer(b"KORNELIA-STORAGE", old)]
    # La marca esta tambien adentro del programa, que la busca. La del archivo tiene largo.
    at = next(m for m in marks if m % 512 == 0
              and struct.unpack_from("<II", old, m + 16) == (1, BLOCK))
    blocks, = struct.unpack_from("<Q", old, at + 24)
    first, last = at + BLOCK, at + BLOCK * (blocks + 1)
    if len(old) != len(new) or old[:first] != new[:first] or old[last:] != new[last:]:
        raise SystemExit("cambio algo del pendrive que no es el archivo donde se guarda")
    if old == new:
        raise SystemExit("no cambio nada: no se guardo")
    check(after)
    print("  del pendrive solo cambio lo de adentro de KORNELIA.DAT")


if __name__ == "__main__":
    main()
