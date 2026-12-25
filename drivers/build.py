#!/usr/bin/env python3
"""Compila los drivers de iPXE y los junta en un paquete (D33, D34).

    ./drivers/build.py x86_64  [salida]
    ./drivers/build.py aarch64 [salida]

Cada driver sale a un binario plano que se carga solo, y el paquete es un indice de que
placas maneja cada uno, seguido de los binarios. El de USB va por su nombre: a un controlador
se lo reconoce por lo que hace, y lo enchufado lo busca el mismo. El formato esta abajo, en `pack`, y del
otro lado lo lee `payload/src/drivers.rs`.

Los drivers **no se tocan**: se compilan como los escribio iPXE, y lo que les falta abajo lo
pone `shim/`. Traer una version nueva es `vendor.py` y volver a compilar.
"""
import importlib.util
import os
import re
import shutil
import struct
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
SRC = HERE / "ipxe/src"
SHIM = HERE / "shim"

ARCHES = {
    "x86_64": dict(target="x86_64-unknown-none-elf", sub="x86_64", family="x86", mark="@",
                   operand="@", emulation="elf_x86_64",
                   flags=["-mno-sse", "-mno-mmx", "-mno-red-zone"]),
    "aarch64": dict(target="aarch64-unknown-none-elf", sub="arm64", family="arm", mark="%",
                    operand="%%", emulation="aarch64elf", flags=["-mgeneral-regs-only",
                           # El nombre viejo de la misma constante: clang no lo conoce.
                           "-DR_AARCH64_NULL=R_AARCH64_NONE"]),
}


# Los que se probaron y no anduvieron. **No van en el paquete**: prometer una placa que no
# anda es peor que decir que falta su driver. Se sacan de aca cuando se sepa por que.
BROKEN = {
    "pcnet32": {"x86_64": "dice que no puede con la placa que emula QEMU",
                "aarch64": "dice que no puede con la placa que emula QEMU"},
    "eepro100": {"aarch64": "se queda trabado al arrancar"},
}


# El USB: el controlador, los hubs, los discos y los adaptadores de red, que son los del final.
# Falta el del iPhone: para dejarlo entrar hay que tener encima una biblioteca de cifrado entera.
USB = ["drivers/bus/usb.c", "drivers/usb/xhci.c", "drivers/usb/ehci.c", "drivers/usb/usbhub.c",
       "drivers/usb/usbblk.c", "drivers/block/scsi.c", "core/blockdev.c", "core/interface.c",
       "core/xfer.c", "core/xferbuf.c", "core/refcnt.c", "core/base16.c",
       "drivers/bus/cdc.c", "drivers/usb/usbnet.c", "net/rndis.c", "drivers/net/smscusb.c",
       "drivers/net/ecm.c", "drivers/net/ncm.c", "drivers/net/acm.c", "drivers/net/axge.c",
       "drivers/net/dm96xx.c", "drivers/net/lan78xx.c", "drivers/net/smsc75xx.c",
       "drivers/net/smsc95xx.c"]

# Lo que se cambia **al compilar**. El archivo queda como vino. Si una version nueva de iPXE lo
# escribe distinto, esto falla y hay que mirarlo.
ADAPTED = {
    # clang no lo entiende: un arreglo de largo variable adentro de una estructura. Un texto de
    # USB no mide mas que esto: su largo entra en un byte.
    "drivers/bus/usb.c": ("uint16_t character[len];", "uint16_t character[127];"),
    # Le pide al disco como le fue **mientras todavia le esta mandando los datos**. La norma
    # dice que primero va todo, y el disco que la sigue contesta con un error: no se podia
    # escribir mas de 8 KiB. iPXE casi no escribe, y no se habra notado.
    "drivers/usb/usbblk.c": ("\tusbblk_in_refill ( usbblk );",
                             "\tif ( ( usbblk->cmd.offset >= usbblk->cmd.scsi.data_out.len ) &&\n"
                             "\t     ( usbblk->cmd.scsi.data_out.len == 0 ||\n"
                             "\t       usbblk->out.fill == 0 ) )\n"
                             "\t\tusbblk_in_refill ( usbblk );"),
}


def is_driver(text):
    """Los que declaran su tabla de placas.

    Quedan afuera los de la generacion anterior, que usan otro atajo (`PCI_DRIVER`): son
    placas de los noventa, y los dos que QEMU emula (ne2000 y tulip) no anduvieron.
    """
    return "__pci_driver" in text


