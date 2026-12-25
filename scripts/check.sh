#!/usr/bin/env bash
# El porton completo. Lo corre CI, y conviene correrlo a mano antes de commitear.
#
# Un solo script para las dos cosas a proposito: si CI hiciera algo distinto de
# lo que se puede correr localmente, la unica forma de saber si algo pasa seria
# empujar y esperar.
set -euo pipefail
cd "$(dirname "$0")/.."

if ! command -v cargo >/dev/null && [ -x "$HOME/.cargo/bin/cargo" ]; then
    PATH="$HOME/.cargo/bin:$PATH"
fi

failed=0
skipped=0
# Maquinas que el QEMU de aca no sabe armar. No es una falla, pero decir "todo en
# verde" sin nombrarlas seria mentir.
unbuildable=""
step() { printf '\n\033[1m== %s ==\033[0m\n' "$1"; }
bad()  { printf '\033[31mFALLA: %s\033[0m\n' "$1"; failed=1; }

# Lo que dijo cada maquina, entero. Una falla que no se puede leer obliga a
# reproducirla, y en CI no se puede: los registros vencen y el porton ya no
# esta. CI sube esta carpeta cuando falla.
LOGS=target/porton
rm -rf "$LOGS"
mkdir -p "$LOGS"

# Un solo lugar para los temporales, y **un solo trap**: un segundo `trap ...
# EXIT` no se suma al primero, lo reemplaza, y lo que limpiaba el primero queda.
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# Corre el cliente y deja lo que dijo en `output`.
#
# **El codigo de salida del cliente tambien es una prueba.** Antes se descartaba
# y solo se buscaban textos, asi que una prueba que fallaba sin que nadie
# buscara su marca pasaba de largo.
#
#   run <nombre-del-log> <segundos> <argumentos del cliente...>
run() {
    local name=$1 limit=$2 rc=0
    shift 2
    # `-u`: sin eso, lo que Python tenia en su buffer se pierde cuando `timeout`
    # lo mata — justo en el caso en que hace falta leerlo.
    output=$(timeout "$limit" python3 -u ./scripts/client.py "$@" 2>&1) || rc=$?
    printf '%s\n' "$output" >"$LOGS/$name.log"
    if [ "$rc" -eq 124 ]; then
        bad "$name: no termino en $limit s (queda en $LOGS/$name.log)"
        tail -n 5 "$LOGS/$name.log"
    elif [ "$rc" -ne 0 ]; then
        bad "$name: el cliente salio con $rc (queda en $LOGS/$name.log)"
        hint "FALLA:|no arranco|Error|murio" 10
    fi
}

# La marca con la que una prueba dice que cerro, **como renglon entero**. Por
# pedazos no sirve: "handler durante exec: ok" contiene "exec: ok", asi que la
# prueba de `exec` podia fallar y el porton darla por buena.
closed() { grep -qxFe "  $1" <<<"$output"; }

# Pistas para el que lee la falla. Nunca hacen fallar: con `pipefail`, un `grep`
# que no encuentra nada mataba el porton entero en la primera falla, y tapaba
# todas las que seguian.
hint() { grep -aE "$1" <<<"$output" | head -n "${2:-8}" || true; }

# --- 1. La frontera de portabilidad (D23/D24) -------------------------------
step "frontera"
./scripts/check-boundary.sh || bad "frontera"

# --- 2. El idioma del codigo (regla 6) --------------------------------------
# El codigo Y lo que el kernel dice, en ingles; los comentarios y la
# documentacion, en espanol. Se comprueba por la misma razon que la frontera: la
# regla estaba escrita y se rompio igual, dos veces.
step "idioma del codigo"
if command -v python3 >/dev/null; then
    python3 ./scripts/check-language.py || bad "idioma"
else
    bad "falta python3, que es lo que corre el chequeo de idioma"
fi

# --- 3. Las citas del libro al codigo (D23 aplicado a `libro/`) -------------
# El libro cita `archivo.rs:linea#ancla`, y el kernel se mueve. Una cita vieja
# no se ve rota: se lee igual de bien y dice algo falso, que es peor que un
# enlace muerto. Esta aca por la misma razon que los dos chequeos de arriba —
# una regla que no se comprueba es una intencion — y es lo mas barato del
# porton: no compila nada.
#
# Si falla porque el codigo se corrio de linea, el arreglo es una linea:
#     ./libro/scripts/check-citas.py --fix
step "citas del libro"
if [ ! -d libro ]; then
    echo "SALTEADO: no hay libro/ en este arbol"
elif command -v python3 >/dev/null; then
    python3 ./libro/scripts/check-citas.py || bad "citas del libro"
else
    bad "falta python3, que es lo que corre el chequeo de citas"
fi

# --- 4. Tests del nucleo portable -------------------------------------------
# kernel-core, y la logica de `payload/`, que vive aparte para eso. Los crates de arquitectura son binarios bare-metal y no se
# pueden correr en la maquina de desarrollo.
step "tests del nucleo portable"
cargo test -p kernel-core || bad "tests"
cargo test --locked -p payload --lib || bad "tests de payload"

# --- 5. Las dos arquitecturas compilan (D22) --------------------------------
for arch in x86_64 aarch64; do
    step "compila $arch"
    cargo build --release -p "kernel-$arch" --target "$arch-unknown-uefi" || bad "compilar $arch"
done

# --- 6. Las dos arquitecturas ARRANCAN Y CONTESTAN (D22) --------------------
# Que compile no prueba nada: un puntero mal leido compila perfecto. Se bootean
# las dos en QEMU y se les habla en CBOR, que es como las va a usar un agente.
#
# El cliente hace las dos verificaciones de una: mira el banner de texto del
# arranque y despues pide `describe` por el protocolo.
#
# SKIP_QEMU=1 lo saltea, para una maquina sin firmware UEFI instalado.
if [ "${SKIP_QEMU:-0}" = "1" ]; then
    step "arranque y protocolo"
    echo "SALTEADO por SKIP_QEMU=1"
    skipped=1
elif ! command -v python3 >/dev/null; then
    step "arranque y protocolo"
    bad "falta python3, que es lo que corre el cliente"
