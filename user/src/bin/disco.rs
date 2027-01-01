//! Driver de disco virtio-blk (virtio-mmio versão 2), um pedido por vez.
#![no_std]
#![no_main]

use core::sync::atomic::{fence, Ordering};
use cplx_user::{abi::*, *};

cplx_user::entry!(main);

// Registradores do virtio-mmio.
const MAGIC: usize = 0x00;
const VERSION: usize = 0x04;
const DEVICE_ID: usize = 0x08;
const DEVICE_FEATURES: usize = 0x10;
const DEVICE_FEATURES_SEL: usize = 0x14;
const DRIVER_FEATURES: usize = 0x20;
const DRIVER_FEATURES_SEL: usize = 0x24;
const QUEUE_SEL: usize = 0x30;
const QUEUE_NUM_MAX: usize = 0x34;
const QUEUE_NUM: usize = 0x38;
const QUEUE_READY: usize = 0x44;
const QUEUE_NOTIFY: usize = 0x50;
const INTERRUPT_STATUS: usize = 0x60;
const INTERRUPT_ACK: usize = 0x64;
const STATUS: usize = 0x70;
const QUEUE_DESC: usize = 0x80;
const QUEUE_DRIVER: usize = 0x90;
const QUEUE_DEVICE: usize = 0xa0;
const CAPACITY: usize = 0x100;

const ACKNOWLEDGE: u32 = 1;
const DRIVER: u32 = 2;
const DRIVER_OK: u32 = 4;
const FEATURES_OK: u32 = 8;

const F_READ_ONLY: u32 = 1 << 5;
const F_FLUSH: u32 = 1 << 9;

const QUEUE_SIZE: usize = 4;
// Posições dentro da página compartilhada com o dispositivo.
const DESC: usize = 0;
const AVAIL: usize = 128;
const USED: usize = 256;
const HEADER: usize = 512;
const RESULT: usize = 528;
const DATA: usize = 1024;

const REQUEST_TIMEOUT_MS: u64 = 2000;

struct Disk {
    device: u32,
    regs: usize,
    page: usize,
    page_physical: u64,
    sectors: u64,
    can_flush: bool,
    read_only: bool,
    requests: u16,
}

impl Disk {
    fn reg(&self, offset: usize) -> u32 {
        // SAFETY: registrador de um dispositivo cedido a este processo.
        unsafe { mmio_read(self.regs + offset) }
    }
    fn set(&self, offset: usize, value: u32) {
        // SAFETY: igual a `reg`.
        unsafe { mmio_write(self.regs + offset, value) }
    }
    fn set64(&self, offset: usize, value: u64) {
        self.set(offset, value as u32);
        self.set(offset + 4, (value >> 32) as u32);
    }
    fn page_set<T>(&self, offset: usize, value: T) {
        // SAFETY: `offset` é uma das posições acima, dentro da página de DMA.
        unsafe { mmio_write(self.page + offset, value) }
    }
    fn page_get<T>(&self, offset: usize) -> T {
        // SAFETY: igual a `page_set`.
        unsafe { mmio_read(self.page + offset) }
    }
    fn data(&mut self) -> &mut [u8; 512] {
        // SAFETY: área de dados da página de DMA; o dispositivo só a usa durante
        // `request`, que não devolve o controle antes de ele terminar.
        unsafe { &mut *((self.page + DATA) as *mut [u8; 512]) }
    }

