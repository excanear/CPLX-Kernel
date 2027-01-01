//! Primeiro processo: inicia os serviços, reinicia os que caem e atende os
//! pedidos do shell (encerrar, rodar um programa, desligar).
#![no_std]
#![no_main]

use core::fmt::Write;
use cplx_user::{abi::*, *};

cplx_user::entry!(main);

struct Service {
    program: u32,
    port: u32,
    call_mask: u32,
    devices: u32,
    flags: u32,
}

/// Cada serviço recebe só o que precisa.
const SERVICES: [Service; 5] = [
    Service { program: program::CONSOLE, port: port::CONSOLE, call_mask: 0, devices: 1 << DEV_UART, flags: 0 },
    Service { program: program::DISK, port: port::DISK, call_mask: 0, devices: ALL_VIRTIO, flags: flag::LOG },
    Service { program: program::FS, port: port::FS, call_mask: 1 << port::DISK, devices: 0, flags: flag::LOG },
    Service { program: program::ECHO, port: port::ECHO, call_mask: 0, devices: 0, flags: 0 },
    Service {
        program: program::SHELL,
        port: NO_PORT,
        call_mask: 1 << port::CONSOLE | 1 << port::FS | 1 << port::ECHO | 1 << port::INIT,
        devices: 0,
        flags: flag::INFO,
    },
];

/// Depois de tanto tempo no ar, um serviço volta a ser reiniciado na hora.
const STABLE_MS: u64 = 10_000;
const MAX_DELAY_MS: u64 = 5_000;
const MAX_TASKS: usize = 4;

#[derive(Clone, Copy, Default)]
struct Running {
    /// 0 quando está fora do ar.
    pid: u64,
    started: u64,
    /// Quando reiniciar, se estiver fora do ar.
    restart_at: u64,
    delay: u64,
}

#[derive(Clone, Copy, Default)]
struct Task {
    pid: u64,
    /// Quem espera o fim do programa; 0 se ninguém.
    waiter: u64,
    program: u32,
}

struct Init {
    services: [Running; SERVICES.len()],
    tasks: [Task; MAX_TASKS],
}

fn main(_: &[u8]) {
    let mut init = Init { services: Default::default(), tasks: Default::default() };
    let mut msg = Message::EMPTY;
    loop {
        let wait = init.start_pending();
        match recv(&mut msg, wait) {
            Ok(Event::Notify(_)) => {
                while let Ok(info) = reap() {
                    init.ended(info);
                }
            }
            Ok(Event::Request(client)) => {
                if let Some(status) = init.request(client, &msg) {
                    reply(client, &Message::new(status, b""));
                }
            }
            Err(_) => {}
        }
    }
}

fn describe(info: &ExitInfo) -> Text<64> {
    let mut t = Text::new();
    let _ = match info.reason {
        exit::EXITED => write!(t, "saiu com código {}", info.detail),
        exit::KILLED => write!(t, "encerrado"),
        exit::BAD_ACCESS => write!(t, "acesso inválido em {:#x}", info.detail),
        exit::ILLEGAL => write!(t, "instrução ilegal"),
        _ => write!(t, "exceção {}", info.detail),
    };
    t
}

fn say(args: core::fmt::Arguments) {
    let mut t = Text::<200>::new();
    let _ = t.write_fmt(args);
    log(t.as_str());
}

impl Init {
    /// Inicia o que está fora do ar e já pode voltar. Devolve quanto esperar
    /// pelo próximo, em ms.
    fn start_pending(&mut self) -> u64 {
        let now = uptime_ms();
        let mut wait = FOREVER;
        for (service, running) in SERVICES.iter().zip(&mut self.services) {
            if running.pid != 0 {
                continue;
            }
            if running.restart_at <= now {
                let args = SpawnArgs {
                    program: service.program,
                    port: service.port,
                    call_mask: service.call_mask,
                    devices: service.devices,
                    flags: service.flags,
                    arg_len: 0,
                    arg: [0; ARG_MAX],
                };
                match spawn(&args) {
                    Ok(pid) => {
                        running.pid = pid;
                        running.started = now;
                        continue;
                    }
                    Err(e) => {
                        say(format_args!("não foi possível iniciar {}: {e:?}", PROGRAMS[service.program as usize]));
                        running.restart_at = now + 1000;
                    }
                }
            }
            wait = wait.min(running.restart_at - now);
        }
        wait
    }

