# Auditoría del código — 2026-12-16

Se leyó todo el código en cinco zonas con las mismas nueve preguntas: entradas extremas, simetría
entre tomar y devolver, concurrencia, hardware, paridad entre arquitecturas, silencios, esperas,
comentarios falsos y desperdicio.

**Los 60 están arreglados**, salvo donde dice otra cosa en *Lo que quedó*. Lo de abajo está escrito
en presente porque es lo que se encontró, no lo que hay. Las pruebas que lo sostienen son
`client.py --hostile`, `--errors`, y el último paso del portón.

**Cuánto creerle a cada uno:**

- **PROBADO** — se disparó contra el kernel en QEMU y se vio el resultado (x86 = x86_64, arm = aarch64).
- **LEÍDO** — se verificó en el código; no se disparó.
- **INFORMADO** — lo encontró un agente leyendo; falta una segunda mirada antes de arreglarlo.

## 1. Código sin privilegio, o un pedido legítimo, deja la máquina muda

| # | Qué pasa | Dónde | Certeza |
|---|---|---|---|
| 1 | **Medio pedido por el buzón deja sordo al cable.** Los dos canales llenan el mismo buffer: si al transporte se le pierde un datagrama, lo que llega por el cable se pega atrás. Rompe D17. | `protocol.rs`, `serve` | PROBADO x86, arm |
| 2 | **Un cliente que se va a mitad de un pedido deja el cable mudo** para el que se reconecta (D14). No hay forma de volver a empezar. | `protocol.rs`, `serve` | PROBADO x86, arm |
| 3 | **`release` no saca los handlers.** La interrupción salta con privilegio a memoria que ya es de otro. Y no hay forma de desinstalar: a los ocho se llena la tabla para siempre. | `protocol.rs`, `release`; `handlers.rs` | PROBADO x86, arm |
| 4 | **`irq.install` acepta memoria `user:true`** y la máquina muere al sonar. `exec raw` sí lo rechaza. | `protocol.rs`, `irq_install` | PROBADO x86, arm |
| 5 | **Cualquier fault de un handler del agente**, sin un `exec` en curso, detiene el núcleo del protocolo. | `idt.rs`, `vectors.rs` | PROBADO x86, arm (por 3 y 4) |
| 6 | **`supervised` mata la máquina cambiando el registro GS** (tres instrucciones). Falta `swapgs`. Rompe D27 y D29. | `exec.rs`, `percpu.rs` (x86) | PROBADO x86 |
| 7 | **`supervised` mata la máquina prendiendo el bit TF** (paso a paso). Ni el plazo lo saca. | `idt.rs`, `irq.rs`: `divert` no limpia RFLAGS | PROBADO x86 |
| 8 | **Con el bit NT prendido, todo `exec supervised` posterior falla** como `protection`. | ídem | PROBADO x86 |
| 9 | **`irq.install {interrupt:132}` le roba la interrupción al cable serie.** El número se recorta a 8 bits. | `irq.rs` (x86) | PROBADO x86 |
| 10 | **`deadline_ms: 0` con un bucle infinito cuelga la máquina.** El aviso llega antes de que `exec` esté armado y se descarta. | `irq.rs`, `exec.rs` | PROBADO x86, arm |
| 11 | **`listen` sobre un reclamo desalineado mata el kernel.** Alcanza con haber reclamado antes 5 bytes: `align` por omisión es 1. | `channel.rs`, `adopt` | PROBADO arm (x86 lo tolera) |
| 12 | Una interrupción entre `msr elr_el1` y `eret` arruina la entrada a `supervised`. | `exec.rs` (arm) | LEÍDO |
| 13 | La puerta de servicio no guarda ELR/SPSR, y un `exec` pedido por el blob rompe el `exec` de afuera. | `exec.rs` | INFORMADO |
| 14 | La puerta de servicio no valida los punteros del blob: sin privilegio, puede hacer que el kernel se pise solo. | `protocol.rs`, `serve_blob` | LEÍDO |
| 15 | Un NMI que llega cuando el trabajo ya terminó mata al núcleo reclamado. | `idt.rs`, `work.rs` | INFORMADO |

