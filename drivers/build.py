#!/usr/bin/env python3
"""Compila los drivers de red de iPXE y los junta en un paquete (D33).

    ./drivers/build.py x86_64  [salida]
    ./drivers/build.py aarch64 [salida]

Cada driver sale a un binario plano que se carga solo, y el paquete es un indice de que
placas maneja cada uno, seguido de los binarios. El formato esta abajo, en `pack`, y del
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
    known = source.stem.replace("-", "_")
    done = subprocess.run(
        ["clang", *flags(arch), f"-DOBJECT={known}", "-c", "-o", str(obj), str(source)],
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

    # Es driver el que trae la tabla de placas. El resto es lo que los drivers comparten.
    drives = lambda s: is_driver((SRC / s).read_text(errors="replace"))
    objects = [str(o) for _, o, _ in made if o]
    library = out / "all.a"
    subprocess.run(["ar", "rcs", str(library), *objects], check=True)
    linker, flat = tool("rust-lld"), flattener()

    def link(entry):
        source, obj, why = entry
        if why := why or BROKEN.get(source.stem, {}).get(arch):
            return source, None, why
        if not obj:
            return source, None, why
        elf = out / f"{source.stem}.elf"
        done = subprocess.run(
            [linker, "-flavor", "gnu", "-m", ARCHES[arch]["emulation"], "-pie",
             "--no-dynamic-linker", "-Bsymbolic", "--gc-sections", "-znorelro", "-ztext",
             # Lo que un archivo de iPXE dice necesitar de otro, para que su enlazador lo
             # traiga. No se usa: es solo una forma de nombrarlo.
             *(f"--defsym=obj_{x}=0" for x in ("pci", "legacy", "ethernet")),
             "--error-limit=0", "-T", str(SHIM / "driver.ld"), "-e", "kornelia_start",
             "-o", str(elf), str(obj), str(shim), str(library)],
            capture_output=True, text=True)
        if done.returncode:
            missing = set(re.findall(r"undefined (?:hidden )?symbol: (\S+)", done.stderr))
            return source, None, f"le falta: {' '.join(sorted(missing)) or done.stderr[:200]}"
        try:
            image, _ = flat.flatten(str(elf), program=True, raw=True)
        except SystemExit as e:
            return source, None, str(e)
        return source, (source.stem, image, ids_of(elf, image)), None

    with ThreadPoolExecutor(os.cpu_count()) as pool:
        linked = list(pool.map(link, [m for m in made if drives(m[0])]))
    good = [d for _, d, _ in linked if d and d[2]]
    for source, _, why in linked:
        if why:
            print(f"  afuera en {arch}: {source.name}: {why}")
    result.write_bytes(pack(good))
    cards = len({i for _, _, mine in good for i in mine})
    print(f"{arch}: {result} ({result.stat().st_size} bytes): {len(good)} drivers,"
          f" {cards} placas")


if __name__ == "__main__":
    main()