def flags(arch):
    """Lo que iPXE le pasa a su compilador, y lo que hace falta para que quede suelto."""
    a = ARCHES[arch]
    inc = [SHIM, "include", ".", f"arch/{a['sub']}/include", f"arch/{a['family']}/include",
           "include/ipxe/efi"]
    return [
        f"--target={a['target']}", "-std=gnu99", "-Os", "-w", "-ffreestanding", "-fno-builtin",
        "-fshort-wchar", "-fno-common", "-fno-stack-protector", "-fno-unwind-tables",
        "-fno-asynchronous-unwind-tables", "-fPIC", "-fvisibility=hidden",
        "-ffunction-sections", "-fdata-sections", *a["flags"],
        f"-DARCH={a['sub']}", "-DPLATFORM=efi", "-DPLATFORM_efi", "-DCONFIG=",
        "-DLOCAL_CONFIG=", "-DASSERTING=0", "-DPROFILING=0", "-DNDEBUG", "-DSECUREBOOT=0",
        f"-DASM_TCHAR={a['mark']}", f"-DASM_TCHAR_OPS={a['operand']}",
        *(f"-I{i}" for i in inc), "-include", "include/compiler.h",
    ]


def compile_one(arch, source, out):
    """Devuelve el objeto, o `None` si no compila para esta arquitectura."""
    name = str(source).replace("/", "_").removesuffix(".c")
    obj = out / f"{name}.o"
    known, beside = source.stem.replace("-", "_"), source.parent
    if change := ADAPTED.get(str(source)):
        text = (SRC / source).read_text()
        if text.count(change[0]) != 1:
            raise SystemExit(f"{source} ya no dice {change[0]!r}: revisar ADAPTED")
        source = out / f"{name}.c"
        source.write_text(text.replace(*change))
    done = subprocess.run(
        ["clang", *flags(arch), f"-DOBJECT={known}", f"-iquote{beside}", "-c", "-o",
         str(obj), str(source)],
        cwd=SRC, capture_output=True, text=True)
    if done.returncode:
        obj.unlink(missing_ok=True)
        return None, next((x for x in done.stderr.splitlines() if "error" in x), "")
    return obj, None


def tool(name):
    """El enlazador viene con Rust: no hace falta instalar otro."""
    if found := shutil.which(name):
        return found
    rustc = shutil.which("rustc") or str(Path.home() / ".cargo/bin/rustc")
    sysroot = subprocess.run([rustc, "--print", "sysroot"], cwd=ROOT, text=True,
                             capture_output=True, check=True).stdout.strip()
    return str(next(Path(sysroot).glob(f"lib/rustlib/*/bin/{name}")))


