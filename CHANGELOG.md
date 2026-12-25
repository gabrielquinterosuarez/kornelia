# Historial

Formato: lo que cambió y **por qué importa**, no la lista de commits. El detalle
de cada decisión vive en [`docs/DISENO.md`](docs/DISENO.md).

## 0.1.0 — sin publicar

La primera versión que se puede mostrar. Es un **experimento**, no un sistema
operativo de propósito general, y conviene leer la sección *Qué NO hay* del
README antes que ésta.

### El kernel

- Arranca por **UEFI en x86_64 y aarch64**, le toma la máquina al firmware y
  habla **CBOR** por el cordón umbilical (D6). Las dos arquitecturas en verde
  desde el primer commit, y la frontera la verifica CI (D22/D23).
- **Los once verbos**, enteros en las dos: `describe`, `mem.claim`, `mem.read`,
  `mem.write`, `core.claim`, `exec`, `irq.install`, `irq.install_raw`,
  `dma.allow`, `release`, `listen`.
- **Los faults vuelven como datos** (P5): causa, dirección y registros. Ni
  siquiera destruyendo el puntero de pila se pierde la máquina.
- **El agente declara con qué privilegio corre** (D27) y **cuánto puede tardar**.
  El kernel ofrece los dos modos y no elige.
- **El IOMMU arranca encendido y vacío** (D8): sin declarar nada, ningún aparato
  llega a la memoria. VT-d y SMMUv3, todas las unidades que haya.
- **GICv2 y GICv3**, y en x86_64 núcleos de más de ocho bits de número (x2APIC).
- **Un handler del agente que no vuelve se corta**, si el agente declaró cuánto
  puede tardar.
- La máquina se describe por **ACPI y por device tree**, y cuál usar no lo elige
  el kernel: es cuál dejó el firmware.

### Lo que el agente escribió encima

No es el kernel (D4): usa sólo los once verbos.

- Driver de **NVMe** que lee y escribe, así que lo grabado sobrevive al reinicio.
- Driver de **red** (Intel 82540EM) que manda y recibe paquetes.
- **El transporte de D5**: el kernel contesta el protocolo por red, por un buzón
  que el agente le entregó con `listen`.

### El blob (D19/D20)

- `blob/` **se compila** a binario plano para las dos arquitecturas.
- Adentro tiene un **cargador NVMe completo**: trae del disco un programa que no
  está en la partición y lo corre.
- Se puede **cancelar desde el cable** en los primeros dos segundos, que es lo
  que hace que un blob roto no deje la máquina inútil en cada arranque.

### El programa de red (D31), empezado

- `payload/` puede **llevar bibliotecas adentro**: se corrige las direcciones solo al
  arrancar. Era lo que impedía poner ahí el cifrado.
- Sirve igual desde el disco o como `blob.bin`, así que instalar no obliga a pisar el
  disco de la máquina.
- Se configura **sin recompilar**: las claves van a un hueco fijo del archivo.
- **Consigue dirección solo**, IPv4 e IPv6, y atiende desde un núcleo propio sin nadie del
  otro lado del cable.
- **Y deja entrar sólo a quien tiene clave**, por WireGuard. Entra el cliente de cualquier
  sistema; se prueba contra el del kernel de Linux.
- **Y adentro del túnel se habla el protocolo**, el mismo que por el cable. El que se va a
  mitad de un pedido no le deja nada al que llega, y el que llega corta al que estaba.
- El kernel le pide **azar al firmware** y lo entrega una sola vez (D32). Sin de dónde
  sacarlo, la red no se abre.
- **Trae drivers para cientos de placas de red** (D33): los de iPXE, sin modificar. Carga
  sólo el que corresponde, y si no hay ninguno dice qué placa es.
- **Muestra en la pantalla a qué dirección conectarse**, con un cartel.
- **Hay instalador**: una página que se abre sin internet, inventa las llaves y arma el
  pendrive. Se comprueba que la máquina arranque con lo que da, y que el disco quede igual.
- **Anda con adaptadores de red USB** (D34), también enchufados después de arrancar. Si la
  placa de la PC se queda sin cable, pasa al adaptador.
- **Guarda en el pendrive** lo que el agente quiera conservar al apagar: en un archivo,
  `KORNELIA.DAT`, y nunca afuera de él.
- Un paquete que lo haga entrar en pánico no lo deja muerto: **se levanta solo**. Y los dos
  que se sabe que tiran a la biblioteca de red ni le llegan.

### Antes de mostrarlo

- **Se auditó todo el código** y se arregló lo que salió: sesenta cosas, en
  [`docs/AUDITORIA.md`](docs/AUDITORIA.md). Once dejaban la máquina muda, algunas desde
  código sin privilegio.
- Arranca con **más de 4 GiB de RAM**, desde **EL2**, con un IOMMU de **tres
  niveles**, y con un SMMU que sólo traduce en **etapa 1** — que es lo que tenía a CI
  en rojo desde el principio.

### Sobre la estabilidad

**Nada de esto es estable todavía.** La superficie de once verbos es lo más
firme que hay —está pensada para no crecer— pero el formato de las respuestas,
el acuerdo del buzón y el formato del payload en disco pueden cambiar sin aviso
mientras la versión empiece con cero.
