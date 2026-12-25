/* El USB de iPXE, entero en un solo binario (D34): el controlador, los hubs, los discos y
 * los adaptadores de red.
 *
 * Va todo junto porque cuelga todo del mismo controlador, y a un controlador lo maneja uno
 * solo. Hay una copia de este binario por cada controlador que tenga la maquina, con su
 * propia memoria, y ninguna sabe de las otras.
 *
 * Lo que lo distingue de una placa es que **lo enchufado cambia**: un disco o un adaptador
 * aparecen y se van en cualquier momento. Por eso aca si se devuelve la memoria de a una.
 */
#define KORNELIA_USB 1
#include "shim.c"

#include <ipxe/usb.h>
#include <ipxe/interface.h>
#include <ipxe/blockdev.h>
#include <ipxe/scsi.h>
#include <ipxe/xfer.h>
#include <ipxe/fdt.h>
#include <ipxe/acpimac.h>
#include <ipxe/smbios.h>
#include <ipxe/efi/efi_path.h>
#include "drivers/usb/usbblk.h"

extern struct usb_driver usbblk_driver;

/* ---- Los adaptadores de red ----------------------------------------------- */

/* Los que hay enchufados. Se usa uno: el primero que se dejo abrir. */
static LIST_HEAD ( adapters );

static void flush_netdev ( struct net_device *it ) {
	struct io_buffer *iobuf, *next;

	list_for_each_entry_safe ( iobuf, next, &it->tx_queue, list ) {
		list_del ( &iobuf->list );
		free_iob ( iobuf );
	}
	list_for_each_entry_safe ( iobuf, next, &it->rx_queue, list ) {
		list_del ( &iobuf->list );
		free_rx_iob ( iobuf );
	}
}
static void forget_netdev ( struct refcnt *refcnt ) {
	struct net_device *it =
		container_of ( refcnt, struct net_device, refcnt );

	flush_netdev ( it );
	free ( it );
}
int register_netdev ( struct net_device *it ) {
	memcpy ( it->ll_addr, it->hw_addr, ETH_ALEN );
	netdev_get ( it );
	list_add_tail ( &it->list, &adapters );
	return 0;
}
static void close_netdev ( struct net_device *it ) {
	if ( it->state & NETDEV_OPEN ) {
		it->state &= ~NETDEV_OPEN;
		it->op->close ( it );
		flush_netdev ( it );
	}
	if ( it == netdev ) {
		netdev = NULL;
		memset ( card->mac, 0, ETH_ALEN );
	}
}
void unregister_netdev ( struct net_device *it ) {
	close_netdev ( it );
	list_del ( &it->list );
	netdev_put ( it );
}

static void look_for_adapter ( void ) {
	struct net_device *it;

	if ( netdev )
		return;
	list_for_each_entry ( it, &adapters, list ) {
		/* Al que no se dejo no se le insiste: hay que volver a enchufarlo. */
		if ( it->state )
			continue;
		it->state = NETDEV_OPEN;
		if ( it->op->open ( it ) != 0 ) {
			it->state = NETDEV_RX_FROZEN;
			continue;
		}
		netdev = it;
		memcpy ( card->mac, it->ll_addr, ETH_ALEN );
		return;
	}
}

/* ---- Los discos ----------------------------------------------------------- */

#define DISKS 8
/* Cada cuanto se vuelve a probar con uno que no estaba listo. */
#define DISK_AGAIN ( 2 * TICKS_PER_SEC )
/* Cuanto se espera un pedido. Un pendrive cansado puede tardar segundos en escribir. */
#define DISK_PATIENCE ( 20 * TICKS_PER_SEC )

struct disk {
	/* El de iPXE. `NULL` si este lugar esta libre. */
	struct usbblk_device *usb;
	/* Con que numero lo conoce el programa. Cero hasta que esta listo. */
	uint32_t id;
	/* Si el disco de iPXE esta tomado, y desde cuando no. */
	int open;
	unsigned long closed_at;
	/* Por donde se le pide. */
	struct interface control;
	/* Si en esta vuelta se lo vio enchufado. */
	int seen;
};
static struct disk disks[DISKS];
static uint32_t disk_count;

/* El pedido en curso. */
static struct disk_job *job;
static struct disk *job_disk;
static unsigned long job_from;

