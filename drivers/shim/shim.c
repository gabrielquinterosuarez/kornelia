/* Lo que un driver de iPXE encuentra abajo, cuando abajo esta Kornelia (D33).
 *
 * Los drivers se compilan **sin tocarlos**, con sus propias cabeceras. Lo que esas
 * cabeceras declaran y nadie de iPXE trae —memoria, DMA, configuracion del bus, tiempo, y
 * a donde van los paquetes— es este archivo.
 *
 * Corre en el nucleo que reclamo el programa de red, y no puede pedirle nada al kernel:
 * todo lo que usa se lo pasan armado en `struct card`.
 *
 * Es GPL porque se enlaza con drivers que lo son. El kernel no lo lleva.
 */
FILE_LICENCE ( GPL2_OR_LATER );

#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <errno.h>
#include <unistd.h>
#include <ipxe/netdevice.h>
#include <ipxe/ethernet.h>
#include <ipxe/if_ether.h>
#include <ipxe/iobuf.h>
#include <ipxe/malloc.h>
#include <ipxe/dma.h>
#include <ipxe/pci.h>
#include <ipxe/nvo.h>
#include <ipxe/retry.h>
#include <ipxe/process.h>
#include <ipxe/timer.h>
#include <ipxe/efi/efi_pci_api.h>
#include <ipxe/settings.h>
#include <ipxe/umalloc.h>
#include <ipxe/version.h>
#include <ipxe/vlan.h>
#include <ipxe/io.h>
#ifdef __aarch64__
#include <ipxe/iort.h>
#endif
#include "shim.h"

typedef unsigned long uintptr_t;

static struct card *card;
static struct pci_device pci;
static struct net_device *netdev;
#ifdef KORNELIA_USB
static void look_around ( void );
#endif

/* ---- Memoria ------------------------------------------------------------
 *
 * Son dos, y la diferencia importa: `shared` es lo unico que la placa alcanza, porque es
 * lo unico que se le declaro al IOMMU. Lo que el driver anota para si va en `private`.
 */

struct piece {
	size_t size;		/* con la cabecera */
	struct piece *next;	/* solo si esta libre */
};
struct arena {
	struct piece *free;
};
static struct arena shared;
static struct arena private;

#define UNIT 64
#define ROUND( n ) ( ( ( n ) + UNIT - 1 ) & ~( ( size_t ) UNIT - 1 ) )

static void arena_open ( struct arena *arena, uint64_t at, uint64_t bytes ) {
	arena->free = ( struct piece * ) ( uintptr_t ) at;
	arena->free->size = ( bytes & ~( ( size_t ) UNIT - 1 ) );
	arena->free->next = NULL;
}

/* Lo que algunos piden "afuera" de su memoria, porque es grande. Aca es el mismo lugar. */
void * urealloc ( void *old, size_t size ) {
	return realloc ( old, size );
}

/* Lo libre va ordenado por direccion, asi al devolver se junta con los de al lado. */
static void give_back ( struct arena *arena, void *at, size_t size ) {
	struct piece *it = at, **link = &arena->free;

	while ( *link && ( *link < it ) )
		link = &(*link)->next;
	it->size = size;
	it->next = *link;
	*link = it;
	if ( it->next && ( ( void * ) it + it->size == it->next ) ) {
		it->size += it->next->size;
		it->next = it->next->next;
	}
	if ( link != &arena->free ) {
		struct piece *before =
			container_of ( link, struct piece, next );
		if ( ( void * ) before + before->size == it ) {
			before->size += it->size;
			before->next = it->next;
		}
	}
}

/* `align` es una potencia de dos. Lo que sobra adelante y atras sigue libre. */
static void * take ( struct arena *arena, size_t size, size_t align ) {
	struct piece **link, *it;

	size = ROUND ( size );
	if ( align < UNIT )
		align = UNIT;
	for ( link = &arena->free ; ( it = *link ) ; link = &it->next ) {
		uintptr_t from = ( uintptr_t ) it;
		uintptr_t at = ( ( from + align - 1 ) & ~( align - 1 ) );
		uintptr_t end = ( from + it->size );
		if ( ( at + size < size ) || ( at + size > end ) )
			continue;
		*link = it->next;
		if ( at > from )
			give_back ( arena, it, at - from );
		if ( end > at + size )
			give_back ( arena, ( void * ) ( at + size ),
				    end - at - size );
		return ( void * ) at;
	}
	return NULL;
}

