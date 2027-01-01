//! Processos: criação, fim, escolha de quem roda e tratamento de interrupções.

use crate::arch::{self, println, TrapFrame, A0, PC, SP};
use crate::memory::{self, Memory, EXEC, PAGE, READ, USER_END, WRITE};
use crate::plic::{self, Plic};
use cplx_abi::*;
use cplx_core::{elf::Elf, fdt::Machine};

pub const MAX_PROCS: usize = 32;
/// Tempo que um processo roda antes de dar a vez, em ms.
const SLICE_MS: u64 = 10;
const STACK_PAGES: usize = 16;
/// Fica uma página sem uso acima da pilha e tudo abaixo dela sem mapeamento.
const STACK_TOP: usize = USER_END - PAGE;

macro_rules! programs {
    ($($name:literal),*) => { [$(include_bytes!(concat!(env!("CPLX_PROGRAMS"), "/", $name))),*] };
}
/// Mesma ordem de `cplx_abi::PROGRAMS`.
static IMAGES: [&[u8]; PROGRAMS.len()] =
    programs!("init", "console", "disco", "arquivos", "eco", "shell", "falha", "teste");

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum State {
    Free,
    Ready,
    Sleeping,
    /// Em `RECV`; a mensagem vai para `ptr`.
    Receiving {
        ptr: usize,
        notify_only: bool,
    },
    /// Em `CALL`, na fila da porta. A mensagem está em `Proc::msg`.
    Sending {
        port: u32,
        ptr: usize,
    },
    /// Em `CALL`, já entregue; a resposta vai para `ptr`.
    Awaiting {
        server: u64,
        ptr: usize,
    },
    /// Terminou; falta o pai recolher com `REAP`.
    Zombie(ExitInfoKind),
}
pub type ExitInfoKind = (u64, u64);

pub struct Proc {
    pub frame: TrapFrame,
    pub state: State,
    pub pid: u64,
    pub parent: u64,
    pub program: usize,
    pub root: usize,
    pub pages: u64,
    pub port: u32,
    pub call_mask: u32,
    pub devices: u32,
    pub flags: u32,
    pub dma_pages: u32,
    /// Avisos do kernel ainda não recebidos.
    pub notify: u64,
    /// Quando desistir de esperar, em ciclos do relógio.
    pub deadline: u64,
    /// Ordem de chegada na fila da porta.
    pub ticket: u64,
    pub msg: Message,
    pub cpu: u64,
}

impl Proc {
    const EMPTY: Proc = Proc {
        frame: TrapFrame::EMPTY,
        state: State::Free,
        pid: 0,
        parent: 0,
        program: 0,
        root: 0,
        pages: 0,
        port: NO_PORT,
        call_mask: 0,
        devices: 0,
        flags: 0,
        dma_pages: 0,
        notify: 0,
        deadline: FOREVER,
        ticket: 0,
        msg: Message::EMPTY,
        cpu: 0,
    };

    pub fn alive(&self) -> bool {
        !matches!(self.state, State::Free | State::Zombie(_))
    }

    /// Termina a espera do processo, com `result` como retorno da chamada.
    pub fn wake(&mut self, result: Result<u64, Error>) {
        self.frame.x[A0] = encode(result);
        self.state = State::Ready;
        self.deadline = FOREVER;
    }
}

pub fn encode(result: Result<u64, Error>) -> usize {
    match result {
        Ok(v) => v as usize,
        Err(e) => e as i64 as usize,
    }
}

pub struct Kernel {
    pub memory: Memory,
    pub plic: Plic,
    pub procs: [Proc; MAX_PROCS],
    pub current: usize,
    pub next_ticket: u64,
    next_pid: u64,
    /// Quando o processo atual começou a rodar.
    started: u64,
    ticks_per_ms: u64,
}

impl Kernel {
    pub const fn new() -> Kernel {
        Kernel {
            memory: Memory::new(),
            plic: Plic::new(),
            procs: [const { Proc::EMPTY }; MAX_PROCS],
            current: 0,
            next_ticket: 0,
            next_pid: 1,
            started: 0,
            ticks_per_ms: 1,
        }
    }

