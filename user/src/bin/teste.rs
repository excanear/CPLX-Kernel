//! Autoteste: roda com poucas permissões e tenta burlar o kernel.
#![no_std]
#![no_main]

use core::fmt::Write;
use cplx_user::{abi::*, *};

cplx_user::entry!(main);

struct Report {
    out: Console,
    failed: u64,
    total: u64,
}

impl Report {
    fn check(&mut self, name: &str, ok: bool) {
        self.total += 1;
        self.failed += !ok as u64;
        let _ = writeln!(self.out, "  {} {name}", if ok { "ok    " } else { "FALHOU" });
        self.out.flush();
    }
}

fn raw(number: usize, args: [usize; 3]) -> Result<u64, Error> {
    // SAFETY: os testes só passam ponteiros inválidos ou para buffers próprios.
    unsafe { raw_syscall(number, args) }
}

fn main(_: &[u8]) {
    let mut r = Report { out: Console::new(), failed: 0, total: 0 };
    permissions(&mut r);
    pointers(&mut r);
    timing(&mut r);
    registers(&mut r);
    fuzz(&mut r);
    let _ = writeln!(r.out, "autoteste: {} verificações, {} falhas", r.total, r.failed);
    r.out.flush();
    exit(r.failed)
}

fn permissions(r: &mut Report) {
    let mut msg = Message::EMPTY;
    let ptr = &mut msg as *mut _ as usize;
    let denied = |number, args| raw(number, args) == Err(Error::Denied);
    for (port, name) in [(port::INIT, "init"), (port::DISK, "disco"), (port::FS, "arquivos")] {
        let mut label = Text::<64>::new();
        let _ = write!(label, "porta sem permissão é negada: {name}");
        r.check(label.as_str(), denied(sys::CALL, [port as usize, ptr, 0]));
    }
    let bad_port = |p: usize| raw(sys::CALL, [p, ptr, 0]) == Err(Error::Invalid);
    r.check("porta inexistente", bad_port(16) && bad_port(usize::MAX) && bad_port(1 << 32 | 1));
    r.check("criar processo é negado", denied(sys::SPAWN, [ptr, 0, 0]));
    r.check("encerrar processo é negado", denied(sys::KILL, [1, 0, 0]));
    r.check("recolher processo é negado", denied(sys::REAP, [ptr, 0, 0]));
    r.check("escrever no log é negado", denied(sys::LOG, [ptr, 1, 0]));
    r.check("desligar é negado", denied(sys::POWER, [0, 0, 0]));
    r.check("listar processos é negado", denied(sys::PROC_INFO, [0, ptr, 0]));
    r.check("DMA é negado", denied(sys::DMA_ALLOC, [ptr, 0, 0]));
    r.check("interrupções são negadas", (0..70).all(|d| denied(sys::IRQ_ACK, [d, 0, 0])));
    r.check("chamada inexistente", raw(99, [0; 3]) == Err(Error::Invalid));
    r.check("resposta a quem não pediu", (0..40).all(|pid| raw(sys::REPLY, [pid, ptr, 0]) == Err(Error::NotFound)));
}

fn pointers(r: &mut Report) {
    let stack_end = (1usize << 30) - 4096;
    let cases = [
        ("nulo", 0),
        ("memória do kernel", 0x8020_0000),
        ("dispositivos do kernel", 0xffff_ffc0_0c00_0000),
        ("fora do mapa", 0x3000_0000),
        ("passa do fim da pilha", stack_end - 8),
        ("estouro de endereço", usize::MAX - 8),
        ("endereço não canônico", 1 << 45),
        ("código, que não aceita escrita", main as *const () as usize),
    ];
    for (name, p) in cases {
        let mut label = Text::<64>::new();
        let _ = write!(label, "ponteiro recusado: {name}");
        let bad = raw(sys::CALL, [port::CONSOLE as usize, p, 0]) == Err(Error::BadPointer)
            && raw(sys::RECV, [p, 0, 0]) == Err(Error::BadPointer);
        r.check(label.as_str(), bad);
    }
    let mut msg = Message::new(op::CONSOLE_WRITE, b"");
    msg.len = u64::MAX;
    let huge = raw(sys::CALL, [port::CONSOLE as usize, &mut msg as *mut _ as usize, 0]);
    r.check("tamanho de mensagem absurdo", huge == Err(Error::Invalid));
}