/* Lo privado recuerda cuanto mide: `free` no lo dice. */
void * malloc ( size_t size ) {
	size_t *it;

	if ( size > ( 1UL << 30 ) )
		return NULL;
	it = take ( &private, size + UNIT, UNIT );
	if ( ! it )
		return NULL;
	*it = ROUND ( size + UNIT );
	return ( ( void * ) it + UNIT );
}
void * zalloc ( size_t size ) {
	void *it = malloc ( size );
	if ( it )
		memset ( it, 0, size );
	return it;
}
void free ( void *it ) {
	if ( it ) {
		size_t *head = ( it - UNIT );
		give_back ( &private, head, *head );
	}
}
void * realloc ( void *old, size_t size ) {
	void *it = ( size ? malloc ( size ) : NULL );
	if ( it && old ) {
		size_t had = ( *( size_t * ) ( old - UNIT ) - UNIT );
		memcpy ( it, old, ( had < size ) ? had : size );
	}
	if ( it || ! size )
		free ( old );
	return it;
}

/* `offset` pide que lo alineado sea un lugar de mas adentro y no el principio. Alinear el
 * principio a mas de lo pedido alcanza, y lo pide un solo driver. */
void * malloc_phys_offset ( size_t size, size_t align, size_t offset ) {
	void *it;
	if ( offset & ( UNIT - 1 ) & ( align - 1 ) )
		return NULL;
	it = take ( &shared, size + ( offset ? align : 0 ), align );
	return it;
}
void * malloc_phys ( size_t size, size_t align ) {
	return take ( &shared, size, align );
}
void free_phys ( void *it, size_t size ) {
	if ( it )
		give_back ( &shared, it, ROUND ( size ) );
}

/* Las que el compilador llama sin que nadie las escriba. iPXE usa las suyas, en linea, y
 * con estos nombres no hay ninguna. */
__attribute__ (( used )) void * plain_copy ( void *to, const void *from, size_t n )
	__asm__ ( "memcpy" );
void * plain_copy ( void *to, const void *from, size_t n ) {
	size_t i;
	for ( i = 0 ; i < n ; i++ )
		( ( volatile uint8_t * ) to )[i] = ( ( const uint8_t * ) from )[i];
	return to;
}
__attribute__ (( used )) void * plain_fill ( void *to, int value, size_t n )
	__asm__ ( "memset" );
void * plain_fill ( void *to, int value, size_t n ) {
	size_t i;
	for ( i = 0 ; i < n ; i++ )
		( ( volatile uint8_t * ) to )[i] = value;
	return to;
}

/* ---- DMA -----------------------------------------------------------------
 *
 * La placa ve las mismas direcciones que el programa: el IOMMU se programa asi. */

int dma_map ( struct dma_device *dma, struct dma_mapping *map,
	      void *addr __unused, size_t len __unused, int flags __unused ) {
	map->offset = 0;
	map->dma = dma;
	return 0;
}
void dma_unmap ( struct dma_mapping *map, size_t len __unused ) {
	map->dma = NULL;
}
void * dma_alloc ( struct dma_device *dma, struct dma_mapping *map,
		   size_t len, size_t align ) {
	void *it = malloc_phys ( len, align );
	if ( it )
		dma_map ( dma, map, it, len, DMA_BI );
	return it;
}
void dma_free ( struct dma_mapping *map, void *addr, size_t len ) {
	free_phys ( addr, len );
	dma_unmap ( map, len );
}
void * dma_umalloc ( struct dma_device *dma, struct dma_mapping *map,
		     size_t len, size_t align ) {
	return dma_alloc ( dma, map, len, align );
}
void dma_ufree ( struct dma_mapping *map, void *addr, size_t len ) {
	dma_free ( map, addr, len );
}
void dma_set_mask ( struct dma_device *dma, physaddr_t mask ) {
	dma->mask = mask;
}

