//! Tudo que é específico do RISC-V: entrada, registradores de controle e SBI.

use core::arch::{asm, global_asm};
use cplx_core::fdt;

/// Registradores de um processo. O índice 0 (x0 é sempre zero) guarda o `sepc`.
#[repr(C)]
pub struct TrapFrame {
    pub x: [usize; 32],
}

impl TrapFrame {
    pub const EMPTY: TrapFrame = TrapFrame { x: [0; 32] };
}
pub const PC: usize = 0;
pub const SP: usize = 2;
pub const A0: usize = 10;
pub const A7: usize = 17;

global_asm!(
    r#"
.section .text.entry, "ax"
.globl _start
_start:
    csrw sie, zero
    csrw satp, zero
    la   sp, __stack_top
    la   t0, __bss_start
    la   t1, __bss_end
1:  bgeu t0, t1, 2f
    sd   zero, 0(t0)
    addi t0, t0, 8
    j    1b
2:  la   t0, trap_entry
    csrw stvec, t0
    csrw sscratch, zero
    tail kmain

# sscratch aponta para o TrapFrame enquanto um processo roda e vale 0 no kernel.
.balign 4
trap_entry:
    csrrw sp, sscratch, sp
    beqz  sp, 9f
    sd x1, 8(sp)
    .irp n, 3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    sd x\n, 8*\n(sp)
    .endr
    csrrw t0, sscratch, zero
    sd   t0, 16(sp)
    csrr t0, sepc
    sd   t0, 0(sp)
    la   sp, __stack_top
    call trap_handler
    j    resume_user
9:  la   sp, __panic_stack_top
    tail kernel_trap

.globl resume_user
resume_user:
    csrw sscratch, a0
    ld   t0, 0(a0)
    csrw sepc, t0
    li   t0, 0x100          # SPP = 0: volta para o modo usuário
    csrc sstatus, t0
    li   t0, 0x20           # SPIE = 1: com interrupções ligadas
    csrs sstatus, t0
    mv   sp, a0
    ld x1, 8(sp)
    .irp n, 3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    ld x\n, 8*\n(sp)
    .endr
    ld   sp, 16(sp)
    sret
"#
);

extern "C" {
    fn resume_user(frame: *const TrapFrame) -> !;
}

/// Entra (ou volta) em um processo.
pub fn resume(frame: *const TrapFrame) -> ! {
    // SAFETY: `frame` vem de `Kernel::schedule`: é o processo atual, com a
    // tabela de páginas dele já ativa.
    unsafe { resume_user(frame) }
}

macro_rules! read_csr {
    ($($name:ident),*) => {$(
        pub fn $name() -> usize {
            let v: usize;
            // SAFETY: ler este registrador não tem efeito colateral.
            unsafe { asm!(concat!("csrr {}, ", stringify!($name)), out(reg) v, options(nomem, nostack)) };
            v
        }
    )*};
}
read_csr!(scause, sepc, stval, time);

/// Liga as interrupções de relógio e externas. Elas só chegam com um processo
/// rodando; no kernel servem apenas para acordar o `wfi`.
pub fn enable_interrupt_sources() {
    // SAFETY: o vetor de exceções já foi instalado na entrada.
    unsafe { asm!("csrw sie, {}", in(reg) (1usize << 5) | (1 << 9), options(nostack)) };
}

pub fn wait_for_interrupt() {
    // SAFETY: só suspende o núcleo até haver interrupção pendente.
    unsafe { asm!("wfi", options(nostack)) };
}

/// Ativa a tabela de páginas cuja raiz fica em `root`.
///
/// # Safety
/// A tabela precisa mapear o kernel inteiro.
pub unsafe fn activate(root: usize) {
    asm!("csrw satp, {}", "sfence.vma", in(reg) (8usize << 60) | (root >> 12), options(nostack));
}

/// Torna visível para a busca de instruções o código recém-copiado.
pub fn sync_instructions() {
    // SAFETY: só ordena acessos à memória.
    unsafe { asm!("fence.i", options(nostack)) };
}

fn sbi(extension: usize, function: usize, a0: usize, a1: usize) {
    // SAFETY: as chamadas usadas aqui não tocam na memória do kernel.
    unsafe {
        asm!("ecall", inlateout("a0") a0 => _, inlateout("a1") a1 => _,
             in("a6") function, in("a7") extension, options(nostack));
    }
}

/// Agenda a próxima interrupção de relógio e limpa a pendente.
pub fn set_timer(when: u64) {
    sbi(0x5449_4D45, 0, when as usize, 0);
}

/// Desliga ou reinicia a máquina. Com `failure`, o QEMU sai com código de erro.
pub fn power(reboot: bool, failure: bool) -> ! {
    sbi(0x5352_5354, 0, reboot as usize, failure as usize);
    loop {
        wait_for_interrupt();
    }
}

pub struct Log;
impl core::fmt::Write for Log {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for b in s.bytes() {
            if b == b'\n' {
                sbi(1, 0, b'\r' as usize, 0);
            }
            sbi(1, 0, b as usize, 0);
        }
        Ok(())
    }
}

macro_rules! println {
    ($($arg:tt)*) => {{
        use core::fmt::Write;
        let _ = writeln!($crate::arch::Log, $($arg)*);
    }};
}
pub(crate) use println;

/// Lê a descrição da máquina. Só pode ser usado antes de ativar a paginação.
pub fn read_machine(dtb: usize) -> Option<fdt::Machine> {
    if dtb == 0 || !dtb.is_multiple_of(8) {
        return None;
    }
    // SAFETY: o firmware passa o endereço de uma FDT; o tamanho só é usado
    // depois de conferida a assinatura, e o kernel ainda não escreveu na RAM livre.
    unsafe {
        let size = fdt::total_size(core::slice::from_raw_parts(dtb as *const u8, 8))?;
        fdt::parse(core::slice::from_raw_parts(dtb as *const u8, size))
    }
}