static void job_end ( int rc ) {
	struct disk_job *it = job;

	if ( ! it )
		return;
	job = NULL;
	job_disk = NULL;
	it->rc = rc;
	__asm__ __volatile__ ( "" : : : "memory" );
	it->done = 1;
}

/* Lo que contesta el pedido. */
struct answers { struct interface data; };
static struct answers answers;
static void answer_capacity ( struct answers *it __unused,
			      struct block_device_capacity *capacity ) {
	if ( job ) {
		job->blocks = capacity->blocks;
		job->block_bytes = capacity->blksize;
	}
}
static void answer_close ( struct answers *it, int rc ) {
	intf_restart ( &it->data, rc );
	job_end ( rc );
}
static struct interface_operation answer_operations[] = {
	INTF_OP ( block_capacity, struct answers *, answer_capacity ),
	INTF_OP ( intf_close, struct answers *, answer_close ),
};
static struct interface_descriptor answer_desc =
	INTF_DESC ( struct answers, data, answer_operations );

/* El disco dejo de estar: lo sacaron, o nunca estuvo listo. */
static void disk_close ( struct disk *it, int rc ) {
	intf_restart ( &it->control, rc );
	it->open = 0;
	it->id = 0;
	it->closed_at = currticks();
	if ( job_disk == it ) {
		intf_restart ( &answers.data, rc );
		job_end ( rc ? rc : -ENODEV );
	}
}
static struct interface_operation disk_operations[] = {
	INTF_OP ( intf_close, struct disk *, disk_close ),
};
static struct interface_descriptor disk_desc =
	INTF_DESC ( struct disk, control, disk_operations );

static void disk_seen ( struct usbblk_device *usb ) {
	static struct scsi_lun first_lun;
	struct disk *it, *room = NULL;

	for ( it = disks ; it < &disks[DISKS] ; it++ ) {
		if ( it->usb == usb )
			break;
		if ( ! it->usb && ! room )
			room = it;
	}
	if ( it == &disks[DISKS] ) {
		if ( ! room )
			return;
		it = room;
		it->usb = usb;
		it->id = 0;
		it->open = 0;
		it->closed_at = ( currticks() - DISK_AGAIN );
		intf_init ( &it->control, &disk_desc, NULL );
	}
	it->seen = 1;
	if ( ( ! it->open ) &&
	     ( ( currticks() - it->closed_at ) >= DISK_AGAIN ) ) {
		it->closed_at = currticks();
		if ( scsi_open ( &it->control, &usb->scsi, &first_lun ) == 0 )
			it->open = 1;
	}
	/* La ventana se abre cuando el disco dice que esta listo. */
	if ( it->open && ! it->id && xfer_window ( &it->control ) )
		it->id = ++disk_count;
}

static void look_for_disks ( void ) {
	struct usb_bus *bus;
	struct usb_device *usb;
	struct usb_function *func;
	struct disk *it;

	for ( it = disks ; it < &disks[DISKS] ; it++ )
		it->seen = 0;
	for_each_usb_bus ( bus ) {
		list_for_each_entry ( usb, &bus->devices, list ) {
			list_for_each_entry ( func, &usb->functions, list ) {
				if ( func->driver == &usbblk_driver )
					disk_seen ( usb_func_get_drvdata (
								     func ) );
			}
		}
	}
	for ( it = disks ; it < &disks[DISKS] ; it++ ) {
		if ( it->usb && ! it->seen ) {
			if ( it->open )
				disk_close ( it, -ENODEV );
			it->usb = NULL;
		}
	}
}

/* El numero del disco que esta en ese lugar, o cero. */
uint32_t kornelia_disk ( uint32_t which ) {
	return ( ( which < DISKS ) ? disks[which].id : 0 );
}

/* Abandona el pedido en curso, si hay. Despues de esto nadie toca su memoria. */
static void abandon_job ( void ) {
	if ( job ) {
		intf_restart ( &answers.data, -ETIMEDOUT );
		job_end ( -ETIMEDOUT );
	}
}