/* ---- Tiempo -------------------------------------------------------------- */

static uint64_t ticks ( void ) {
#ifdef __x86_64__
	uint32_t low, high;
	__asm__ __volatile__ ( "lfence\n\trdtsc" : "=a" ( low ), "=d" ( high ) );
	return ( ( ( uint64_t ) high << 32 ) | low );
#else
	uint64_t t;
	__asm__ __volatile__ ( "isb\n\tmrs %0, cntpct_el0" : "=r" ( t ) );
	return t;
#endif
}
void udelay ( unsigned long usecs ) {
	uint64_t from = ticks();
	uint64_t wait = ( ( card->hz / 1000000 + 1 ) * usecs );
	while ( ( ticks() - from ) < wait ) {}
}
void mdelay ( unsigned long msecs ) {
	while ( msecs-- )
		udelay ( 1000 );
}
unsigned long currticks ( void ) {
	return ( ticks() / ( card->hz / TICKS_PER_SEC ) );
}

/* Los avisos que un driver se deja para despues. */
static LIST_HEAD ( timers );

void start_timer_fixed ( struct retry_timer *timer, unsigned long timeout ) {
	if ( ! timer->running ) {
		ref_get ( timer->refcnt );
		list_add ( &timer->list, &timers );
	}
	timer->start = currticks();
	timer->timeout = timeout;
	timer->running = 1;
}
void stop_timer ( struct retry_timer *timer ) {
	if ( timer->running ) {
		list_del ( &timer->list );
		timer->running = 0;
		ref_put ( timer->refcnt );
	}
}

/* Y las tareas que quieren correr en cada vuelta. */
static LIST_HEAD ( processes );

void process_add ( struct process *process ) {
	if ( ! process_running ( process ) ) {
		ref_get ( process->refcnt );
		list_add_tail ( &process->list, &processes );
	}
}
void process_del ( struct process *process ) {
	if ( process_running ( process ) ) {
		list_del ( &process->list );
		INIT_LIST_HEAD ( &process->list );
		ref_put ( process->refcnt );
	}
}

static void run_timers ( void ) {
	struct retry_timer *timer, *next;
	struct process *process =
		list_first_entry ( &processes, struct process, list );

	/* Una por vuelta, y la que quiere seguir vuelve al final. Mientras corre se la retiene:
	 * puede ser ella misma la que termine con lo suyo. */
	if ( process ) {
		struct refcnt *refcnt = process->refcnt;
		ref_get ( refcnt );
		process_del ( process );
		if ( process->desc->reschedule )
			process_add ( process );
		process->desc->step ( ( ( void * ) process ) -
				      process->desc->offset );
		ref_put ( refcnt );
	}
	list_for_each_entry_safe ( timer, next, &timers, list ) {
		if ( ( currticks() - timer->start ) >= timer->timeout ) {
			struct refcnt *refcnt = timer->refcnt;
			ref_get ( refcnt );
			stop_timer ( timer );
			timer->expired ( timer, 0 );
			ref_put ( refcnt );
			/* El aviso pudo cambiar la lista. */
			return;
		}
	}
}

/* ---- El bus -------------------------------------------------------------- */

