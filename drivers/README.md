# Los drivers de red y el USB (D33, D34)

Son los de [iPXE](https://ipxe.org), **sin modificar**. `ipxe/VERSION` dice de que version.

- `ipxe/`: lo que se trajo, tal cual. Lo trae `vendor.py`.
- `shim/`: lo que los drivers necesitan abajo y aca no es iPXE. Es de este proyecto.
- `build.py`: los compila con `clang` y arma el paquete que va atras del programa.

## Que esta probado

**Nada en una placa de verdad.** Lo que dice la tercera columna se probo contra la que emula
QEMU: conseguir direccion, recibir, mandar, y levantarse de un panico. Los demas compilan y
enlazan, y **nadie los vio andar aca**. En iPXE andan; lo que puede fallar es la capa.

| Driver | Placas | Probado con |
|---|---|---|
| `3c90x` | 22 |  |
| `atl1e` | 2 |  |
| `b44` | 3 |  |
| `bnx2` | 4 |  |
| `bnxt` | 65 |  |
| `eepro100` | 32 | 82559 (en ARM se cuelga: no va) |
| `ena` | 2 |  |
| `etherfabric` | 2 |  |
| `exanic` | 8 |  |
| `forcedeth` | 40 |  |
| `gve` | 1 |  |
| `ice` | 61 |  |
| `icplus` | 1 |  |
| `igbvf_main` | 2 |  |
| `intel` | 186 | 82540EM y 82574L |
| `intelx` | 202 |  |
| `intelxl` | 27 |  |
| `intelxlvf` | 32 |  |
| `intelxvf` | 191 |  |
| `jme` | 2 |  |
| `aqc1xx` | 24 |  |
| `myri10ge` | 1 |  |
| `myson` | 3 |  |
| `natsemi` | 2 |  |
| `phantom` | 1 |  |
| `pnic` | 1 |  |
| `rdc` | 1 |  |
| `realtek` | 30 | RTL8139 |
| `rhine` | 5 |  |
| `sfc_hunt` | 4 |  |
| `sis190` | 5 |  |
| `skge` | 10 |  |
| `sky2` | 39 |  |
| `tg3` | 82 |  |
| `thunderx` | 2 |  |
| `velocity` | 1 |  |
| `virtio-net` | 2 | virtio 1.0 |
| `vmxnet3` | 1 | vmxnet3 |
| `vxge_main` | 1 |  |

### USB

Va todo en un binario, `usb`, que se carga una vez por controlador.

| Qué | Cuáles | Probado con |
|---|---|---|
| Controlador | xHCI (USB 3), EHCI (USB 2) | los dos que emula QEMU |
| Hub | todos | el de QEMU |
| Disco | los que hablan *Bulk-Only* y SCSI, que son casi todos los pendrives | el de QEMU |
| Adaptador de red genérico | CDC-ECM, CDC-NCM, RNDIS | el de QEMU, por uno solo de los tres |
| ASIX | AX88179, AX88178A y los que lo llevan adentro |  |
| Davicom | DM96xx |  |
| Microchip/SMSC | LAN75xx, LAN95xx, LAN78xx |  |

No van: los controladores USB 1 sueltos (UHCI), y compartir la red de un iPhone, que pide una
biblioteca de cifrado entera.

`ADAPTED`, en `build.py`, tiene los dos cambios que se le hacen a iPXE **al compilar**. El
archivo de `ipxe/` queda como vino, y si una versión nueva ya no tiene lo que se cambia, el
paquete no se arma y lo dice.

Las Intel de servidores (82576) se probaron y no consiguen enlace en QEMU. El driver espera
que la placa lo negocie sola despues de resetearse, y la emulada no lo hace. Puede ser eso o
puede ser nuestro: hace falta una de verdad para saberlo.

No van `pcnet32`, `eepro100` en ARM, ni los de placas de los noventa (ne2000, tulip): se
probaron y no anduvieron. Tampoco los de Wi-Fi, que piden otra pila entera.

## Licencia

**Todo lo que hay en esta carpeta es GPL.** Cada archivo dice cual en su encabezado: la
mayoria, version 2 o posterior; algunos, **solo la 2**. Asi que el conjunto es GPL version 2.
El texto esta en `ipxe/COPYING.GPLv2`.

El resto del proyecto es MIT o Apache-2.0. Pero el programa que atiende por red lleva este
paquete adentro y lo llama: **ese archivo, ya armado, se distribuye bajo la GPL version 2** (y de lo nuestro ahi vale
la opcion MIT, que es compatible; la Apache-2.0 no lo es). El kernel
es otro archivo, no lleva nada de aca, y no cambia.
