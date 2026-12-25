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

/* Un pedido a un disco USB. Hay uno por vez, y se contesta solo mientras se siga llamando a
 * `kornelia_receive`. */
struct disk_job {
	/* Que disco. Cada uno que se enchufa recibe un numero nuevo: el de uno que se saco no
	 * vuelve a valer, aunque sea el mismo. */
	uint32_t disk;
	uint32_t what;
	uint64_t block;
	uint32_t count;
	/* Cuanto mide `at`. En READ y WRITE son `count` bloques justos. */
	uint32_t bytes;
	void *at;
	/* Lo que contesta. `done` se escribe al final. */
	int32_t rc;
	uint32_t done;
	uint64_t blocks;
	uint32_t block_bytes;
	uint32_t reserved;
};
#define DISK_SIZE 0
#define DISK_READ 1
#define DISK_WRITE 2
#define DISK_FLUSH 3
#endif