int efipci_read ( struct pci_device *it __unused, unsigned long location,
		  void *value ) {
	uintptr_t at = ( card->config + EFIPCI_OFFSET ( location ) );
	switch ( EFIPCI_WIDTH ( location ) ) {
	case EFIPCI_WIDTH_BYTE:
		*( uint8_t * ) value = *( volatile uint8_t * ) at;
		return 0;
	case EFIPCI_WIDTH_WORD:
		*( uint16_t * ) value = *( volatile uint16_t * ) at;
		return 0;
	default:
		*( uint32_t * ) value = *( volatile uint32_t * ) at;
		return 0;
	}
}
int efipci_write ( struct pci_device *it __unused, unsigned long location,
		   unsigned long value ) {
	uintptr_t at = ( card->config + EFIPCI_OFFSET ( location ) );
	switch ( EFIPCI_WIDTH ( location ) ) {
	case EFIPCI_WIDTH_BYTE:
		*( volatile uint8_t * ) at = value;
		return 0;
	case EFIPCI_WIDTH_WORD:
		*( volatile uint16_t * ) at = value;
		return 0;
	default:
		*( volatile uint32_t * ) at = value;
		return 0;
	}
}
void * pci_ioremap ( struct pci_device *it __unused, unsigned long bus_addr,
		     size_t len __unused ) {
	return ( bus_addr ? ( void * ) bus_addr : NULL );
}

static unsigned long bar ( unsigned int reg ) {
	uint32_t low, high;

	pci_read_config_dword ( &pci, reg, &low );
	if ( ( low & ( PCI_BASE_ADDRESS_SPACE_IO |
		       PCI_BASE_ADDRESS_MEM_TYPE_MASK ) ) ==
	     PCI_BASE_ADDRESS_MEM_TYPE_64 ) {
		pci_read_config_dword ( &pci, reg + 4, &high );
		return ( ( ( uint64_t ) high << 32 ) | low );
	}
	return low;
}
unsigned long pci_bar_start ( struct pci_device *it __unused,
			      unsigned int reg ) {
	unsigned long value = bar ( reg );
	return ( value & ( ( value & PCI_BASE_ADDRESS_SPACE_IO ) ?
			   ~PCI_BASE_ADDRESS_IO_MASK :
			   ~PCI_BASE_ADDRESS_MEM_MASK ) );
}
/* Ya lo midio quien reclamo la ventana. Medirlo de nuevo seria apagarla un momento. */
unsigned long pci_bar_size ( struct pci_device *it __unused,
			     unsigned int reg ) {
	return card->bar_bytes[ ( reg - PCI_BASE_ADDRESS_0 ) / 4 ];
}
int pci_bar_is_io ( struct pci_device *it __unused, unsigned int reg ) {
	return ( bar ( reg ) & PCI_BASE_ADDRESS_SPACE_IO );
}
/* Mover una ventana seria llevarla afuera de lo que se reclamo. */
void pci_bar_set ( struct pci_device *it __unused, unsigned int reg __unused,
		   unsigned long start __unused ) {}
/* El driver no ve otras placas: solo la suya. */
int pci_find_next ( struct pci_device *it __unused,
		    uint32_t *busdevfn __unused ) { return -ENODEV; }
#ifdef __aarch64__
int iort_map_pci ( struct pci_device *it __unused,
		   struct iort_mapping *map __unused ) { return -ENOTSUP; }
#endif
void adjust_pci_device ( struct pci_device *it ) {
	uint16_t command;
	uint8_t latency;

	pci_read_config_word ( it, PCI_COMMAND, &command );
	pci_write_config_word ( it, PCI_COMMAND,
				( command | PCI_COMMAND_MASTER |
				  PCI_COMMAND_MEM | PCI_COMMAND_IO ) );
	pci_read_config_byte ( it, PCI_LATENCY_TIMER, &latency );
	if ( latency < 32 )
		pci_write_config_byte ( it, PCI_LATENCY_TIMER, 32 );
}

#ifdef __x86_64__
/* Hay placas que se manejan por puertos y otras por memoria, y drivers que sirven para las
 * dos. Un puerto es un numero de 16 bits, y ahi abajo no hay ninguna ventana. */