## 2. Permisos que quedan puestos

| # | Qué pasa | Dónde | Certeza |
|---|---|---|---|
| 16 | **`dma.allow` que falla por la mitad deja al aparato con acceso** que `release` no revoca, porque no quedó anotado. Pasa con reclamos grandes (80 MiB contesta `no table pages left`) y con el permiso número 33. | `protocol.rs`, `dma_allow`; `iommu.rs`, `smmu.rs` | Error PROBADO; acceso residual LEÍDO |
| 17 | **Dos reclamos en la misma página comparten permiso de DMA**, y soltar uno se lo corta al otro. | `iommu.rs`, `smmu.rs`, `map` | LEÍDO |
| 18 | El blob suelta su memoria sin revocar nada: sigue `user`, con DMA y con buzón. | `lib.rs`, `run_blob` | LEÍDO |
| 19 | Al cambiar un permiso no se invalida el TLB de los otros núcleos. | `paging.rs` | LEÍDO arm, INFORMADO x86 |
| 20 | Las páginas de tablas del IOMMU no se devuelven nunca. | `iommu.rs`, `smmu.rs` | INFORMADO |

## 3. El kernel dice una cosa y hace otra (P4)

| # | Qué pasa | Dónde | Certeza |
|---|---|---|---|
| 21 | **Con 8 GiB de RAM no instala sus tablas**, avisa que `mem.claim` no se puede habilitar, y lo habilita. Contesta `user: true` sin que sea cierto. Tope: 4 tramos de 1 GiB. | `paging.rs`, `MAX_PD` / `MAX_LEVEL2` | PROBADO x86, LEÍDO arm |
| 22 | **Un plazo de 10 s se corta a los 4,3 s** y vuelve como vencido. | `irq.rs` (x86), `clamp` a 32 bits | PROBADO x86 |
| 23 | **Un `exec` cortado devuelve los registros iniciales**, no los del corte. | `exec.rs` | PROBADO x86, arm |
| 24 | **Una respuesta que no entra en el buzón deja media ahí** y sale entera por el cable, donde nadie la espera. | `protocol.rs`, `emit` | PROBADO x86 |
| 25 | **Ocho pedidos inválidos agotan los lugares para mapear aparatos** hasta reiniciar. Ocho aparatos válidos, también. | `paging.rs`, `note_mapped` | PROBADO x86, arm |
| 26 | `irq.install` acepta interrupciones que no existen. | `irq.rs` | PROBADO x86, arm |
| 27 | `device` e `interrupt` se recortan a 32 bits sin avisar, y la respuesta repite el número largo. | `protocol.rs` | PROBADO x86 |
| 28 | Un núcleo reclamado no puede ejecutar SSE; el de arranque sí. Es el mismo bug que `CPACR_EL1`. | `smp.rs` (x86) | PROBADO x86 |
| 29 | Un acceso rechazado en `mem.read` informa la dirección inicial, no la que falló. | `protocol.rs`, `mem_read` | LEÍDO |
| 30 | Un trabajo que terminó solo puede informarse como cortado. | `work.rs` | INFORMADO |
| 31 | Un `core.claim` fallido deja el núcleo tomado. | `protocol.rs`, `core_claim` | INFORMADO |
| 32 | Topes que descartan sin decirlo: regiones, núcleos, segmentos PCIe, IO-APIC, IOMMU. | `acpi.rs`, `fdt.rs`, `boot-uefi` | INFORMADO |

## 4. Para antes de bootear en una máquina de verdad

