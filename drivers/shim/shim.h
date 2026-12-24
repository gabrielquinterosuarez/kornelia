#ifndef KORNELIA_SHIM_H
#define KORNELIA_SHIM_H
/* El acuerdo entre un driver y quien lo carga. Del otro lado: `payload/src/driver.rs`.
 *
 * Un driver **no pide nada**: todo lo que puede tocar viene aca. Es lo que permite que un
 * dia corra sin privilegio, alcanzando solo esto. */

struct card {
	/* Su pagina de configuracion del bus. */
	uint64_t config;
	/* Memoria que la placa alcanza, y memoria que no. */
	uint64_t shared;
	uint64_t shared_bytes;
	uint64_t private;
	uint64_t private_bytes;
	/* A que ritmo sube el contador de la maquina. */
	uint64_t hz;
	/* Cuanto mide cada una de sus ventanas. */
	uint64_t bar_bytes[6];
	uint32_t busdevfn;
	/* Lo que contesta. */
	uint32_t dropped;
	uint8_t mac[6];
	uint8_t reserved[2];
};
#endif