    /// Procura um disco entre os dispositivos e o prepara.
    fn open() -> Result<Disk, &'static str> {
        for device in DEV_VIRTIO_FIRST..NUM_DEVICES {
            let mut d = Disk {
                device,
                regs: MMIO_BASE + device as usize * 4096,
                page: 0,
                page_physical: 0,
                sectors: 0,
                can_flush: false,
                read_only: false,
                requests: 0,
            };
            if d.reg(MAGIC) == 0x7472_6976 && d.reg(DEVICE_ID) == 2 {
                d.start()?;
                return Ok(d);
            }
        }
        Err("nenhum disco encontrado")
    }

    fn start(&mut self) -> Result<(), &'static str> {
        if self.reg(VERSION) != 2 {
            return Err("virtio antigo; use -global virtio-mmio.force-legacy=false");
        }
        self.set(STATUS, 0);
        while self.reg(STATUS) != 0 {}
        self.set(STATUS, ACKNOWLEDGE | DRIVER);

        self.set(DEVICE_FEATURES_SEL, 1);
        if self.reg(DEVICE_FEATURES) & 1 == 0 {
            return Err("disco sem suporte a virtio 1.0");
        }
        self.set(DEVICE_FEATURES_SEL, 0);
        let features = self.reg(DEVICE_FEATURES) & (F_FLUSH | F_READ_ONLY);
        self.can_flush = features & F_FLUSH != 0;
        self.read_only = features & F_READ_ONLY != 0;
        self.set(DRIVER_FEATURES_SEL, 0);
        self.set(DRIVER_FEATURES, features);
        self.set(DRIVER_FEATURES_SEL, 1);
        self.set(DRIVER_FEATURES, 1);
        self.set(STATUS, ACKNOWLEDGE | DRIVER | FEATURES_OK);
        if self.reg(STATUS) & FEATURES_OK == 0 {
            return Err("o disco recusou a configuração");
        }

        (self.page, self.page_physical) = dma_alloc().map_err(|_| "sem memória para o disco")?;
        self.set(QUEUE_SEL, 0);
        if (self.reg(QUEUE_NUM_MAX) as usize) < QUEUE_SIZE {
            return Err("fila do disco pequena demais");
        }
        self.set(QUEUE_NUM, QUEUE_SIZE as u32);
        self.set64(QUEUE_DESC, self.page_physical + DESC as u64);
        self.set64(QUEUE_DRIVER, self.page_physical + AVAIL as u64);
        self.set64(QUEUE_DEVICE, self.page_physical + USED as u64);
        self.set(QUEUE_READY, 1);
        self.set(STATUS, ACKNOWLEDGE | DRIVER | FEATURES_OK | DRIVER_OK);
        self.sectors = self.reg(CAPACITY) as u64 | (self.reg(CAPACITY + 4) as u64) << 32;
        irq_ack(self.device).map_err(|_| "sem acesso à interrupção")
    }

    fn acknowledge(&self) {
        self.set(INTERRUPT_ACK, self.reg(INTERRUPT_STATUS));
        let _ = irq_ack(self.device);
    }

    fn descriptor(&self, index: usize, offset: usize, len: u32, flags: u16) {
        let at = DESC + index * 16;
        self.page_set(at, self.page_physical + offset as u64);
        self.page_set(at + 8, len);
        self.page_set(at + 12, flags);
        self.page_set(at + 14, index as u16 + 1);
    }

    /// Faz um pedido e espera terminar. `kind`: 0 lê, 1 grava, 4 descarrega o cache.
    fn request(&mut self, kind: u32, lba: u64) -> u64 {
        const NEXT: u16 = 1;
        const DEVICE_WRITES: u16 = 2;
        self.page_set(HEADER, kind);
        self.page_set(HEADER + 4, 0u32);
        self.page_set(HEADER + 8, lba);
        self.page_set(RESULT, 0xffu8);
        self.descriptor(0, HEADER, 16, NEXT);
        let last = match kind {
            0 => {
                self.descriptor(1, DATA, 512, NEXT | DEVICE_WRITES);
                2
            }
            1 => {
                self.descriptor(1, DATA, 512, NEXT);
                2
            }
            _ => 1,
        };
        self.descriptor(last, RESULT, 1, DEVICE_WRITES);

        self.page_set(AVAIL + 4 + self.requests as usize % QUEUE_SIZE * 2, 0u16);
        self.requests = self.requests.wrapping_add(1);
        fence(Ordering::SeqCst);
        self.page_set(AVAIL + 2, self.requests);
        fence(Ordering::SeqCst);
        self.set(QUEUE_NOTIFY, 0);

        let limit = uptime_ms() + REQUEST_TIMEOUT_MS;
        while self.page_get::<u16>(USED + 2) != self.requests {
            let _ = recv_notification(limit.saturating_sub(uptime_ms()));
            self.acknowledge();
            if uptime_ms() >= limit && self.page_get::<u16>(USED + 2) != self.requests {
                // O init reinicia este processo, e o kernel reinicia o disco.
                log("o disco não respondeu");
                exit(1);
            }
        }
        // Também quando o disco terminou antes de ser preciso esperar: sem isto,
        // a interrupção ficaria desligada para o próximo pedido.
        self.acknowledge();
        fence(Ordering::SeqCst);
        if self.page_get::<u8>(RESULT) == 0 {
            status::OK
        } else {
            status::IO
        }
    }

    fn handle(&mut self, msg: &mut Message) -> u64 {
        let lba = msg.args[0];
        match msg.kind {
            op::DISK_INFO => {
                msg.args[0] = self.sectors;
                status::OK
            }
            op::DISK_FLUSH if !self.can_flush => status::OK,
            op::DISK_FLUSH => self.request(4, 0),
            op::DISK_READ if lba < self.sectors => {
                let result = self.request(0, lba);
                msg.data = *self.data();
                msg.len = 512;
                result
            }
            op::DISK_WRITE if lba < self.sectors && msg.len == 512 && !self.read_only => {
                *self.data() = msg.data;
                msg.len = 0;
                self.request(1, lba)
            }
            op::DISK_WRITE if self.read_only => status::IO,
            _ => status::BAD_REQUEST,
        }
    }
}

fn main(_: &[u8]) {
    let mut disk = Disk::open().inspect_err(|e| log(e));
    let mut msg = Message::EMPTY;
    loop {
        if let Ok(Event::Request(client)) = recv(&mut msg, FOREVER) {
            msg.kind = match &mut disk {
                Ok(d) => d.handle(&mut msg),
                Err(_) => status::NO_DISK,
            };
            reply(client, &msg);
        }
    }
}