| # | Qué pasa | Dónde | Certeza |
|---|---|---|---|
| 33 | **En EL2 no llega a hablar.** Muchas placas ARM entregan ahí. | `paging.rs`, `vectors.rs` (arm) | PROBADO arm |
| 34 | **Con GICv3 y device tree arranca y queda mudo.** | `irq.rs`, `fdt.rs` (arm) | PROBADO arm |
| 35 | **Sin puerto serie, el blob no corre nunca:** un puerto vacío se lee `0xFF` y parece un byte que cancela. | `uart.rs` (x86), `lib.rs` | LEÍDO |
| 36 | **Los faults fatales no salen por la pantalla**, sólo por el serie. | `main.rs`, `SerialText` | LEÍDO |
| 37 | **Se enciende sólo el primer IOMMU** y se anuncia que ningún aparato llega a memoria. En muchas Intel el primero es el de la placa gráfica. | `acpi.rs`, `read_dmar` | LEÍDO |
| 38 | **El blob busca el disco sólo en el bus 0.** En una PC suele estar detrás de un puente. | `blob/src/main.rs` | LEÍDO |
| 39 | Los datos para arrancar otro núcleo no se bajan de la caché, y el núcleo nuevo los lee con la MMU apagada. | `smp.rs` (arm) | LEÍDO |
| 40 | Todos los aparatos comparten dominio en VT-d, con tablas distintas. | `iommu.rs` | LEÍDO |
| 41 | `cpuid` pierde la mitad alta de RBX. | `main.rs` (x86) | LEÍDO |
| 42 | El device tree ignora `ranges`: en una Raspberry Pi 4 el serie daría en RAM. | `fdt.rs` | LEÍDO |
| 43 | Si la MADT lista los núcleos antes que el distribuidor, se pierde la interfaz del GIC. | `acpi.rs` | LEÍDO |
| 44 | La cacheabilidad se decide por GiB entero. En ARM puede dejar la RAM como dispositivo. | `paging.rs` | LEÍDO |
| 45 | Faltan barreras: antes del SGI que despierta un núcleo, entre `daifclr` y `daifset`, y entre el índice del buzón y el timbre. | `irq.rs` (arm), `client.py` | INFORMADO |
| 46 | Código recién cargado sin sincronizar la caché de instrucciones: handlers y payload del blob. | `irq.rs` (arm), `blob/` | INFORMADO |
| 47 | x2APIC, paginación de 5 niveles, vector espurio y 8259 sin atender. | `irq.rs`, `smp.rs` (x86) | INFORMADO |
| 48 | El transporte reutiliza el buffer de salida sin esperar a la placa. | `client.py` | INFORMADO |

## 5. El portón

| # | Qué pasa | Dónde | Certeza |
|---|---|---|---|
| 49 | **La prueba de `exec` no está vigilada.** Se busca `exec: ok`, y `handler durante exec: ok` también lo contiene. | `check.sh` | LEÍDO |
| 50 | **CI nunca dio verde:** las dos corridas que hay fallaron en el portón (2026-09-15). Reproducido en un Ubuntu 24.04: el QEMU de ahí arma el IOMMU de Intel con tres niveles de tablas, el kernel suponía cuatro, y **todo** DMA se negaba. En ARM pasaba otro tanto: ese QEMU arma un SMMU que sólo traduce en etapa 1, y el kernel exigía la 2. | `iommu.rs`, `smmu.rs` | PROBADO |
| 51 | **La primera falla corta el portón** y tapa las demás: un `grep` de diagnóstico sin resultados lo mata por `pipefail`. | `check.sh` | PROBADO |
| 52 | `irq.install_raw` no lo llama ninguna prueba. | `client.py` | LEÍDO |
| 53 | La prueba de D29 pasa aunque se borre la regla: otro chequeo rechaza el mismo pedido. | `client.py`, `test_supervised` | LEÍDO |
| 54 | Ninguna prueba intenta tocar memoria ajena desde `supervised`. | `client.py` | INFORMADO |
| 55 | `ask()` no compara el id de la respuesta con el del pedido. | `client.py` | LEÍDO |
| 56 | Hay comprobaciones que se saltean sin avisar y el resultado igual dice ok. | `client.py` | INFORMADO |