def flattener():
    spec = importlib.util.spec_from_file_location("flat", ROOT / "scripts/flatten-elf.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def ids_of(elf, image):
    """Que placas dice manejar, leido del driver ya enlazado y no de su fuente.

    Las direcciones todavia son distancias desde cero, asi que se pueden seguir en el
    archivo una vez puestas en su lugar.
    """
    image = bytearray(image)
    _, end, rela, rela_end = struct.unpack_from("<QIII", image, 0)
    for at in range(rela, rela_end, 24):
        where, _, value = struct.unpack_from("<QQQ", image, at)
        struct.pack_into("<Q", image, where, value)
    names = subprocess.run(["nm", str(elf)], capture_output=True, text=True, check=True).stdout
    symbol = {x.split()[2]: int(x.split()[0], 16) for x in names.splitlines()
              if len(x.split()) == 3}
    ids = []
    for at in range(symbol["__drivers_start"], symbol["__drivers_end"] - 39, 40):
        table, count = struct.unpack_from("<QI", image, at)
        for i in range(count):
            _, vendor, device = struct.unpack_from("<QHH", image, table + i * 24)
            # Todo unos es "cualquiera", o una placa clonada que no dice quien es.
            if 0xFFFF not in (vendor, device):
                ids.append(device << 16 | vendor)
    return ids


def pack(drivers):
    """El paquete: cabecera, una ficha por driver, la lista de placas, y los binarios.

        0   "KORNPACK"
        8   version, cuantos drivers, cuantas placas, cuanto mide todo (32 bits cada uno)
        24  por driver: nombre (16 bytes), donde empieza y cuanto mide el binario, desde que
            placa y cuantas (32 bits cada uno)
        ..  las placas: dispositivo arriba y fabricante abajo, 32 bits
        ..  los binarios, cada uno alineado a 16
    """
    head = 24 + 32 * len(drivers)
    ids = [i for _, _, mine in drivers for i in mine]
    at = (head + 4 * len(ids) + 15) & ~15
    entries, images, first = b"", b"", 0
    for name, image, mine in drivers:
        entries += struct.pack("<16sIIII", name.encode()[:16], at + len(images), len(image),
                               first, len(mine))
        images += image + bytes(-len(image) % 16)
        first += len(mine)
    body = entries + struct.pack(f"<{len(ids)}I", *ids)
    body += bytes(at - 24 - len(body))
    total = at + len(images)
    return struct.pack("<8sIIII", b"KORNPACK", 1, len(drivers), len(ids), total) + body + images


def main():
    if len(sys.argv) < 2 or sys.argv[1] not in ARCHES:
        raise SystemExit(__doc__)
    arch = sys.argv[1]
    result = Path(sys.argv[2]) if len(sys.argv) > 2 else ROOT / f"target/drivers-{arch}.pack"
    out = ROOT / f"target/drivers/{arch}"
    shutil.rmtree(out, ignore_errors=True)
    out.mkdir(parents=True)

    sources = sorted(p.relative_to(SRC) for d in ("drivers", "core", "net", f"arch/{ARCHES[arch]['family']}",
                                                 f"arch/{ARCHES[arch]['sub']}")
                     for p in (SRC / d).rglob("*.c"))
    with ThreadPoolExecutor(os.cpu_count()) as pool:
        made = list(pool.map(lambda s: (s, *compile_one(arch, s, out)), sources))
    shim, why = compile_one(arch, SHIM / "shim.c", out)
    if not shim:
        raise SystemExit(f"no compila shim.c: {why}")
    usb_shim, why = compile_one(arch, SHIM / "usbhost.c", out)
    if not usb_shim:
        raise SystemExit(f"no compila usbhost.c: {why}")

    # Es driver el que trae la tabla de placas. El resto es lo que los drivers comparten.
    drives = lambda s: is_driver((SRC / s).read_text(errors="replace"))
    usb = [(s, o, why) for s, o, why in made if str(s) in USB]
    if broken := [f"{s}: {why}" for s, o, why in usb if not o] or len(usb) != len(USB):
        raise SystemExit(f"el USB no esta entero: {broken}")
    objects = [str(o) for s, o, _ in made if o and str(s) not in USB]
    library = out / "all.a"
    subprocess.run(["ar", "rcs", str(library), *objects], check=True)
    linker, flat = tool("rust-lld"), flattener()

    def link(entry):
        source, obj, why = entry
        if why := why or BROKEN.get(source.stem, {}).get(arch):
            return source, None, why
        if not obj:
            return source, None, why
        name, image, elf = join(source.stem, [obj, shim])
        return source, image and (name, image, ids_of(elf, image)), None if image else elf

    def join(name, parts):
        """Enlaza un binario. Devuelve el nombre, los bytes y el ELF; o que le falta."""
        elf = out / f"{name}.elf"
        done = subprocess.run(
            [linker, "-flavor", "gnu", "-m", ARCHES[arch]["emulation"], "-pie",
             "--no-dynamic-linker", "-Bsymbolic", "--gc-sections", "-znorelro", "-ztext",
             # Lo que un archivo de iPXE dice necesitar de otro, para que su enlazador lo
             # traiga. No se usa: es solo una forma de nombrarlo.
             *(f"--defsym=obj_{x}=0" for x in ("pci", "legacy", "ethernet")),
             "--error-limit=0", "-T", str(SHIM / "driver.ld"), "-e", "kornelia_start",
             "-o", str(elf), *map(str, parts), str(library)],
            capture_output=True, text=True)
        if done.returncode:
            missing = set(re.findall(r"undefined (?:hidden )?symbol: (\S+)", done.stderr))
            return name, None, f"le falta: {' '.join(sorted(missing)) or done.stderr[:200]}"
        try:
            image, _ = flat.flatten(str(elf), program=True, raw=True)
        except SystemExit as e:
            return name, None, str(e)
        return name, image, elf

    with ThreadPoolExecutor(os.cpu_count()) as pool:
        linked = list(pool.map(link, [m for m in made if str(m[0]) not in USB
                                         and drives(m[0])]))
    good = [d for _, d, _ in linked if d and d[2]]
    _, image, why = join("usb", [o for _, o, _ in usb] + [usb_shim])
    if not image:
        raise SystemExit(f"el USB no se enlaza: {why}")
    for source, _, why in linked:
        if why:
            print(f"  afuera en {arch}: {source.name}: {why}")
    result.write_bytes(pack(good + [("usb", image, [])]))
    cards = len({i for _, _, mine in good for i in mine})
    print(f"{arch}: {result} ({result.stat().st_size} bytes): {len(good)} drivers,"
          f" {cards} placas, y USB")


if __name__ == "__main__":
    main()