    pub fn init(&mut self, hart: usize, machine: &Machine) {
        self.ticks_per_ms = (machine.timebase / 1000).max(1);
        self.memory.init(machine);
        self.plic.init(hart);
        arch::enable_interrupt_sources();
        println!("[kernel] {} MiB de RAM, {} páginas livres", machine.ram_size >> 20, self.memory.free_pages());
        let args = SpawnArgs {
            program: program::INIT,
            port: port::INIT,
            call_mask: 0,
            devices: 0,
            flags: flag::SPAWN | flag::LOG | flag::INFO | flag::POWER,
            arg_len: 0,
            arg: [0; ARG_MAX],
        };
        self.spawn(0, &args).expect("não foi possível iniciar o init");
    }

    pub fn ticks_to_ms(&self, ticks: u64) -> u64 {
        ticks / self.ticks_per_ms
    }
    /// Instante daqui a `ms`; `FOREVER` continua sendo para sempre.
    pub fn deadline_in(&self, ms: u64) -> u64 {
        (arch::time() as u64).saturating_add(ms.saturating_mul(self.ticks_per_ms))
    }

    pub fn find(&self, pid: u64) -> Option<usize> {
        self.procs.iter().position(|p| p.alive() && p.pid == pid)
    }
    pub fn port_owner(&self, port: u32) -> Option<usize> {
        self.procs.iter().position(|p| p.alive() && p.port == port)
    }

    // ---- criação e fim ----

    pub fn spawn(&mut self, parent: u64, args: &SpawnArgs) -> Result<u64, Error> {
        let image = *IMAGES.get(args.program as usize).ok_or(Error::Invalid)?;
        let arg = args.arg.get(..args.arg_len as usize).ok_or(Error::Invalid)?;
        if args.port != NO_PORT && args.port >= NUM_PORTS || args.devices >> NUM_DEVICES != 0 {
            return Err(Error::Invalid);
        }
        let busy = |p: &Proc| p.alive() && (p.port != NO_PORT && p.port == args.port || p.devices & args.devices != 0);
        if self.procs.iter().any(busy) {
            return Err(Error::Invalid);
        }
        let slot = self.procs.iter().position(|p| p.state == State::Free).ok_or(Error::NoResources)?;

        let before = self.memory.free_pages();
        let root = self.memory.new_space()?;
        let frame = self.load(root, image, arg, args.devices).inspect_err(|_| self.memory.free_space(root))?;
        arch::sync_instructions();

        let pid = self.next_pid;
        self.next_pid += 1;
        self.procs[slot] = Proc {
            frame,
            state: State::Ready,
            pid,
            parent,
            program: args.program as usize,
            root,
            pages: (before - self.memory.free_pages()) as u64,
            port: args.port,
            call_mask: args.call_mask,
            devices: args.devices,
            flags: args.flags,
            ..Proc::EMPTY
        };
        Ok(pid)
    }

    /// Monta a memória de um processo: programa, pilha, argumento e dispositivos.
    fn load(&mut self, root: usize, image: &[u8], arg: &[u8], devices: u32) -> Result<TrapFrame, Error> {
        let elf = Elf::parse(image, cplx_abi::MMIO_BASE).map_err(|_| Error::Invalid)?;
        for segment in elf.segments() {
            let s = segment.map_err(|_| Error::Invalid)?;
            let flags = READ | if s.write { WRITE } else { 0 } | if s.exec { EXEC } else { 0 };
            for offset in (0..s.mem_size).step_by(PAGE) {
                let pa = self.memory.map_new(root, s.vaddr + offset, flags)?;
                let data = s.data.get(offset..).unwrap_or(&[]);
                let n = data.len().min(PAGE);
                memory::page_bytes(pa)[..n].copy_from_slice(&data[..n]);
            }
        }
        for i in 1..=STACK_PAGES {
            self.memory.map_new(root, STACK_TOP - i * PAGE, READ | WRITE)?;
        }
        let sp = STACK_TOP - ARG_MAX;
        memory::copy_out(root, sp, arg)?;
        for d in (0..NUM_DEVICES).filter(|d| devices & 1 << d != 0) {
            self.memory.map_device(root, MMIO_BASE + d as usize * PAGE, plic::device_address(d))?;
        }
        let mut frame = TrapFrame::EMPTY;
        frame.x[PC] = elf.entry;
        frame.x[SP] = sp;
        frame.x[A0] = sp;
        frame.x[A0 + 1] = arg.len();
        Ok(frame)
    }