#undef ioread8
#undef ioread16
#undef ioread32
#undef iowrite8
#undef iowrite16
#undef iowrite32
#define EITHER( bits, letter )						\
uint ## bits ## _t ioread ## bits ( volatile uint ## bits ## _t *at ) {	\
	uint ## bits ## _t value;					\
	if ( ( uintptr_t ) at > 0xffff )				\
		return *at;						\
	__asm__ __volatile__ ( "in" #letter " %w1, %0" : "=a" ( value ) \
			       : "Nd" ( ( uint16_t ) ( uintptr_t ) at ) ); \
	return value;							\
}									\
void iowrite ## bits ( uint ## bits ## _t value,			\
		       volatile uint ## bits ## _t *at ) {		\
	if ( ( uintptr_t ) at > 0xffff ) {				\
		*at = value;						\
		return;							\
	}								\
	__asm__ __volatile__ ( "out" #letter " %0, %w1" : : "a" ( value ), \
			       "Nd" ( ( uint16_t ) ( uintptr_t ) at ) ); \
}
EITHER ( 8, b )
EITHER ( 16, w )
EITHER ( 32, l )
#endif

/* ---- La placa, como la ve iPXE ------------------------------------------- */

struct errortab;
int errno;
static int null_open ( struct net_device *it __unused ) { return -ENODEV; }
static void null_close ( struct net_device *it __unused ) {}
static int null_transmit ( struct net_device *it __unused,
			   struct io_buffer *iobuf __unused ) {
	return -ENODEV;
}
static void null_poll ( struct net_device *it __unused ) {}
struct net_device_operations null_netdev_operations = {
	.open = null_open,
	.close = null_close,
	.transmit = null_transmit,
	.poll = null_poll,
};
uint8_t eth_broadcast[MAX_LL_ADDR_LEN] =
	{ 0xff, 0xff, 0xff, 0xff, 0xff, 0xff };

#ifdef KORNELIA_USB
static void forget_netdev ( struct refcnt *refcnt );
#endif

struct net_device * alloc_etherdev ( size_t priv_size ) {
	size_t head = ( ( sizeof ( struct net_device ) + 63 ) & ~63UL );
	struct net_device *it = zalloc ( head + priv_size );

	if ( it ) {
		INIT_LIST_HEAD ( &it->tx_queue );
		INIT_LIST_HEAD ( &it->tx_deferred );
		INIT_LIST_HEAD ( &it->rx_queue );
		it->ll_broadcast = eth_broadcast;
		it->max_pkt_len = ETH_FRAME_LEN;
		it->mtu = ETH_MAX_MTU;
		it->link_rc = -EINPROGRESS;
		it->priv = ( ( void * ) it + head );
#ifdef KORNELIA_USB
		ref_init ( &it->refcnt, forget_netdev );
#endif
	}
	return it;
}
#ifndef KORNELIA_USB
/* Nada se devuelve de a uno: al volver a empezar se arma todo de cero. */
void ref_decrement ( struct refcnt *refcnt __unused ) {}
void ref_increment ( struct refcnt *refcnt __unused ) {}

int register_netdev ( struct net_device *it ) {
	memcpy ( it->ll_addr, it->hw_addr, ETH_ALEN );
	netdev = it;
	return 0;
}
void unregister_netdev ( struct net_device *it __unused ) {
	netdev = NULL;
}
#endif


void netdev_link_err ( struct net_device *it, int rc ) { it->link_rc = rc; }
void netdev_link_down ( struct net_device *it ) { it->link_rc = -ENOTCONN; }

void netdev_tx_err ( struct net_device *it __unused, struct io_buffer *iobuf,
		     int rc __unused ) {
	free_iob ( iobuf );
}
void netdev_tx_complete_err ( struct net_device *it __unused,
			      struct io_buffer *iobuf, int rc __unused ) {
	list_del ( &iobuf->list );
	free_iob ( iobuf );
}
void netdev_tx_complete_next_err ( struct net_device *it, int rc ) {
	struct io_buffer *iobuf =
		list_first_entry ( &it->tx_queue, struct io_buffer, list );
	if ( iobuf )
		netdev_tx_complete_err ( it, iobuf, rc );
}
/* La placa no tiene lugar ahora. Lo resuelve `kornelia_send`, que es quien llamo. */
static int deferred;
void netdev_tx_defer ( struct net_device *it __unused,
		       struct io_buffer *iobuf __unused ) {
	deferred = 1;
}
void netdev_rx ( struct net_device *it, struct io_buffer *iobuf ) {
	list_add_tail ( &iobuf->list, &it->rx_queue );
}
void netdev_rx_err ( struct net_device *it __unused, struct io_buffer *iobuf,
		     int rc __unused ) {
	if ( iobuf ) {
		free_rx_iob ( iobuf );
		card->dropped++;
	}
}