## 6. Subóptimo

| # | Qué pasa | Dónde | Certeza |
|---|---|---|---|
| 57 | `core.claim` en x86_64 tardó 8,7 y 16,6 s en QEMU, contra menos de 0,1 s en aarch64. Espera en vueltas aunque ya hay reloj. | `smp.rs`, `delay` | PROBADO |
| 58 | `cbor::scan` empieza de cero con cada byte que llega: con un pedido de muchos ítems el costo es cuadrático. | `protocol.rs`, `cbor.rs` | LEÍDO |
| 59 | El blob no suelta nada de lo que reclama ni apaga el disco al terminar. | `blob/src/main.rs` | INFORMADO |
| 60 | Mensajes del kernel en español (regla 6), que el chequeo de idioma no atrapa. | `iommu.rs`, `smmu.rs`, `irq.rs`, `boot-uefi` | LEÍDO en los dos primeros |

## Lo que se probó y no falló

- `listen` sobre un rango que la máquina no informó: contesta `no-mailbox-magic`.
- `user: true` con un tamaño enorme: se rechaza.
- El bit DF prendido desde `supervised`: no se vio daño, aunque el kernel tampoco lo limpia.

## Lo que quedó

**Escrito y sin probar**, porque hace falta una máquina que QEMU no imita o no se armó acá. Es lo
primero para mirar si en hierro de verdad algo no anda:

- varias unidades de VT-d (en ARM se probó con dos SMMU), y la memoria que el firmware reserva para
  un aparato (RMRR). Si el aparato está detrás de un puente, esa reserva no se respeta;
- **salir** del modo x2APIC cuando el firmware deja al procesador ahí (entrar sí se probó), y tablas
  de páginas de cinco niveles;
- un IOMMU que no mira las cachés del CPU, y un SMMU de menos de 44 bits;
- el mantenimiento de cachés y las barreras de ARM: en QEMU no hay cachés que ensuciar;
- un GICv3 cuyo Grupo 0 es del mundo seguro, que es lo común en placas con firmware de ARM: ahí el
  kernel no ofrece cortar a un núcleo que enmascaró, y eso se probó sólo por lectura;
- un ITS sin tablas de dos niveles, o con páginas más chicas que 64 KiB;
- un device tree con buses que ven el mundo corrido, o con varios SMMU (sólo en los tests: QEMU no
  sabe describirlos así).

**Lo que había quedado sin hacer, y se hizo el 2026-12-17:**

| Qué | Cómo quedó |
|---|---|
| Driver de **GICv3** | Entero: núcleos, timbres, plazos y MSI por ITS. Donde se puede, además corta a un núcleo que enmascaró. |
| **Varios SMMU** | Se prenden todos o ninguno, y cada aparato va al suyo con el número que ese le ve. |
| **Núcleos de número 255 para arriba** | Con x2APIC. Probado con el 256 y el 257. |
| **Un handler que no vuelve** | El agente declara `deadline_ms` en `irq.install`. Sin plazo, sigue siendo cosa suya. En x86_64 y en GICv2 no alcanza al que además tapa las interrupciones. |
| **Volver antes de los tres segundos** | El que se engancha corta la línea y se arranca de cero en el acto. |

Haciéndolo aparecieron cuatro cosas que la auditoría no vio: `release` devolvía memoria donde todavía
corría un núcleo; en ARM, sin puerto serie tampoco había núcleos ni plazos; una interrupción que sonó
mientras estaba callada le caía al próximo dueño; y en x86_64 la escritura que se publicaba para hacer
sonar un MSI a mano sólo anda en QEMU: según el manual de Intel, en silicio no sale del núcleo.

**Sin hacer:** en x86_64, un IO-APIC o un MSI que tenga que llegar a un núcleo de número 255 o más (pide
que el IOMMU traduzca también interrupciones). Pasa sólo si el núcleo que **arranca** la máquina es uno
de esos; en ese caso el kernel lo dice y le pregunta al cable en vez de dormir.
