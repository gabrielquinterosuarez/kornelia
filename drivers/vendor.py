#!/usr/bin/env python3
"""Trae de un arbol de iPXE lo que los drivers necesitan, y nada mas.

    git clone https://github.com/ipxe/ipxe.git /tmp/ipxe
    ./drivers/vendor.py /tmp/ipxe

Copia los drivers de red PCI, el USB, lo que comparten, y **las cabeceras que de verdad incluyen**:
eso lo dice el compilador, no una lista. Los archivos quedan identicos a los de iPXE.
"""
import re
import shutil
import subprocess
import sys
from pathlib import Path

import build

# Lo que comparten: rutinas sueltas, que no piden nada de como iPXE arranca.
SHARED = ["core/iobuf.c", "core/string.c", "core/list.c", "core/ctype.c",
          "arch/x86/core/x86_string.c", "arch/arm64/core/arm64_string.c",
          "arch/arm64/core/arm64_bzero.c", "drivers/bus/pcibackup.c", "net/iobpad.c", "drivers/net/mii.c",
          "drivers/net/legacy.c", "drivers/nvs/nvs.c", "drivers/nvs/spi.c",
          "drivers/nvs/threewire.c", "drivers/bitbash/bitbash.c", "drivers/bitbash/spi_bit.c",
          "drivers/bitbash/i2c_bit.c", "drivers/bitbash/mii_bit.c", "drivers/bus/pciextra.c",
          "drivers/bus/pcimsix.c", "drivers/bus/virtio.c", "drivers/bus/pciea.c",
          "drivers/bus/pcibridge.c", "drivers/net/intelvf.c"]
# Wi-Fi: es otra pila entera, no un driver. Y el esqueleto es un ejemplo.
NOT = re.compile(r"/ath/|/rtl818x/|skeleton|prism2|/linux/|/efi/")


def main():
    src = Path(sys.argv[1]).resolve() / "src"
    wanted = {Path(x) for x in SHARED if (src / x).exists()} | {Path(x) for x in build.USB}
    for c in (src / "drivers/net").rglob("*.c"):
        text = c.read_text(errors="replace")
        if build.is_driver(text) and not NOT.search(str(c)):
            here = c.relative_to(src)
            wanted.add(here)
            # Los que son una carpeta entera van con sus companeros.
            if here.parent != Path("drivers/net"):
                wanted |= {p.relative_to(src) for p in c.parent.glob("*.c")}
    # Las cabeceras que cada uno personaliza al compilar iPXE. Aca van vacias.
    local = {m for d in ("config", "include") for h in (src / d).rglob("*.h")
             for m in re.findall(r"<(config/local/[\w/]+\.h)>", h.read_text(errors="replace"))}
    for name in local:
        (src / name).parent.mkdir(parents=True, exist_ok=True)
        (src / name).touch()

    build.SRC = src
    needed = set()
    for arch in build.ARCHES:
        done = subprocess.run(["clang", *build.flags(arch), "-DOBJECT=x", "-MM", "-MG",
                               *map(str, sorted(wanted)), str(build.SHIM / "shim.c"),
                               str(build.SHIM / "usbhost.c")],
                              cwd=src, capture_output=True, text=True)
        for word in done.stdout.replace("\\\n", " ").split():
            p = src / word
            if not word.endswith(":") and p.is_file() and p.resolve().is_relative_to(src):
                needed.add(p.resolve().relative_to(src))
    needed.add(Path("include/compiler.h"))

    out = build.HERE / "ipxe"
    shutil.rmtree(out, ignore_errors=True)
    for name in sorted(wanted | needed):
        (out / "src" / name).parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src / name, out / "src" / name)
    for name in ("COPYING", "COPYING.GPLv2", "COPYING.UBDL"):
        if (src.parent / name).exists():
            shutil.copyfile(src.parent / name, out / name)
    version = subprocess.run(["git", "-C", str(src), "log", "-1", "--format=%H %cs"],
                             capture_output=True, text=True).stdout.strip()
    (out / "VERSION").write_text(f"https://github.com/ipxe/ipxe {version}\n")
    print(f"{len(wanted)} archivos de codigo y {len(needed - wanted)} cabeceras")


if __name__ == "__main__":
    main()