fn timing(r: &mut Report) {
    let start = uptime_ms();
    sleep(50);
    let slept = uptime_ms() - start;
    r.check("dormir 50 ms", (50..1000).contains(&slept));
    let start = uptime_ms();
    let result = recv_notification(50);
    r.check("limite de tempo ao esperar", result == Err(Error::Timeout) && uptime_ms() - start >= 50);
}

/// Os registradores têm de sobreviver a várias trocas de processo.
fn registers(r: &mut Report) {
    let mut ok = true;
    let limit = uptime_ms() + 200;
    while uptime_ms() < limit {
        let bad: usize;
        // SAFETY: só usa registradores, todos declarados.
        unsafe {
            core::arch::asm!(
                "li s2, 0x1234", "li s3, 0x5678", "li s4, -7", "li t3, 99", "li t4, 101", "li a5, 55",
                "li {n}, 300000",
                "2: addi {n}, {n}, -1", "bnez {n}, 2b",
                "li {n}, 0x1234", "xor {bad}, s2, {n}",
                "li {n}, 0x5678", "xor {n}, s3, {n}", "or {bad}, {bad}, {n}",
                "addi {n}, s4, 7", "or {bad}, {bad}, {n}",
                "addi {n}, t3, -99", "or {bad}, {bad}, {n}",
                "addi {n}, t4, -101", "or {bad}, {bad}, {n}",
                "addi {n}, a5, -55", "or {bad}, {bad}, {n}",
                n = out(reg) _, bad = out(reg) bad,
                out("s2") _, out("s3") _, out("s4") _, out("t3") _, out("t4") _, out("a5") _,
            );
        }
        ok &= bad == 0;
    }
    r.check("registradores preservados na troca de processo", ok);
}

/// Chamadas com números aleatórios. Só as que encerrariam ou fariam o próprio
/// processo esperar demais ficam de fora.
fn fuzz(r: &mut Report) {
    let mut seed = uptime_ms() | 1;
    let mut random = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut buffer = Message::EMPTY;
    for _ in 0..100_000 {
        let number = (random() % 20) as usize;
        let mut arg = || match random() % 8 {
            0 => 0,
            1 => usize::MAX,
            2 => &mut buffer as *mut _ as usize + (random() % 1024) as usize,
            3 => 0x8000_0000 + (random() % (1 << 27)) as usize,
            4 => (random() % 64) as usize,
            5 => 0x1_0000 + (random() % 0x2_0000) as usize / 4096 * 4096,
            6 => 1usize << (random() % 64),
            _ => random() as usize,
        };
        let mut args = [arg(), arg(), arg()];
        // Um ponteiro certo nas áreas graváveis deste processo só pode ser o do
        // buffer; senão o próprio teste estragaria a sua memória.
        let p = if number == sys::CALL { 1 } else { 0 };
        let own = 0x1_0000..0x4000_0000;
        let target = &mut buffer as *mut _ as usize;
        if matches!(number, sys::CALL | sys::RECV) && own.contains(&args[p]) {
            args[p] = target;
        }
        match number {
            sys::EXIT | sys::SLEEP => continue,
            sys::CALL if args[0] == port::CONSOLE as usize => continue,
            sys::CALL | sys::RECV => args[2] = 0,
            _ => {}
        }
        let _ = raw(number, args);
    }
    r.check("100 mil chamadas aleatórias", uptime_ms() > 0);
}