/* Una red virtual adentro de la real. No se usa ninguna: es como un paquete ajeno. */
void vlan_netdev_rx ( struct net_device *it, unsigned int tag,
		      struct io_buffer *iobuf ) {
	if ( tag )
		netdev_rx_err ( it, iobuf, -ENODEV );
	else
		netdev_rx ( it, iobuf );
}
void vlan_netdev_rx_err ( struct net_device *it, unsigned int tag __unused,
			  struct io_buffer *iobuf, int rc ) {
	netdev_rx_err ( it, iobuf, rc );
}

/* Las direcciones inventadas solo tienen que ser distintas entre si. */
long int random ( void ) {
	static uint64_t state;
	state = ( ( state ^ ticks() ) * 0x5851f42d4c957f2dULL + 1 );
	return ( ( state >> 33 ) & 0x7fffffff );
}
void eth_random_addr ( void *it ) {
	uint8_t *addr = it;
	unsigned int i;
	for ( i = 0 ; i < ETH_ALEN ; i++ )
		addr[i] = random();
	addr[0] = ( ( addr[0] & ~1 ) | 2 );
}

/* Lo que iPXE ofrece y aca no hay para quien: opciones guardadas en la placa, texto. */
void nvo_init ( struct nvo_block *it __unused, struct nvs_device *nvs __unused,
		size_t address __unused, size_t len __unused,
		int ( * resize ) ( struct nvo_block *, size_t ) __unused,
		struct refcnt *refcnt __unused ) {}
int register_nvo ( struct nvo_block *it __unused,
		   struct settings *parent __unused ) { return 0; }
void unregister_nvo ( struct nvo_block *it __unused ) {}
int register_settings ( struct settings *it __unused,
			struct settings *parent __unused,
			const char *name __unused ) { return 0; }
void unregister_settings ( struct settings *it __unused ) {}
int setting_cmp ( const struct setting *a, const struct setting *b ) {
	return ( a != b );
}
const struct setting mac_setting;
const int product_major_version = 1;
const int product_minor_version = 0;
const char product_version[] = "1";
const char product_name[] = "Kornelia";
const char product_short_name[] = "Kornelia";
const char * eth_ntoa ( const void *it __unused ) { return ""; }
int putchar ( int it ) { return it; }
int __attribute__ (( used )) printf ( const char *fmt __unused, ... ) { return 0; }
int snprintf ( char *buf, size_t size, const char *fmt __unused, ... ) {
	if ( size )
		buf[0] = '\0';
	return 0;
}

/* ---- Lo que ve el programa ------------------------------------------------ */

/* Lee que aparato es, y deja armado lo que un driver espera encontrar. */
static void meet ( struct card *it ) {
	unsigned int reg;

	card = it;
	arena_open ( &shared, it->shared, it->shared_bytes );
	arena_open ( &private, it->private, it->private_bytes );
	pci_read_config_word ( &pci, PCI_VENDOR_ID, &pci.vendor );
	pci_read_config_word ( &pci, PCI_DEVICE_ID, &pci.device );
	pci_read_config_dword ( &pci, PCI_REVISION, &pci.class );
	pci.class >>= 8;
	pci_read_config_byte ( &pci, PCI_HEADER_TYPE, &pci.hdrtype );
	pci.busdevfn = it->busdevfn;
	pci.dma.mask = ~( ( physaddr_t ) 0 );
	pci.dev.name[0] = 'n';
	for ( reg = PCI_BASE_ADDRESS_0 ; reg <= PCI_BASE_ADDRESS_5 ; reg += 4 ) {
		unsigned long value = bar ( reg );
		if ( value & PCI_BASE_ADDRESS_SPACE_IO ) {
			if ( ! pci.ioaddr )
				pci.ioaddr = pci_bar_start ( &pci, reg );
		} else {
			if ( ! pci.membase )
				pci.membase = pci_bar_start ( &pci, reg );
			if ( value & PCI_BASE_ADDRESS_MEM_TYPE_64 )
				reg += 4;
		}
	}
}

