//! Comete de propósito o erro pedido no argumento. Nenhum pode afetar o resto
//! do sistema.
#![no_std]
#![no_main]

use core::arch::asm;
use cplx_user::abi::DMA_BASE;

cplx_user::entry!(main);

static mut SCRATCH: [u32; 4] = [0; 4];

#[allow(unconditional_recursion)]
#[inline(never)]
fn deep(n: u64) -> u64 {
    let block = core::hint::black_box([n; 64]);
    deep(n + 1) + block[(n % 64) as usize]
}

fn main(arg: &[u8]) {
    // SAFETY: nenhuma; cada caso é inválido de propósito e termina o processo.
    unsafe {
        match arg {
            b"nulo" => asm!("ld {0}, 0(zero)", out(reg) _),
            b"kernel" => asm!("sd zero, 0({0})", in(reg) 0x8020_0000usize),
            b"dispositivo" => asm!("sw zero, 0({0})", in(reg) DMA_BASE),
            b"codigo" => asm!("sw zero, 0({0})", in(reg) main as *const () as usize),
            b"executar" => asm!("jr {0}", in(reg) &raw mut SCRATCH),
            b"instrucao" => asm!("csrr {0}, sstatus", out(reg) _),
            b"pilha" => {
                core::hint::black_box(deep(0));
            }
            b"loop" => loop {
                asm!("nop")
            },
            b"panico" => panic!("de propósito"),
            _ => cplx_user::exit(2),
        }
    }
}