    /// Encerra um processo e avisa quem dependia dele.
    pub fn terminate(&mut self, index: usize, reason: u64, detail: u64) {
        let p = &mut self.procs[index];
        let (pid, parent, port, devices, root) = (p.pid, p.parent, p.port, p.devices, p.root);
        if reason >= exit::BAD_ACCESS {
            let (name, pc) = (PROGRAMS[p.program], p.frame.x[PC]);
            match reason {
                exit::BAD_ACCESS => {
                    println!("[kernel] {name} ({pid}) caiu: acesso inválido em {detail:#x}, pc {pc:#x}")
                }
                exit::ILLEGAL => println!("[kernel] {name} ({pid}) caiu: instrução ilegal, pc {pc:#x}"),
                _ => println!("[kernel] {name} ({pid}) caiu: exceção {detail}, pc {pc:#x}"),
            }
        }
        p.state = State::Zombie((reason, detail));
        p.deadline = FOREVER;
        p.root = 0;
        p.pages = 0;

        // Primeiro parar os dispositivos, depois devolver a memória.
        for d in (0..NUM_DEVICES).filter(|d| devices & 1 << d != 0) {
            self.plic.set_enabled(d, false);
            plic::reset_device(d);
        }
        self.memory.activate_kernel();
        self.memory.free_space(root);

        for p in self.procs.iter_mut() {
            match p.state {
                State::Sending { port: to, .. } if to == port => p.wake(Err(Error::Unavailable)),
                State::Awaiting { server, .. } if server == pid => p.wake(Err(Error::PeerDied)),
                _ => {}
            }
        }
        match self.find(parent) {
            Some(i) => self.notify(i, NOTIFY_CHILD),
            None => panic!("o init terminou (motivo {reason}, detalhe {detail:#x})"),
        }
    }

    /// Guarda um aviso para o processo e o acorda se ele estiver em `RECV`.
    pub fn notify(&mut self, index: usize, bits: u64) {
        let p = &mut self.procs[index];
        p.notify |= bits;
        if let State::Receiving { ptr, .. } = p.state {
            let result = deliver_notification(p, ptr);
            p.wake(result);
        }
    }

    // ---- interrupções e escalonamento ----

    pub fn trap(&mut self) -> *const TrapFrame {
        let now = arch::time() as u64;
        let current = self.current;
        self.procs[current].cpu += now.saturating_sub(self.started);
        self.started = now;

        let cause = arch::scause();
        let mut switch = false;
        if cause >> 63 != 0 {
            self.handle_interrupts();
            switch = true;
        } else {
            match cause {
                8 => self.syscall(),
                2 => self.terminate(current, exit::ILLEGAL, 0),
                1 | 5 | 7 | 12 | 13 | 15 => self.terminate(current, exit::BAD_ACCESS, arch::stval() as u64),
                other => self.terminate(current, exit::OTHER, other as u64),
            }
        }
        if !switch && self.procs[current].state == State::Ready {
            return &self.procs[current].frame;
        }
        self.schedule()
    }

    fn handle_interrupts(&mut self) {
        while let Some(device) = self.plic.take() {
            if let Some(i) = self.procs.iter().position(|p| p.alive() && p.devices & 1 << device != 0) {
                self.notify(i, 1 << device);
            }
        }
    }

    /// Escolhe o próximo processo, em rodízio, e ativa a memória dele.
    pub fn schedule(&mut self) -> *const TrapFrame {
        loop {
            let now = arch::time() as u64;
            let mut next_deadline = FOREVER;
            for p in self.procs.iter_mut().filter(|p| p.deadline != FOREVER) {
                if p.deadline <= now {
                    let slept = p.state == State::Sleeping;
                    p.wake(if slept { Ok(0) } else { Err(Error::Timeout) });
                } else {
                    next_deadline = next_deadline.min(p.deadline);
                }
            }
            let next =
                (1..=MAX_PROCS).map(|i| (self.current + i) % MAX_PROCS).find(|i| self.procs[*i].state == State::Ready);
            if let Some(i) = next {
                arch::set_timer(next_deadline.min(self.deadline_in(SLICE_MS)));
                self.current = i;
                self.started = now;
                // SAFETY: a raiz foi criada por `new_space` e o processo está vivo.
                unsafe { arch::activate(self.procs[i].root) };
                return &self.procs[i].frame;
            }
            arch::set_timer(next_deadline);
            arch::wait_for_interrupt();
            self.handle_interrupts();
        }
    }
}

/// Entrega os avisos pendentes como uma mensagem de remetente 0.
pub fn deliver_notification(p: &mut Proc, ptr: usize) -> Result<u64, Error> {
    let msg = Message { kind: p.notify, ..Message::EMPTY };
    memory::copy_out(p.root, ptr, msg.as_bytes())?;
    p.notify = 0;
    Ok(0)
}