else
    # Un payload conocido en el disco. Sin esto, leer un disco de ceros y recibir
    # ceros se ve **igual** que no leer nada: la misma moneda que ya se pago con
    # el IOMMU.
    payload_dir=$tmp/payload
    mkdir -p "$payload_dir"

    for arch in x86_64 aarch64; do
        # El payload lleva codigo maquina, asi que es distinto por arquitectura.
        ./scripts/client.py --arch "$arch" --write-payload "$payload_dir/$arch.bin" >/dev/null
        step "arranca $arch y contesta el protocolo"
        PAYLOAD="$payload_dir/$arch.bin" run "$arch" 480 --arch "$arch" --smp 4 \
            --what memory,tables,cable --clock --msi --deadline --recover --memory \
            --errors --hostile --exec --cores --mailbox --doorbell --handler --during \
            --permission --supervised --on-core --dma --nvme --net --udp \
            --transport --screen

        # Lo que tiene que haber dicho en el banner de texto.
        for expected in "architecture: $arch" "memory:" "tables:" \
                        "in kernel memory" "identity-mapped" \
                        "faults: captured. selftest ok" "machine: acpi" \
                        "the core sleeps between requests" "-- CBOR --"; do
            grep -qFe "$expected" <<<"$output" || bad "$arch no dijo: $expected"
        done

        # Y lo que tiene que haber contestado por el protocolo.
        grep -qFe "ok=True" <<<"$output" || bad "$arch no contesto ok por el protocolo"
        # Con las comillas de la respuesta: "tables:" a secas ya lo dice el
        # banner, asi que buscarlo asi no probaba nada.
        grep -qFe "tables: {'acpi'" <<<"$output" || bad "$arch no devolvio la seccion tables"

        # Y todo lo que un agente puede pedir **mal**: cada error que el
        # protocolo promete tiene que volver con su nombre.
        if ! closed "errores: ok"; then
            bad "$arch no contesta los errores que promete"
            hint "FALLA:" 12
        fi

        # Y todo lo que alguna vez dejo muda a la maquina, junto y en el mismo
        # arranque: cada caso mato al kernel cuando se lo probo.
        if ! closed "aguante: ok"; then
            bad "$arch volvio a caer en algo que ya se habia arreglado"
            hint "FALLA:|murio|Error" 12
        fi

        # Y que el lazo de memoria completo haya cerrado: reclamar, escribir,
        # leer de vuelta lo mismo, y todos los caminos de error.
        if ! closed "lazo de memoria completo: ok"; then
            bad "$arch no cerro el lazo de memoria"
            hint "FALLA:|mem\." 10
        fi

        # Y que haya corrido codigo maquina de verdad: uno que anda y uno que
        # falla, con la maquina viva despues del fault. Es la tesis del
        # proyecto, y es lo que no puede romperse en silencio.
        if ! closed "exec: ok"; then
            bad "$arch no paso la prueba de exec"
            hint "FALLA:|faulted|fault:" 10
        fi

        # Y que haya arrancado los otros nucleos: con -smp 4 tienen que quedar
        # tres andando, porque el cuarto es el que esta contestando.
        if ! closed "nucleos: ok (3 arrancados)"; then
            bad "$arch no arranco los otros nucleos"
            hint "FALLA:|id=" 10
        fi

        # Y el segundo canal: un pedido que entra por el buzon y se contesta
        # por el buzon, que es lo que promete D17.
        if ! closed "buzon: ok"; then
            bad "$arch no cerro el segundo canal"
            hint "FALLA:|buzon|listen" 10
        fi

        # Y el timbre: el agente lo toca con codigo maquina propio y el kernel
        # lo cuenta. Que el contador suba prueba que la interrupcion llego.
        if ! closed "timbre: ok"; then
            bad "$arch no cerro el timbre del buzon"
            hint "FALLA:|timbre|sono" 10
        fi

        # Y los handlers del agente: se instalan, se hacen sonar con codigo del
        # agente, y el kernel los llama. Que la cuenta suba lo prueba.
        if ! closed "handler: ok"; then
            bad "$arch no cerro los handlers del agente"
            hint "FALLA:|irq.install|atendida" 10
        fi

        # Y que el handler corra DURANTE un exec (D9, D29). La prueba no admite
        # interpretacion: el codigo del agente espera a su propio handler, asi
        # que si las interrupciones estuvieran cerradas no volveria nunca.
        if ! closed "handler durante exec: ok"; then
            bad "$arch no atiende interrupciones durante un exec"
            hint "FALLA:|durante" 10
        fi

        # Y que el permiso de memoria del agente lo haga cumplir el hardware
        # (D27). La prueba no es lo que el kernel dice, es que el kernel deje de
        # poder ejecutar ahi.
        if ! closed "permiso: ok"; then
            bad "$arch no hace cumplir el permiso de la memoria del agente"
            hint "FALLA:|user=|separation" 10
        fi
        grep -qFe "kernel/agent separation: the hardware enforces it" <<<"$output" \
            || bad "$arch no informa que el hardware haga cumplir la separacion"

        # Y que se le pueda escribir un driver a un aparato de verdad usando
        # **solo los once verbos**. Es la primera prueba de que la superficie
        # alcanza: no hay un verbo `disco`, hay memoria, permiso de DMA y
        # registros. Que el controlador conteste quien es prueba el camino
        # entero — leyo el pedido de una cola en RAM por DMA, el IOMMU lo dejo,
        # y escribio la respuesta donde se le dijo.
        if ! closed "nvme: ok"; then
            bad "$arch no pudo manejar el controlador NVMe"
            hint "FALLA:|controlador|nvme" 10
        fi
        grep -qFe "serie 'kornelia'" <<<"$output" \
            || bad "$arch no le hablo al disco que le pusimos"
        # Y que haya leido del disco lo que se escribio. Que devuelva el bloque
        # que se le pidio y no siempre el primero es parte de la prueba.
        grep -qFe "traen lo que se escribio" <<<"$output" \
            || bad "$arch no leyo del disco lo que se le escribio"
        # Y el cargador entero (D19): traer el payload del disco y saltar. Que
        # deje 0xc0ffee prueba que corrio **lo que estaba en el disco**, no
        # cualquier cosa que hubiera en esa memoria.
        grep -qFe "payload cargado:" <<<"$output" \
            || bad "$arch no cargo el payload del disco"
        grep -qFe "y corrio: dejo 0xc0ffee" <<<"$output" \
            || bad "$arch no ejecuto el payload que trajo del disco"

        # Y la placa de red, que es el otro driver escrito con los once verbos.
        # La prueba no le cree al kernel: se manda un ARP y tiene que volver una
        # respuesta con una MAC que no teniamos, dirigida a la nuestra —que la
        # leimos de la placa—, asi que no se puede fabricar de este lado.
        if ! closed "red: ok"; then
            bad "$arch no pudo manejar la placa de red"
            hint "FALLA:|placa|ARP" 8
        fi
        grep -qFe "contesto 10.0.2.2" <<<"$output" \
            || bad "$arch no recibio la respuesta del otro extremo del cable"

        # Y que por ahi viaje algo con destinatario: un datagrama que sale de un
        # socket de esta maquina, cruza la red, lo levanta el driver del agente,
        # y vuelve. Lo que vuelve **no es lo que se mando** —el agente contesta
        # otra cosa—, porque un eco podria venir de cualquier lado del camino.
        if ! closed "udp: ok"; then
            bad "$arch no cerro el camino de ida y vuelta con el host"
            hint "FALLA:|llego|volvio" 8
        fi

        # Y el transporte de D5, que es lo que el proyecto venia prometiendo
        # desde el primer commit: el kernel contesta el protocolo **por la red**.
        # El pedido no sale por el cable — sale de un socket, entra por la placa,
        # y lo mueve al buzon un bucle de codigo maquina del agente en su propio
        # nucleo. El cable solo arma todo y pregunta despues, que es justo lo que
        # D17 exige que siga andando.
        if ! closed "transporte: ok"; then
            bad "$arch no contesta el protocolo por la red"
            hint "FALLA:|anoto el bucle|por la RED" 8
        fi
        grep -qFe "por la RED contesto: id=4242" <<<"$output" \
            || bad "$arch no contesto por la red el pedido que se le hizo por la red"
        # Y que lo que contesto sea la maquina de verdad y no un eco: el reloj
        # solo lo sabe el kernel.
        grep -qE "clock=\{'kind': '(tsc|cntpct)'" <<<"$output" \
            || bad "$arch contesto por la red algo que no salio del kernel"

        # Y la pantalla: el segundo cable del cordon (D5). La prueba no le cree
        # al kernel — se le pide a QEMU una foto y se **lee el texto de la
        # imagen**, comparando cada celda contra la misma tipografia que el
        # kernel tiene adentro. Que aparezca el ultimo renglon del arranque
        # quiere decir que la pantalla lo acompano hasta el final.
        #
        # Importa en hierro de verdad: una PC moderna no tiene puerto serie, asi
        # que sin esto arranca y no hay forma de enterarse de nada.
        if ! closed "pantalla: ok"; then
            bad "$arch no escribe en la pantalla"
            hint "FALLA:|pantalla|screen" 6
        fi

        # Y que no se haya perdido **ni un byte** del cable. Un pedido al que le
        # falta un byte se ve como una maquina colgada, y sin esto seria un
        # misterio: paso, y costo un rato encontrarlo.
        if ! grep -qFe "'dropped': 0" <<<"$output"; then
            bad "$arch perdio bytes del cable"
            hint "cable:" 2
        fi

        # Y que la memoria que el kernel necesita para si aparezca como suya en
        # el mapa. En x86_64 el trampolin que arranca los otros nucleos pasa por
        # una pagina baja y fija: si el agente la pudiera reclamar, el kernel se
        # quedaria sin poder arrancar nucleos. Se comprueba en el mapa y no en
        # el rechazo, porque lo que importa es que el agente **lo vea antes**.
        if [ "$arch" = "x86_64" ]; then
            grep -qE "0x0+8000 +8 KiB +kernel" <<<"$output" \
                || bad "$arch no reserva la pagina del trampolin en el mapa"
        fi

        # Y la persistencia (D18/D19), que necesita **dos arranques**: uno graba
        # un programa distinto del que el disco traia, y otro —maquina nueva,
        # sin grabar nada— lo encuentra y lo corre. En un solo arranque no se
        # podria distinguir de haberlo dejado en memoria.
        disk="$payload_dir/$arch-persist.img"
        rm -f "$disk"
        main_output=$output
        DISK="$disk" PAYLOAD="$payload_dir/$arch.bin" \
            run "$arch-graba" 240 --arch "$arch" --smp 4 --persist
        grep -qFe "persistencia: ok" <<<"$output" || bad "$arch no pudo grabar en el disco"

        DISK="$disk" run "$arch-vuelve" 240 --arch "$arch" --smp 4 --persist-check
        grep -qFe "persistencia: ok" <<<"$output" \
            || bad "$arch no encontro lo grabado despues del reinicio"
        grep -qFe "dejo 0xbeef" <<<"$output" \
            || bad "$arch corrio otra cosa que lo que se habia grabado"
        # Lo que sigue vuelve a mirar la corrida grande.
        output=$main_output

        # Y que el puerto serie en uso sea el que dice la maquina, no el
        # horneado (deuda 2). La prueba no es que lo informe: es que **todo lo
        # que sigue sale por ahi**, asi que si esa direccion fuera mala esta
        # linea no llegaria. Solo aarch64: en x86_64 el UART esta en puertos de
        # E/S y no hay a donde mudarse, cosa que el kernel tambien dice.
        if [ "$arch" = "aarch64" ]; then
            grep -qFe ", the machine says so" <<<"$output" \
                || bad "$arch no usa el puerto serie que informa la maquina"
        fi

        # Y que un nucleo reclamado pueda recibir trabajo (D13). La prueba no
        # es lo que el kernel dice: el propio codigo del agente informa en que
        # nucleo esta corriendo, y tiene que dar uno distinto del que atiende.
        if ! closed "trabajo en otro nucleo: ok"; then
            bad "$arch no le puede dar trabajo a un nucleo reclamado"
            hint "FALLA:|corriendo|nucleo reclamado" 10
        fi

        # Y el IOMMU (D8). La prueba no es lo que el kernel dice: se le pide a
        # un aparato de verdad que escriba en la memoria del agente **sin haberlo
        # declarado** y la memoria tiene que quedar intacta; declarado, la misma
        # escritura tiene que llegar; y al soltar el reclamo, dejar de llegar.
        #
        # Se exige en las dos, y con el mismo texto: VT-d en x86_64, SMMUv3 en
        # aarch64. Que el kernel diga "todavia no lo programo" dejo de alcanzar
        # el dia que hubo con que programarlo.
        # Y que un aparato de verdad dispare su interrupcion **escribiendo en
        # memoria** (MSI), que es como interrumpen los aparatos de hoy. La
        # prueba no le cree al kernel: el handler del agente deja una marca en
        # su propia memoria y se comprueba que aparezca.
        if ! closed "msi: ok"; then
            bad "$arch no deja que un aparato dispare su interrupcion por escritura"
            hint "FALLA:|marca|eligio" 6
        fi

        # Y el plazo que declara el agente (D18 tenia el mismo problema, pero
        # aca es el nucleo del protocolo el que se salva). La prueba no admite
        # interpretacion: se corre un bucle sin salida **sin nucleo**, o sea
        # justo donde antes se perdia la maquina. Si el plazo no se cumpliera,
        # el cliente se quedaria esperando para siempre.
        if ! closed "plazo: ok"; then
            bad "$arch no hace cumplir el plazo que declara el agente"
            hint "FALLA:|plazo|cortado" 6
        fi

        # Y que un nucleo cuyo codigo no vuelve se pueda recuperar. Las dos
        # mitades: el que no enmascara se corta y **vuelve a servir**, y el que
        # si enmascara no se puede cortar y el kernel lo dice en vez de mentir.
        if ! closed "recuperar un nucleo: ok"; then
            bad "$arch no recupera un nucleo cuyo codigo no vuelve"
            hint "FALLA:|recuperado|no lo pudo cortar" 6
        fi

        # Y el reloj (deuda 17). La prueba no es que informe un numero: es que
        # dos lecturas separadas por un tiempo conocido den ese tiempo.
        if ! closed "reloj: ok"; then
            bad "$arch no mide tiempo con su propio reloj"
            hint "FALLA:|reloj|marco" 5
        fi

        if ! closed "dma: ok"; then
            bad "$arch no cerro la prueba del IOMMU"
            hint "FALLA:|iommu|dma|memoria quedo" 10
        fi

        # Y la mitad de arriba de D27: el agente declara con que privilegio
        # corre, y el hardware lo hace cumplir. La prueba no es lo que el kernel
        # dice: es que la instruccion que apaga las interrupciones —la unica de
        # la que el kernel no podia volver— vuelva como fault estructurado.
        if ! closed "supervisado: ok"; then
            bad "$arch no hace cumplir el privilegio declarado"
            hint "FALLA:|supervis|mode=" 10
        fi

        n=$(grep -cE '^ +0x[0-9a-f]{16} ' <<<"$output" || true)
        if [ "$n" -lt 5 ]; then
            bad "$arch devolvio solo $n regiones por el protocolo"
            printf '%s\n' "$output" | tail -5
        else
            echo "  $n regiones por el protocolo"
        fi
    done

    # --- 6. El blob: persistencia a traves del reinicio (D18, D19, D20) ----
    #
    # El firmware trae `blob.bin` de la particion y el kernel lo corre antes de
    # escuchar el cable. Se exigen **las tres mitades**:
    #
    #   1. que corra, y que el kernel pueda contar que corrio;
    #   2. que le pueda **pedir cosas al kernel** por la ventanilla que recibe al
    #      arrancar — sin eso el blob solo tiene la maquina cruda, que alcanza
    #      para un cargador (D19) y no para algo que quiera reclamar memoria;
    #   3. que un byte por el cable lo cancele — sin eso, un blob roto deja la
    #      maquina inutil en cada arranque y hay que sacar el disco.
    #
    # La (2) no se cree por lo que devuelve la ventanilla: se comprueba mirando
    # los reclamos de la maquina, que es donde tiene que haber quedado la huella
    # de un pedido que nunca paso por el cable.
    # --- Y el blob de verdad: compilado, no armado a mano -------------------
    #
    # El de abajo son bytes escritos a mano, que alcanzan para probar el
    # mecanismo. Este es un blob **compilado desde Rust** a un binario plano, que
    # es lo que D19/D20 quieren adentro de la particion: la unica forma de que
    # ahi entre un driver.
    #
    # Lo que se le exige es que **recorra el bus PCIe y encuentre el disco**,
    # que necesita cinco verbos andando por la ventanilla (`describe`,
    # `mem.claim`, `mem.read`, `mem.write` y `release`). Es el primer paso del
    # cargador de D19.
    step "el blob compilado carga un programa del disco y lo corre (D19)"
    for arch in x86_64 aarch64; do
        if ! ./scripts/build-blob.sh "$arch" >/dev/null 2>&1; then
            bad "$arch: no se pudo compilar blob/"
            # Nunca hace fallar: sin el `|| true`, un motivo que no diga "error"
            # mataba el porton aca y tapaba todo lo que sigue.
            { ./scripts/build-blob.sh "$arch" 2>&1 || true; } | tail -n 5
            continue
        fi
        # El programa que va a buscar. Lo escribe el cliente en el disco, asi que
        # **no esta en la particion**: si el blob lo corre, lo trajo del disco.
        ./scripts/client.py --arch "$arch" --write-payload "$payload_dir/$arch-blobload.bin" >/dev/null
        BLOB="target/blob-$arch.bin" PAYLOAD="$payload_dir/$arch-blobload.bin" \
            run "$arch-blob-compilado" 240 --arch "$arch" --what claims
        # Y esto es D19 entero, en una linea: 0xc0ffee lo deja **el programa que
        # estaba en el disco**, no el blob. Para llegar ahi el blob tuvo que
        # recorrer el bus, encontrar el NVMe por su clase, resetearlo, armarle
        # las colas, declararle el DMA al IOMMU, leer la cabecera del bloque
        # cero, comprobar la suma, traer el payload por DMA y saltar.
        #
        # Ninguna parte se puede saltear sin que esto falle, y el valor no puede
        # aparecer por casualidad: el blob no lo tiene adentro.
        if ! grep -qFe "the blob returned, leaving 0xc0ffee" <<<"$output"; then
            bad "$arch: el blob compilado no cargo el programa del disco"
            hint "blob|faulted|leaving" 4
        fi
        grep -qFe "ok=True" <<<"$output" \
            || bad "$arch: no contesta despues del blob compilado"
        # Y que haya devuelto lo que uso: de todo lo que reclamo, solo puede quedar
        # el programa que cargo. Antes quedaban tomados los registros del disco.
        n=$(grep -oE "'handle': [0-9]+" <<<"$output" | sort -u | wc -l)
        [ "$n" -le 1 ] || bad "$arch: el blob dejo $n reclamos sin devolver"
    done

    # --- El programa que se queda atendiendo (D31) ---------------------------
    #
    # Por los dos caminos por los que puede llegar, porque entra distinto en cada uno:
    # al del disco lo llama el blob, al otro lo salta el kernel.
    #
    # Y contra dos redes. La de QEMU reparte direcciones de verdad, pero no deja mandar
    # un paquete cualquiera; en la otra, el otro extremo del cable es el cliente, y le
    # manda lo que le puede mandar cualquiera que este en la misma red.
    step "un programa atiende por red, y entra solo quien tiene clave (D31)"
    # El tunel se prueba en una red aparte, que se puede armar sin ser administrador
    # donde el sistema lo permite.
    has_wireguard=""
    if command -v "${WG:-wg}" >/dev/null \
        && unshare --map-root-user --net ip link add wg0 type wireguard 2>/dev/null; then
        has_wireguard=1
    else
        unbuildable="$unbuildable\n  - el tunel contra el WireGuard de Linux (falta el paquete wireguard-tools, o permiso para armar una red aparte)"
    fi
    # Y los pendrives los formatea y los revisa alguien que no es este proyecto.
    has_vfat=""
    if (PATH="$PATH:/usr/sbin:/sbin"; command -v mkfs.vfat && command -v fsck.vfat) >/dev/null; then
        has_vfat=1
    else
        unbuildable="$unbuildable\n  - guardar en un pendrive (falta el paquete dosfstools)"
    fi
    for arch in x86_64 aarch64; do
        if ! ./scripts/build-payload.sh "$arch" >/dev/null 2>&1; then
            bad "$arch: no se pudo compilar payload/"
            { ./scripts/build-payload.sh "$arch" 2>&1 || true; } | tail -n 15
            continue
        fi
        program="target/payload-$arch.bin"
        # Se configura **despues** de compilarlo, que es lo que hace posible un
        # instalador que no recompila nada.
        configured() {
            ./scripts/fill-settings.py "$program" "$@" --port 5555 \
                --client "$tmp/$arch-client.conf" >/dev/null
        }
        configured "$tmp/$arch-auto.bin"
        configured "$tmp/$arch-fixed.bin" --v4 10.9.0.7/24,10.9.0.1 --v6 fd00:9::7/64,fe80::1
        configured "$tmp/$arch-router.bin" --v4 10.9.0.7/24 --v6 auto

        # Desde el disco, todo automatico. En un disco aparte: el de siempre queda de una
        # corrida a la otra, y lo que se grabe aca se lo encontraria la prueba que venga
        # despues.
        ./scripts/client.py --arch "$arch" --program "$tmp/$arch-auto.bin" \
            --write-payload "$payload_dir/$arch-program.bin" >/dev/null
        DISK="$tmp/$arch-program.img" \
            BLOB="target/blob-$arch.bin" PAYLOAD="$payload_dir/$arch-program.bin" \
            run "$arch-residente-disco" 240 --arch "$arch" --what cores --resident
        closed "residente: ok" || bad "$arch: el programa del disco no atiende"

        for net in fixed router; do
            BLOB="$tmp/$arch-$net.bin" run "$arch-residente-$net" 240 --arch "$arch" \
                --what cores --resident --own-cable
            closed "residente: ok" || bad "$arch: el programa no atiende (red $net)"
        done

        # Y la puerta, contra el WireGuard de verdad: el del kernel de Linux, configurado
        # con el archivo que se le daria a una persona.
        if [ -n "$has_wireguard" ]; then
            configured "$tmp/$arch-tunnel.bin"
            BLOB="$tmp/$arch-tunnel.bin" run "$arch-tunel" 300 --arch "$arch" --what cores \
                --tunnel "$tmp/$arch-client.conf"
            closed "tunel: ok" || bad "$arch: el WireGuard de Linux no entra, o entra quien no debe"
        fi
    done
    # --- El instalador -------------------------------------------------------
    #
    # Lo unico que usa una persona, asi que se lo prueba como ella: la pagina ya armada,
    # con clics, y despues **la maquina arrancando con lo que salio de la pagina** y el
    # WireGuard de Linux entrando con la llave que la pagina invento.
    step "el instalador arma un pendrive que arranca, y no toca el disco"
    page="$tmp/instalador.html"
    if ! command -v node >/dev/null; then
        unbuildable="$unbuildable\n  - el instalador (falta node)"
    elif ! python3 installer/build.py "$page"; then
        bad "no se pudo armar el instalador"
    else
        node installer/test.cjs "$page" --usb x86_64 "$tmp/usb" || bad "el instalador"
        if command -v firefox >/dev/null; then
            timeout 120 python3 installer/use.py "$page" || bad "usar el instalador"
        else
            unbuildable="$unbuildable\n  - usar el instalador con clics (falta firefox)"
        fi
        cmp -s "$tmp/usb/EFI/BOOT/BOOTX64.EFI" target/x86_64-unknown-uefi/release/kernel.efi \
            || bad "el instalador no lleva el kernel que se compilo"
        if [ -n "$has_wireguard" ]; then
            # Un disco con algo de alguien. Una sesion entera despues tiene que estar igual.
            head -c 16M /dev/urandom >"$tmp/someones.img"
            before=$(sha256sum <"$tmp/someones.img")
            # Y la maquina arranca **del pendrive**, que es lo que hace la de una persona.
            # Sin mkfs.vfat no hay con que armarlo, y va por la carpeta de siempre.
            if [ -n "$has_vfat" ]; then
                ./scripts/make-stick.py "$tmp/installed.img" --room 0 \
                    EFI/BOOT/BOOTX64.EFI="$tmp/usb/EFI/BOOT/BOOTX64.EFI" \
                    blob.bin="$tmp/usb/blob.bin" KORNELIA.DAT="$tmp/usb/KORNELIA.DAT"
                DISK="$tmp/someones.img" STICK="$tmp/installed.img" STICK_BOOT=1 \
                    run x86_64-instalador 300 --arch x86_64 --what cores --store \
                    --tunnel "$tmp/usb/cliente.conf"
                closed "guardado: ok" || bad "no se guarda en el pendrive que arma el instalador"
            else
                DISK="$tmp/someones.img" BLOB="$tmp/usb/blob.bin" run x86_64-instalador 300 \
                    --arch x86_64 --what cores --tunnel "$tmp/usb/cliente.conf"
            fi
            closed "tunel: ok" || bad "no se entra a la maquina con lo que da el instalador"
            [ "$before" = "$(sha256sum <"$tmp/someones.img")" ] \
                || bad "el disco de la maquina cambio, y nadie pidio tocarlo"
        fi
    fi

    # Una placa sin generador de azar, que es lo comun en ARM: no se abre (D32).
    NO_RNG=1 BLOB="$tmp/aarch64-auto.bin" run aarch64-sin-azar 240 --arch aarch64 \
        --what cores --resident
    closed "residente: no abre sin azar" || bad "aarch64 abre la red sin de donde sacar azar"
    # Y con placas de otras marcas (D33): cada una es otro driver, y otro camino por la capa
    # que los sostiene. Van de a tres a la vez, cada maquina con lo suyo: son muchas, y no
    # comparten nada. Son todas las del paquete que QEMU emula y andan.
    card() {
        local arch=$1 nic=$2 log="$LOGS/$1-placa-$2.log"
        WORK="$tmp/$arch-$nic" NIC=$nic BLOB="$tmp/$arch-auto.bin" timeout 200 \
            python3 -u ./scripts/client.py --arch "$arch" --what cores --resident >"$log" 2>&1 \
            && grep -qxFe "  residente: ok" "$log"
    }
    waiting=()
    names=()
    settle() {
        local i
        for i in "${!waiting[@]}"; do
            wait "${waiting[$i]}" || bad "${names[$i]}: no anda (queda en $LOGS)"
        done
        waiting=()
        names=()
    }
    for it in x86_64:e1000e x86_64:rtl8139 x86_64:virtio-net-pci x86_64:vmxnet3 \
              x86_64:i82559c aarch64:e1000e aarch64:rtl8139 aarch64:virtio-net-pci \
              aarch64:vmxnet3; do
        card "${it%:*}" "${it#*:}" &
        waiting+=($!)
        names+=("${it%:*}-placa-${it#*:}")
        [ "${#waiting[@]}" -lt 3 ] || settle
    done
    settle

    # --- USB (D34) -----------------------------------------------------------
    #
    # Lo que se guarda en el pendrive tiene que seguir en **otro arranque**, y del pendrive
    # no puede haber cambiado nada mas: eso lo dice `make-stick.py --compare`, que no lee el
    # FAT con el codigo que se prueba, y despues `fsck.vfat`.
    step "guarda en el pendrive, y sale a la red por un adaptador USB (D34)"
    # usb <nombre> <arquitectura> <marca> <NOMBRE=valor...> -- <argumentos del cliente...>
    usb() {
        local name=$1 arch=$2 want=$3 log vars=()
        shift 3
        while [ "$1" != -- ]; do vars+=("$1"); shift; done
        shift
        log="$LOGS/$arch-usb-$name.log"
        env WORK="$tmp/$arch-usb-$name" BLOB="$tmp/$arch-auto.bin" "${vars[@]}" timeout 240 \
            python3 -u ./scripts/client.py --arch "$arch" --what cores "$@" >"$log" 2>&1 \
            && grep -qxFe "  $want" "$log"
    }
    stick() {
        local boot=BOOTX64
        [ "$1" = x86_64 ] || boot=BOOTAA64
        ./scripts/make-stick.py "$2" --room 16 \
            "EFI/BOOT/$boot.EFI=target/$1-unknown-uefi/release/kernel.efi" \
            "blob.bin=$tmp/$1-auto.bin"
    }
    kept() {
        local arch=$1 image="$tmp/$1-kept.img"
        stick "$arch" "$image" && cp "$image" "$image.before" \
            && usb guardar "$arch" "guardado: ok" STICK="$image" -- --store \
            && usb guardado "$arch" "sigue ahi despues de reiniciar: ok" STICK="$image" -- --stored \
            && ./scripts/make-stick.py --compare "$image.before" "$image"
    }
    also() {
        names+=("$1")
        shift
        "$@" &
        waiting+=($!)
        [ "${#waiting[@]}" -lt 3 ] || settle
    }
    # El desenchufe no se puede probar en ARM con un QEMU viejo: se cuelga QEMU, no la maquina.
    qemu_major() { "$1" --version | grep -oE 'version [0-9]+' | grep -oE '[0-9]+'; }
    # `usb-net` habla RNDIS y ECM: es el unico adaptador que QEMU emula.
    for arch in x86_64 aarch64; do
        also "$arch-usb-red" usb red "$arch" "residente: ok" NIC=usb-net -- --resident
        also "$arch-usb-red-router" usb red-router "$arch" "residente: ok" NIC=usb-net \
            BLOB="$tmp/$arch-router.bin" -- --resident --own-cable
        if [ -n "$has_vfat" ]; then
            also "$arch-usb-guardar" kept "$arch"
            for kind in boot hub ehci plug; do stick "$arch" "$tmp/$arch-$kind.img"; done
            also "$arch-usb-arranque" usb arranque "$arch" "guardado: ok" \
                STICK="$tmp/$arch-boot.img" STICK_BOOT=1 NIC=usb-net -- --store
            also "$arch-usb-hub" usb hub "$arch" "guardado: ok" STICK="$tmp/$arch-hub.img" HUB=1 -- --store
            also "$arch-usb-ehci" usb ehci "$arch" "guardado: ok" \
                STICK="$tmp/$arch-ehci.img" USBHOST=usb-ehci -- --store
            if [ "$arch" = x86_64 ] || [ "$(qemu_major qemu-system-aarch64)" -ge 11 ]; then
                also "$arch-usb-enchufar" usb enchufar "$arch" "enchufar y desenchufar: ok" \
                    STICK="$tmp/$arch-plug.img" NIC=usb-net -- --plug
            else
                unbuildable="$unbuildable\n  - aarch64 desenchufando USB (QEMU 11)"
            fi
        fi
    done
    settle
    if [ -n "$has_wireguard" ]; then
        NIC=usb-net BLOB="$tmp/x86_64-tunnel.bin" run x86_64-usb-tunel 300 --arch x86_64 \
            --what cores --tunnel "$tmp/x86_64-client.conf"
        closed "tunel: ok" || bad "x86_64: el WireGuard de Linux no entra por un adaptador USB"
    fi

    # Y cuando **no** tiene que arrancar. Sin configurar, con algo que no se entiende, y
    # sin un nucleo libre: que lo diga, y que la maquina siga.
    refuses() {
        local name=$1 want=$2
        shift 2
        run "programa-$name" 240 --arch x86_64 --what claims "$@"
        grep -qE "the blob returned, leaving $want[[:space:]]*$" <<<"$output" \
            || { bad "el programa $name no dijo $want"; hint "blob|faulted|leaving" 4; }
        grep -qFe "ok=True" <<<"$output" || bad "no contesta despues del programa $name"
    }
    BLOB=target/payload-x86_64.bin refuses sin-configurar 0x5011d0
    ./scripts/fill-settings.py target/payload-x86_64.bin "$tmp/unreadable.bin" --text prueba
    BLOB="$tmp/unreadable.bin" refuses ilegible 0xbad7
    BLOB="$tmp/x86_64-auto.bin" refuses sin-nucleo 0xbae4 --smp 1
    # Una placa para la que no hay driver: que diga **cual es** (aca, 1022:2000).
    NIC=pcnet BLOB="$tmp/x86_64-auto.bin" refuses placa-desconocida 0x20001022bae3

    step "el blob se carga, le habla al kernel y se puede cancelar"
    blob_dir=$tmp/blob
    mkdir -p "$blob_dir"
    for arch in x86_64 aarch64; do
        ./scripts/client.py --arch "$arch" --write-blob "$blob_dir/blob.bin" >/dev/null

        BLOB="$blob_dir/blob.bin" run "$arch-blob" 240 --arch "$arch" --what claims
        # Con reloj, la ventana se anuncia en milisegundos y no en vueltas: es
        # la diferencia entre un plazo que se puede cumplir y uno que no.
        if ! grep -qE "send any byte within [0-9]+ ms" <<<"$output"; then
            bad "$arch no dice cuanto dura la ventana de rescate"
            hint "blob|mandar" 4
        fi
        if ! grep -qE "the blob returned, leaving 0x[0-9a-f]+" <<<"$output"; then
            bad "$arch no corrio el blob"
            hint "blob|FALLA:" 5
        fi
        # 28672 = 0x7000, que es lo que pide el blob de prueba y nadie mas.
        if ! grep -qFe "'bytes': 28672" <<<"$output"; then
            bad "$arch: el blob no le pudo pedir memoria al kernel"
            hint "blob|claims" 5
        fi

        BLOB="$blob_dir/blob.bin" run "$arch-blob-cancelado" 240 \
            --arch "$arch" --cancel-blob --what claims
        # Y cancelado no tiene que quedar la huella: si el reclamo apareciera
        # igual, el que lo hizo seria otro y la prueba de arriba no probaria nada.
        if grep -qFe "'bytes': 28672" <<<"$output"; then
            bad "$arch: hay un reclamo del blob aunque el blob no corrio"
        fi
        if ! grep -qFe "cancelled: someone is on the other side" <<<"$output"; then
            bad "$arch no deja cancelar el blob por el cable"
            hint "blob|FALLA:" 5
        fi
        # Y en los dos casos la maquina tiene que quedar contestando: un blob
        # que corre no puede dejar al kernel sin cordon (D5, D17).
        grep -qFe "ok=True" <<<"$output" || bad "$arch no contesta despues del blob"
    done

    # --- 7. Y la misma maquina, describiendose por el OTRO dialecto ---------
    #
    # Sin ACPI el firmware pasa un device tree, que es lo que traen las placas
    # ARM embebidas. Es un formato completamente distinto —un arbol de nodos con
    # nombres de texto, en vez de tablas con firma y checksum— y el kernel tiene
    # que poder averiguar lo mismo por los dos (P4, deuda 3).
    #
    # Se corre el IOMMU a proposito: es la prueba que usa **todo** lo que sale
    # de la descripcion junto —los nucleos, el controlador de interrupciones,
    # donde se configura PCIe y donde esta el IOMMU— y encima contra un aparato
    # de verdad. Si algo de eso saliera mal del arbol, esto no cierra.
    step "aarch64 se describe por device tree"
    NO_ACPI=1 run aarch64-device-tree 240 --arch aarch64 --no-acpi --smp 4 \
        --what cpus --memory --cores --dma
    if ! grep -qFe "machine: device tree" <<<"$output"; then
        bad "aarch64 sin ACPI no lee el device tree"
        hint "maquina:|FALLA:" 5
    fi
    for expected in "lazo de memoria completo: ok" "nucleos: ok (3 arrancados)" "dma: ok"; do
        if ! closed "$expected"; then
            bad "aarch64 por device tree no cierra: $expected"
            hint "FALLA:|maquina:" 8
        fi
    done