#ifndef KORNELIA_USB

int kornelia_start ( struct card *it ) {
	struct pci_driver *driver;
	unsigned int i;
	int rc = -ENODEV;

	meet ( it );
	for_each_table_entry ( driver, PCI_DRIVERS ) {
		for ( i = 0 ; i < driver->id_count ; i++ ) {
			struct pci_device_id *id = &driver->ids[i];
			if ( ( id->vendor != pci.vendor ) ||
			     ( id->device != pci.device ) )
				continue;
			pci.driver = driver;
			pci.id = id;
			if ( ( rc = driver->probe ( &pci ) ) != 0 )
				continue;
			if ( ! netdev )
				return -ENODEV;
			if ( ( rc = netdev->op->open ( netdev ) ) != 0 )
				return rc;
			memcpy ( it->mac, netdev->ll_addr, ETH_ALEN );
			return 0;
		}
	}
	return rc;
}

#endif

/* Cuanto mide lo que llego, o cero. */
size_t kornelia_receive ( void *out, size_t room ) {
	struct io_buffer *iobuf;
	size_t len;

	run_timers();
#ifdef KORNELIA_USB
	/* Lo enchufado cambia solo: el adaptador puede no estar, o haberse ido recien. */
	look_around();
	if ( ! netdev )
		return 0;
#endif
	if ( list_empty ( &netdev->rx_queue ) )
		netdev->op->poll ( netdev );
	iobuf = list_first_entry ( &netdev->rx_queue, struct io_buffer, list );
	if ( ! iobuf )
		return 0;
	list_del ( &iobuf->list );
	len = iob_len ( iobuf );
	if ( len <= room ) {
		memcpy ( out, iobuf->data, len );
	} else {
		card->dropped++;
		len = 0;
	}
	free_rx_iob ( iobuf );
	return len;
}

int kornelia_send ( const void *packet, size_t len ) {
	/* Lugar de sobra atras: hay drivers que rellenan los cortos ahi mismo. */
	struct io_buffer *iobuf = alloc_iob ( ( len < 64 ) ? 128 : ( len + 64 ) );
	uint64_t from;
	int rc;

	if ( ! iobuf )
		return -ENOMEM;
	if ( ! netdev ) {
		free_iob ( iobuf );
		return -ENODEV;
	}
	memcpy ( iob_put ( iobuf, len ), packet, len );
	dma_map ( netdev->dma, &iobuf->map, iobuf->data, len, DMA_TX );
	/* Si no hay lugar se insiste un momento, dejando que la placa termine con los que
	 * tiene. Perderlo enseguida saldria mucho mas caro: el otro lado lo tiene que notar. */
	from = ticks();
	while ( 1 ) {
		list_add_tail ( &iobuf->list, &netdev->tx_queue );
		deferred = 0;
		rc = netdev->op->transmit ( netdev, iobuf );
		if ( ( rc == 0 ) && ( ! deferred ) )
			return 0;
		list_del ( &iobuf->list );
		if ( ( rc != 0 ) && ( rc != -ENOBUFS ) )
			break;
		rc = -ENOBUFS;
		if ( ( ticks() - from ) > ( card->hz / 500 ) )
			break;
		netdev->op->poll ( netdev );
	}
	free_iob ( iobuf );
	return rc;
}

int kornelia_has_link ( void ) {
	return ( netdev && ( netdev->link_rc == 0 ) );
}

#ifndef KORNELIA_USB
void kornelia_stop ( void ) {
	netdev->op->close ( netdev );
	pci.driver->remove ( &pci );
}
#endif