/* Cero si el pedido quedo en camino. Si no, no se va a contestar. */
int kornelia_disk_do ( struct disk_job *it ) {
	struct scsi_cmd command;
	struct disk *disk;
	int rc;

	if ( job )
		return -EBUSY;
	for ( disk = disks ; disk < &disks[DISKS] ; disk++ ) {
		if ( it->disk && ( disk->id == it->disk ) )
			break;
	}
	if ( disk == &disks[DISKS] )
		return -ENODEV;
	if ( ! xfer_window ( &disk->control ) )
		return -EBUSY;
	it->done = 0;
	it->rc = 0;
	job = it;
	job_disk = disk;
	job_from = currticks();
	switch ( it->what ) {
	case DISK_SIZE:
		rc = block_read_capacity ( &disk->control, &answers.data );
		break;
	case DISK_READ:
		rc = block_read ( &disk->control, &answers.data, it->block,
				  it->count, it->at, it->bytes );
		break;
	case DISK_WRITE:
		rc = block_write ( &disk->control, &answers.data, it->block,
				   it->count, it->at, it->bytes );
		break;
	case DISK_FLUSH:
		/* Que lo que el disco tenga en su memoria pase a donde no se borra. iPXE no
		 * lo usa, asi que se arma aca (SYNCHRONIZE CACHE). */
		memset ( &command, 0, sizeof ( command ) );
		xferbuf_void_init ( &command.data_in );
		xferbuf_void_init ( &command.data_out );
		command.cdb.bytes[0] = 0x35;
		rc = scsi_command ( &disk->control, &answers.data, &command );
		if ( rc > 0 )
			rc = 0;
		break;
	default:
		rc = -EINVAL;
	}
	if ( rc != 0 ) {
		/* Pudo haberse contestado ya, con el mismo error. */
		job = NULL;
		job_disk = NULL;
	}
	return rc;
}

/* Hay adaptadores soldados a una placa que no saben su direccion, y la buscan en lo que dejo
 * el firmware. Aca eso no se alcanza: se inventan una, como harian si no estuviera. */
struct fdt sysfdt;
int fdt_alias ( struct fdt *fdt __unused, const char *name __unused,
		unsigned int *offset __unused ) { return -ENOENT; }
int fdt_mac ( struct fdt *fdt __unused, unsigned int offset __unused,
	      struct net_device *it __unused ) { return -ENOENT; }
int acpi_mac ( uint8_t *hw_addr __unused ) { return -ENOENT; }
const struct smbios_header * smbios_structure ( unsigned int type __unused,
						unsigned int instance __unused ) {
	return NULL;
}
const char * smbios_string ( const struct smbios_header *header __unused,
			     unsigned int index __unused ) { return NULL; }
/* Y como nombrar un disco al estilo del firmware, que ya no esta. */
EFI_DEVICE_PATH_PROTOCOL * efi_describe ( struct interface *it __unused ) {
	return NULL;
}
EFI_DEVICE_PATH_PROTOCOL * efi_usb_path ( struct usb_function *it __unused ) {
	return NULL;
}

/* ---- Lo que ve el programa ------------------------------------------------ */

static void look_around ( void ) {
	look_for_adapter();
	look_for_disks();
	if ( job && ( ( currticks() - job_from ) > DISK_PATIENCE ) )
		abandon_job();
}

int kornelia_start ( struct card *it ) {
	struct pci_driver *driver;
	struct process *process;
	unsigned int i;
	int rc = -ENODEV;

	meet ( it );
	intf_init ( &answers.data, &answer_desc, NULL );
	for_each_table_entry ( process, PERMANENT_PROCESSES ) {
		INIT_LIST_HEAD ( &process->list );
		process_add ( process );
	}
	/* A un controlador se lo maneja por lo que hace, no por quien lo hizo. Las fichas con
	 * nombre van primero: son las que necesitan algun cuidado. */
	for_each_table_entry ( driver, PCI_DRIVERS ) {
		if ( ( pci.class ^ driver->class.class ) & driver->class.mask )
			continue;
		for ( i = 0 ; i < driver->id_count ; i++ ) {
			struct pci_device_id *id = &driver->ids[i];
			if ( ( id->vendor != PCI_ANY_ID ) &&
			     ( id->vendor != pci.vendor ) )
				continue;
			if ( ( id->device != PCI_ANY_ID ) &&
			     ( id->device != pci.device ) )
				continue;
			pci.driver = driver;
			pci.id = id;
			if ( ( rc = driver->probe ( &pci ) ) == 0 )
				return 0;
		}
	}
	return rc;
}

void kornelia_stop ( void ) {
	abandon_job();
	pci.driver->remove ( &pci );
}