fi

# --- 8. Y maquinas que no son las de siempre ---------------------------------
#
# Las de arriba son dos y siempre iguales, y por ahi se escondian cosas: el kernel
# andaba en ellas y no en las que son un poco distintas. Cada una de estas no
# arrancaba, o arrancaba y quedaba muda.
if [ "${SKIP_QEMU:-0}" != "1" ] && command -v python3 >/dev/null; then
    step "maquinas distintas de las de siempre"
    odd() {
        local name=$1
        shift
        run "$name" 240 --smp 4 --memory --supervised "$@"
        for expected in "lazo de memoria completo: ok" "supervisado: ok"; do
            closed "$expected" || { bad "$name no cierra: $expected"; hint "FALLA:|tables:|serial:" 8; }
        done
    }
    # Mas de 4 GiB: las tablas de paginas no alcanzaban.
    odd x86_64-8g --arch x86_64 --qemu "-m 8G" --permission
    odd aarch64-8g --arch aarch64 --qemu "-m 8G" --permission
    # Un IOMMU con tres niveles de tablas en vez de cuatro: negaba todo.
    IOMMU_BITS=39 odd x86_64-iommu39 --arch x86_64 --dma
    closed "dma: ok" || bad "x86_64 con un IOMMU de tres niveles no hace DMA"
    # Y uno de ARM que solo traduce en etapa 1, que es como lo arma el QEMU de CI: el
    # kernel exigia la otra, y sin eso no hay disco ni red.
    #
    # El disco se graba aca: antes se leia lo que hubiera dejado la prueba anterior,
    # y el dia que otra dejo otra cosa, parecio que fallaba el SMMU.
    ./scripts/client.py --arch aarch64 --write-payload "$payload_dir/stage1.bin" >/dev/null
    PAYLOAD="$payload_dir/stage1.bin" odd aarch64-smmu-stage1 --arch aarch64 --qemu "-machine type=virt-8.2" --dma --nvme --msi
    for expected in "dma: ok" "nvme: ok" "msi: ok"; do
        closed "$expected" || { bad "aarch64 con un SMMU de etapa 1 no cierra: $expected"; hint "FALLA:" 6; }
    done
    # Un firmware que entrega en EL2, como muchas placas: moria sin decir nada.
    odd aarch64-el2 --arch aarch64 --qemu "-machine virtualization=on" --cores --dma
    closed "nucleos: ok (3 arrancados)" || bad "aarch64 desde EL2 no arranca los otros nucleos"
    closed "dma: ok" || bad "aarch64 desde EL2 no hace DMA"
    # Un GICv3, que es lo que traen las placas de hoy. Es otro controlador: se le habla
    # por registros del procesador, y un aparato interrumpe a traves de un ITS. Y trae
    # una linea que la mascara comun no tapa, asi que ahi se le exige mas.
    need() {
        local name=$1
        shift
        for expected in "$@"; do
            closed "$expected" || { bad "$name no cierra: $expected"; hint "FALLA:|MAL|reason" 8; }
        done
    }
    odd aarch64-gicv3 --arch aarch64 --qemu "-machine gic-version=3" --what exec --cores \
        --on-core --mailbox --doorbell --handler --during --msi --deadline --recover --hostile --dma
    need aarch64-gicv3 "nucleos: ok (3 arrancados)" "trabajo en otro nucleo: ok" "buzon: ok" \
        "timbre: ok" "handler: ok" "handler durante exec: ok" "msi: ok" "plazo: ok" \
        "recuperar un nucleo: ok" "aguante: ok" "dma: ok"
    grep -qFe "'cancel': 'even-if-masked'" <<<"$output" \
        || bad "aarch64 con GICv3 no ofrece cortar a un nucleo que enmascaro"
    # Lo mismo, pero que la maquina lo cuente por el otro dialecto, y entregada en EL2.
    NO_ACPI=1 odd aarch64-gicv3-device-tree --arch aarch64 --no-acpi \
        --qemu "-machine gic-version=3,virtualization=on" --cores --msi --recover --dma
    need aarch64-gicv3-device-tree "nucleos: ok (3 arrancados)" "msi: ok" \
        "recuperar un nucleo: ok" "dma: ok"

    # Una PC sin puerto serie, que son casi todas. No hay por donde hablarle: se la
    # mira por la pantalla, y lo que corre es lo que el blob trae del disco.
    step "una PC sin puerto serie"
    BLOB=target/blob-x86_64.bin PAYLOAD="$payload_dir/x86_64-blobload.bin" \
        run x86_64-sin-serie 120 --arch x86_64 --smp 2 --no-serial
    closed "sin puerto serie: ok" || bad "x86_64 sin puerto serie no llega al final"
    grep -qFe "the blob returned, leaving 0xc0ffee" <<<"$output" \
        || bad "x86_64 sin puerto serie no corre el blob"

    qemu_is_at_least() {
        "qemu-system-$1" --version | head -n 1 | grep -oE '[0-9]+\.[0-9]+' | head -n 1 \
            | { read -r have; [ "$(printf '%s\n%s\n' "$2" "$have" | sort -V | head -n 1)" = "$2" ]; }
    }
    # Nucleos con numero de 256 para arriba: se los nombra con 32 bits, y para eso el
    # controlador de cada uno se maneja de otra forma.
    if qemu_is_at_least x86_64 9.0; then
        step "x86_64 con nucleos de numero 256"
        far="-smp 1,sockets=3,cores=65,threads=1,maxcpus=195"
        for core in 0 1; do
            far="$far -device max-x86_64-cpu,socket-id=2,core-id=$core,thread-id=0"
        done
        run x86_64-x2apic 300 --arch x86_64 --smp 1 --qemu "$far" --what interrupts --memory \
            --cores --on-core --mailbox --doorbell --handler --during --msi --deadline \
            --recover --hostile --transport
        need x86_64-x2apic "nucleos: ok (2 arrancados)" "trabajo en otro nucleo: ok" \
            "buzon: ok" "timbre: ok" "handler: ok" "handler durante exec: ok" "msi: ok" \
            "plazo: ok" "recuperar un nucleo: ok" "aguante: ok" "transporte: ok"
        # Lo dice el codigo que corrio ahi, no el kernel.
        grep -qE "corriendo en uno: +rax=256 " <<<"$output" \
            || bad "x86_64 no corrio nada en el nucleo 256"
    else
        unbuildable="$unbuildable\n  - x86_64 con nucleos de numero 256 (QEMU 9.0)"
    fi
    # Dos raices de bus con un SMMU en cada una, y el disco en la segunda.
    if qemu-system-aarch64 -device help 2>&1 | grep -q '"arm-smmuv3"'; then
        step "aarch64 con dos SMMU"
        PAYLOAD="$payload_dir/stage1.bin" SMMUS=2 run aarch64-dos-smmu 300 --arch aarch64 --smp 4 --what iommu --dma --msi --nvme
        need aarch64-dos-smmu "dma: ok" "msi: ok" "nvme: ok"
        grep -qFe "on, all 2 of them" <<<"$output" || bad "aarch64 no prende los dos SMMU"
        SMMUS=2 BLOB=target/blob-aarch64.bin PAYLOAD="$payload_dir/aarch64-blobload.bin" \
            run aarch64-dos-smmu-blob 240 --arch aarch64 --smp 4 --what claims
        grep -qFe "the blob returned, leaving 0xc0ffee" <<<"$output" \
            || bad "aarch64: el cargador no encuentra un disco en otra raiz"
    else
        unbuildable="$unbuildable\n  - aarch64 con dos SMMU (QEMU 10.2)"
    fi
fi

echo
if [ "$failed" -ne 0 ]; then
    printf '\033[31mHAY FALLAS\033[0m\n'
    exit 1
fi
if [ "$skipped" -ne 0 ]; then
    # Decir "todo" seria mentir: lo que no se corrio no esta en verde.
    printf '\033[33mVERDE LO QUE SE CORRIO, pero NO se booteo nada (SKIP_QEMU)\033[0m\n'
    exit 0
fi
if [ -n "$unbuildable" ]; then
    printf '\033[33mEste QEMU no sabe armar, y no se probo:\033[0m%b\n' "$unbuildable"
fi
printf '\033[32mTODO EN VERDE\033[0m\n'
