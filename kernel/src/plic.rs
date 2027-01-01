//! Controlador de interrupções (PLIC) e dispositivos da máquina `virt`.

use cplx_abi::{DEV_UART, DEV_VIRTIO_FIRST, NUM_DEVICES};

/// Os dispositivos ficam mapeados aqui em todo espaço de endereços, só para o kernel.
pub const MMIO_WINDOW: usize = 0xffff_ffc0_0000_0000;
const PLIC: usize = MMIO_WINDOW + 0x0c00_0000;

fn read(addr: usize) -> u32 {
    // SAFETY: todos os endereços usados neste módulo são registradores de
    // dispositivos, mapeados pela janela acima.
    unsafe { (addr as *const u32).read_volatile() }
}
fn write(addr: usize, value: u32) {
    // SAFETY: igual a `read`.
    unsafe { (addr as *mut u32).write_volatile(value) }
}

/// Endereço físico dos registradores de um dispositivo.
pub fn device_address(device: u32) -> usize {
    if device == DEV_UART {
        0x1000_0000
    } else {
        0x1000_1000 + (device - DEV_VIRTIO_FIRST) as usize * 0x1000
    }
}
fn device_irq(device: u32) -> u32 {
    if device == DEV_UART {
        10
    } else {
        device
    }
}

/// Para um dispositivo virtio, para que ele não escreva mais na memória do
/// driver que acabou de morrer.
pub fn reset_device(device: u32) {
    let base = MMIO_WINDOW + device_address(device);
    if device != DEV_UART && read(base) == 0x7472_6976 {
        write(base + 0x70, 0);
        while read(base + 0x70) != 0 {}
    }
}

pub struct Plic {
    context: usize,
}

impl Plic {
    pub const fn new() -> Plic {
        Plic { context: 0 }
    }

    pub fn init(&mut self, hart: usize) {
        // Cada núcleo tem dois contextos: máquina e supervisor.
        self.context = hart * 2 + 1;
        for d in 0..NUM_DEVICES {
            write(PLIC + 4 * device_irq(d) as usize, 1);
        }
        write(self.enable_register(), 0);
        self.accept_all();
    }

    /// Limiar zero: aceita qualquer prioridade.
    fn accept_all(&self) {
        write(PLIC + 0x20_0000 + 0x1000 * self.context, 0);
    }

    fn enable_register(&self) -> usize {
        PLIC + 0x2000 + 0x80 * self.context
    }

    pub fn set_enabled(&self, device: u32, on: bool) {
        let bit = 1 << device_irq(device);
        let now = read(self.enable_register());
        write(self.enable_register(), if on { now | bit } else { now & !bit });
        // O PLIC do QEMU não reavalia as interrupções pendentes quando só a
        // habilitação muda; escrever o limiar o obriga a isso. Sem esta linha,
        // uma interrupção que chega logo antes do `IRQ_ACK` se perde.
        self.accept_all();
    }

    /// Próximo dispositivo com interrupção pendente. Ele fica desligado até o
    /// driver avisar que tratou, com `IRQ_ACK`.
    pub fn take(&self) -> Option<u32> {
        let claim = PLIC + 0x20_0004 + 0x1000 * self.context;
        let irq = read(claim);
        if irq == 0 {
            return None;
        }
        let device = (0..NUM_DEVICES).find(|d| device_irq(*d) == irq).expect("interrupção desconhecida");
        // Concluir antes de desligar: o PLIC ignora a conclusão de fonte desligada.
        write(claim, irq);
        self.set_enabled(device, false);
        Some(device)
    }
}
