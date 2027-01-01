//! CPLX-Kernel: microkernel para RISC-V de 64 bits, na máquina `virt` do QEMU.
//!
//! O kernel cuida só de memória, processos, mensagens, interrupções e
//! permissões. Console, disco e arquivos são processos comuns.
//!
//! O kernel não é preemptivo: cada entrada roda até o fim, com interrupções
//! desligadas, em um único núcleo e uma única pilha. Por isso não há travas.
#![no_std]
#![no_main]

mod arch;
mod memory;
mod plic;
mod process;
mod syscall;

use arch::println;
use process::Kernel;

struct Global(core::cell::UnsafeCell<Kernel>);
// SAFETY: só um núcleo executa o kernel, sempre com interrupções desligadas.
unsafe impl Sync for Global {}
static KERNEL: Global = Global(core::cell::UnsafeCell::new(Kernel::new()));

/// Acesso ao estado do kernel. Chamado uma única vez por entrada no kernel.
fn kernel() -> &'static mut Kernel {
    // SAFETY: as entradas (`kmain` e `trap_handler`) nunca se sobrepõem: uma
    // exceção dentro do kernel vai para `kernel_trap`, que não usa o estado.
    unsafe { &mut *KERNEL.0.get() }
}

#[no_mangle]
extern "C" fn kmain(hart: usize, dtb: usize) -> ! {
    println!("\n[kernel] CPLX-Kernel {}", env!("CARGO_PKG_VERSION"));
    let machine = arch::read_machine(dtb).expect("descrição da máquina (FDT) inválida");
    let k = kernel();
    k.init(hart, &machine);
    arch::resume(k.schedule())
}

/// Chamado pela entrada em assembly quando um processo é interrompido.
#[no_mangle]
extern "C" fn trap_handler() -> *const arch::TrapFrame {
    kernel().trap()
}

/// Exceção dentro do próprio kernel: é sempre um defeito.
#[no_mangle]
extern "C" fn kernel_trap() -> ! {
    panic!(
        "exceção dentro do kernel: causa {:#x}, pc {:#x}, endereço {:#x}",
        arch::scause(),
        arch::sepc(),
        arch::stval()
    );
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    println!("\n[kernel] PÂNICO: {info}");
    arch::power(false, true)
}