    fn ended(&mut self, info: ExitInfo) {
        let now = uptime_ms();
        if let Some(i) = self.services.iter().position(|s| s.pid == info.pid) {
            let s = &mut self.services[i];
            s.pid = 0;
            // Reinício imediato; se cair sem parar, espera cada vez mais.
            s.delay = if now - s.started > STABLE_MS { 0 } else { s.delay };
            s.restart_at = now + s.delay;
            let name = PROGRAMS[SERVICES[i].program as usize];
            say(format_args!("{name}: {}; reiniciando em {} ms", describe(&info).as_str(), s.delay));
            s.delay = (s.delay * 2).clamp(100, MAX_DELAY_MS);
        }
        if let Some(t) = self.tasks.iter_mut().find(|t| t.pid == info.pid) {
            let text = describe(&info);
            if t.waiter != 0 {
                let mut msg = Message::new(status::OK, text.as_str().as_bytes());
                msg.args = [info.pid, info.reason, info.detail];
                reply(t.waiter, &msg);
            } else {
                say(format_args!("{} ({}): {}", PROGRAMS[t.program as usize], info.pid, text.as_str()));
            }
            *t = Task::default();
        }
    }

    /// Devolve o estado da resposta, ou `None` se ela vem depois ou já foi enviada.
    fn request(&mut self, client: u64, msg: &Message) -> Option<u64> {
        match msg.kind {
            op::INIT_KILL => Some(self.kill(msg.bytes())),
            op::INIT_RUN => self.run(client, msg),
            op::INIT_POWER if msg.args[0] <= POWER_REBOOT => {
                power(msg.args[0]);
                None
            }
            _ => Some(status::BAD_REQUEST),
        }
    }

    fn kill(&mut self, name: &[u8]) -> u64 {
        let named = |p: u32| PROGRAMS[p as usize].as_bytes() == name;
        let services = SERVICES.iter().zip(&self.services).filter(|(s, r)| named(s.program) && r.pid != 0);
        let tasks = self.tasks.iter().filter(|t| t.pid != 0 && named(t.program));
        let mut result = status::NOT_FOUND;
        for pid in services.map(|(_, r)| r.pid).chain(tasks.map(|t| t.pid)) {
            if kill(pid).is_ok() {
                result = status::OK;
            }
        }
        result
    }

    fn run(&mut self, client: u64, msg: &Message) -> Option<u64> {
        let program = match msg.args[0] as u32 {
            p @ (program::FAULT | program::SELFTEST) => p,
            _ => return Some(status::BAD_REQUEST),
        };
        let Some(task) = self.tasks.iter_mut().find(|t| t.pid == 0) else { return Some(status::BUSY) };
        let bytes = msg.bytes();
        let mut args = SpawnArgs {
            program,
            port: NO_PORT,
            call_mask: 1 << port::CONSOLE,
            devices: 0,
            flags: 0,
            arg_len: bytes.len() as u32,
            arg: [0; ARG_MAX],
        };
        let Some(arg) = args.arg.get_mut(..bytes.len()) else { return Some(status::BAD_REQUEST) };
        arg.copy_from_slice(bytes);
        let Ok(pid) = spawn(&args) else { return Some(status::BUSY) };
        let background = msg.args[1] == 1;
        *task = Task { pid, waiter: if background { 0 } else { client }, program };
        background.then_some(status::OK)
    }
}
