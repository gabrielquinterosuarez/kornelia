#!/usr/bin/env bash
# Compila `payload/`, el programa del agente que corre en la maquina (D31), a un
# binario plano.
#
#     ./scripts/build-payload.sh x86_64   [salida]
#     ./scripts/build-payload.sh aarch64  [salida]
#
# El mismo archivo sirve en los dos lugares: grabado en el disco, de donde lo trae
# el blob (D19), o puesto como `blob.bin` al lado del kernel.
set -euo pipefail
cd "$(dirname "$0")/.."

ARCH=${1:?uso: build-payload.sh <x86_64|aarch64> [salida]}
OUT=${2:-target/payload-$ARCH.bin}

case "$ARCH" in
    x86_64)  TARGET=x86_64-unknown-none ;;
    aarch64) TARGET=aarch64-unknown-none ;;
    *) echo "arquitectura desconocida: $ARCH" >&2; exit 1 ;;
esac

if ! command -v cargo >/dev/null && [ -x "$HOME/.cargo/bin/cargo" ]; then
    PATH="$HOME/.cargo/bin:$PATH"
fi
if ! command -v cargo >/dev/null; then
    echo "FALTA cargo. Instalar con:" >&2
    echo "  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh" >&2
    exit 1
fi
# Por que no va en `rust-toolchain.toml`: ver `build-blob.sh`.
if ! rustup target list --installed 2>/dev/null | grep -qx "$TARGET"; then
    echo "agregando el target $TARGET..."
    rustup target add "$TARGET" >/dev/null
fi

# Los tres `_backend` eligen la version **portable** de cada cifrado. Por omision
# miran que sabe hacer el procesador y usan sus registros anchos si los hay — pero
# que el procesador los tenga no quiere decir que alguien los haya habilitado, y
# aca no los habilito nadie: la primera cuenta seria una excepcion.
#
# `-pie` es lo que hace que el enlazador anote que direcciones hay que corregir.
# `-z text` prohibe que alguna caiga adentro del codigo. `-z norelro` saca una
# proteccion que le tendria que poner alguien al cargarlo, y aca no hay nadie.
# `--locked`: que se compile con las bibliotecas que dice `Cargo.lock` y con
# ninguna otra. Es lo que hace que una version distinta no se cuele sola.
RUSTFLAGS="-C relocation-model=pic \
--cfg curve25519_dalek_backend=\"serial\" \
--cfg chacha20_backend=\"soft\" \
--cfg poly1305_backend=\"soft\" \
-C link-arg=-T$(pwd)/payload/payload.ld \
-C link-arg=--gc-sections \
-C link-arg=-pie \
-C link-arg=--no-dynamic-linker \
-C link-arg=-ztext \
-C link-arg=-znorelro \
-C relro-level=off \
-C link-arg=-znoexecstack" \
    cargo build --release --locked -p payload --bin payload --target "$TARGET"

python3 scripts/flatten-elf.py --program "target/$TARGET/release/payload" "$OUT"

# Y atras, en la pagina siguiente, los drivers de red (D33). Se compilan una vez: solo
# cambian si cambia `drivers/`.
PACK=target/drivers-$ARCH.pack
if [ ! -f "$PACK" ] || [ -n "$(find drivers -newer "$PACK" -type f -not -name '*.pyc' -print -quit)" ]; then
    python3 drivers/build.py "$ARCH" "$PACK"
fi
truncate -s %4096 "$OUT"
cat "$PACK" >>"$OUT"
echo "$ARCH: $OUT ($(stat -c%s "$OUT") bytes)"
