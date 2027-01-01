//! Chamadas de sistema. Todo ponteiro que vem de um processo é conferido na
//! tabela de páginas dele; o kernel nunca o acessa diretamente.

use crate::arch::{self, println, A0, A7, PC};
use crate::memory::{self, PAGE, READ, WRITE};
use crate::process::{deliver_notification, encode, Kernel, State};
use cplx_abi::*;

/// `None`: o processo ficou esperando ou terminou, e não há o que devolver agora.
type Outcome = Result<Option<u64>, Error>;
const DONE: Outcome = Ok(Some(0));

const LOG_MAX: usize = 256;

impl Kernel {
    pub fn syscall(&mut self) {
        let me = self.current;
        let frame = &mut self.procs[me].frame;
        frame.x[PC] += 4;
        let [a0, a1, a2] = [0, 1, 2].map(|i| frame.x[A0 + i]);
        let outcome = match frame.x[A7] {
            sys::EXIT => {
                self.terminate(me, exit::EXITED, a0 as u64);
                Ok(None)
            }
            sys::CALL => self.sys_call(me, a0, a1, a2 as u64),
            sys::RECV => self.sys_recv(me, a0, a1 as u64, a2 as u64),
            sys::REPLY => self.sys_reply(me, a0 as u64, a1),
            sys::SLEEP => {
                self.procs[me].deadline = self.deadline_in(a0 as u64);
                self.procs[me].state = State::Sleeping;
                Ok(None)
            }
            sys::UPTIME => Ok(Some(self.ticks_to_ms(arch::time() as u64))),
            sys::LOG => self.sys_log(me, a0, a1),
            sys::SPAWN => self.sys_spawn(me, a0),
            sys::KILL => self.sys_kill(me, a0 as u64),
            sys::REAP => self.sys_reap(me, a0),
            sys::IRQ_ACK => self.sys_irq_ack(me, a0),
            sys::DMA_ALLOC => self.sys_dma_alloc(me, a0),
            sys::PROC_INFO => self.sys_proc_info(me, a0, a1),
            sys::SYS_INFO => self.sys_info(me, a0),
            sys::POWER => self.sys_power(me, a0 as u64),
            _ => Err(Error::Invalid),
        };
        if let Some(result) = outcome.transpose() {
            self.procs[me].frame.x[A0] = encode(result);
        }
    }

    fn require(&self, me: usize, flag: u32) -> Result<(), Error> {
        if self.procs[me].flags & flag != 0 {
            Ok(())
        } else {
            Err(Error::Denied)
        }
    }

    fn read<T: Pod>(&self, me: usize, ptr: usize, value: &mut T) -> Result<(), Error> {
        memory::copy_in(self.procs[me].root, ptr, value.as_bytes_mut())
    }
    fn write<T: Pod>(&self, me: usize, ptr: usize, value: &T) -> Result<(), Error> {
        memory::copy_out(self.procs[me].root, ptr, value.as_bytes())
    }

    // ---- mensagens ----

    /// Envia um pedido a uma porta e espera a resposta no mesmo buffer.
    fn sys_call(&mut self, me: usize, port: usize, ptr: usize, timeout: u64) -> Outcome {
        let port = u32::try_from(port).ok().filter(|p| *p < NUM_PORTS).ok_or(Error::Invalid)?;
        if self.procs[me].call_mask & 1 << port == 0 {
            return Err(Error::Denied);
        }
        memory::check_writable(self.procs[me].root, ptr, size_of::<Message>())?;
        let p = &mut self.procs[me];
        memory::copy_in(p.root, ptr, p.msg.as_bytes_mut())?;
        if p.msg.len as usize > MSG_DATA {
            return Err(Error::Invalid);
        }
        let server = self.port_owner(port).ok_or(Error::Unavailable)?;
        if server == me {
            return Err(Error::Invalid);
        }
        self.next_ticket += 1;
        self.procs[me].ticket = self.next_ticket;
        self.procs[me].deadline = self.deadline_in(timeout);
        self.procs[me].state = State::Sending { port, ptr };
        if let State::Receiving { ptr: to, notify_only: false } = self.procs[server].state {
            let result = self.take_request(server, to);
            self.procs[server].wake(result.map(|pid| pid.expect("há um pedido na fila")));
        }
        Ok(None)
    }

    /// Entrega ao servidor o pedido mais antigo da fila; `None` se ela está vazia.
    fn take_request(&mut self, server: usize, to: usize) -> Result<Option<u64>, Error> {
        let (my_port, my_pid, root) = (self.procs[server].port, self.procs[server].pid, self.procs[server].root);
        let waiting =
            self.procs.iter_mut().filter(|p| matches!(p.state, State::Sending { port, .. } if port == my_port));
        let Some(client) = waiting.min_by_key(|p| p.ticket) else { return Ok(None) };
        memory::copy_out(root, to, client.msg.as_bytes())?;
        if let State::Sending { ptr, .. } = client.state {
            client.state = State::Awaiting { server: my_pid, ptr };
        }
        Ok(Some(client.pid))
    }

    /// Espera um aviso do kernel (devolve 0) ou um pedido (devolve o pid).
    fn sys_recv(&mut self, me: usize, ptr: usize, flags: u64, timeout: u64) -> Outcome {
        let notify_only = flags & RECV_NOTIFY_ONLY != 0;
        memory::check_writable(self.procs[me].root, ptr, size_of::<Message>())?;
        if self.procs[me].notify != 0 {
            return deliver_notification(&mut self.procs[me], ptr).map(Some);
        }
        if !notify_only && self.procs[me].port != NO_PORT {
            if let Some(pid) = self.take_request(me, ptr)? {
                return Ok(Some(pid));
            }
        }
        if timeout == 0 {
            return Err(Error::Timeout);
        }
        self.procs[me].deadline = self.deadline_in(timeout);
        self.procs[me].state = State::Receiving { ptr, notify_only };
        Ok(None)
    }

    /// Responde a um pedido recebido. Nunca bloqueia.
    fn sys_reply(&mut self, me: usize, pid: u64, ptr: usize) -> Outcome {
        let mut msg = Message::EMPTY;
        self.read(me, ptr, &mut msg)?;
        if msg.len as usize > MSG_DATA {
            return Err(Error::Invalid);
        }
        let client = self.find(pid).ok_or(Error::NotFound)?;
        match self.procs[client].state {
            State::Awaiting { server, ptr } if server == self.procs[me].pid => {
                let result = self.write(client, ptr, &msg);
                self.procs[client].wake(result.map(|_| 0));
                DONE
            }
            _ => Err(Error::NotFound),
        }
    }

    // ---- processos ----

    fn sys_spawn(&mut self, me: usize, ptr: usize) -> Outcome {
        self.require(me, flag::SPAWN)?;
        let mut args =
            SpawnArgs { program: 0, port: 0, call_mask: 0, devices: 0, flags: 0, arg_len: 0, arg: [0; ARG_MAX] };
        self.read(me, ptr, &mut args)?;
        // Ninguém cede permissão que não tem.
        if args.flags & !self.procs[me].flags != 0 {
            return Err(Error::Denied);
        }
        self.spawn(self.procs[me].pid, &args).map(Some)
    }

    fn sys_kill(&mut self, me: usize, pid: u64) -> Outcome {
        self.require(me, flag::SPAWN)?;
        let target = self.find(pid).ok_or(Error::NotFound)?;
        if self.procs[target].parent != self.procs[me].pid {
            return Err(Error::Denied);
        }
        self.terminate(target, exit::KILLED, 0);
        // `terminate` deixou ativa a memória do kernel; este processo continua.
        // SAFETY: o processo atual está vivo, e a raiz é dele.
        unsafe { arch::activate(self.procs[me].root) };
        DONE
    }

    /// Recolhe um filho que terminou.
    fn sys_reap(&mut self, me: usize, ptr: usize) -> Outcome {
        self.require(me, flag::SPAWN)?;
        let my_pid = self.procs[me].pid;
        let found = self.procs.iter().enumerate().find_map(|(i, p)| match p.state {
            State::Zombie((reason, detail)) if p.parent == my_pid => Some((i, ExitInfo { pid: p.pid, reason, detail })),
            _ => None,
        });
        let (index, info) = found.ok_or(Error::NotFound)?;
        self.write(me, ptr, &info)?;
        self.procs[index].state = State::Free;
        DONE
    }

    // ---- drivers ----

    /// Religa a interrupção de um dispositivo depois de tratá-la.
    fn sys_irq_ack(&mut self, me: usize, device: usize) -> Outcome {
        if device >= NUM_DEVICES as usize || self.procs[me].devices & 1 << device == 0 {
            return Err(Error::Denied);
        }
        self.plic.set_enabled(device as u32, true);
        DONE
    }

    /// Página para conversar com o dispositivo; escreve o endereço físico em `ptr`.
    fn sys_dma_alloc(&mut self, me: usize, ptr: usize) -> Outcome {
        let p = &self.procs[me];
        if p.devices & ALL_VIRTIO == 0 {
            return Err(Error::Denied);
        }
        let (root, count) = (p.root, p.dma_pages);
        if count >= MAX_DMA_PAGES {
            return Err(Error::NoResources);
        }
        memory::check_writable(root, ptr, 8)?;
        let va = DMA_BASE + count as usize * PAGE;
        let pa = self.memory.map_new(root, va, READ | WRITE)?;
        self.procs[me].dma_pages += 1;
        self.procs[me].pages += 1;
        memory::copy_out(root, ptr, &(pa as u64).to_le_bytes())?;
        Ok(Some(va as u64))
    }

    // ---- informação e energia ----

    fn sys_log(&mut self, me: usize, ptr: usize, len: usize) -> Outcome {
        self.require(me, flag::LOG)?;
        let mut buf = [0; LOG_MAX];
        let text = buf.get_mut(..len).ok_or(Error::Invalid)?;
        memory::copy_in(self.procs[me].root, ptr, text)?;
        // Sem caracteres de controle: um serviço não mexe no terminal.
        text.iter_mut().filter(|b| b.is_ascii_control()).for_each(|b| *b = b'?');
        let text = core::str::from_utf8(text).map_err(|_| Error::Invalid)?;
        println!("[{}] {text}", PROGRAMS[self.procs[me].program]);
        DONE
    }

    fn sys_proc_info(&mut self, me: usize, index: usize, ptr: usize) -> Outcome {
        self.require(me, flag::INFO)?;
        let p = self.procs.get(index).ok_or(Error::Invalid)?;
        let state = match p.state {
            State::Free => return Err(Error::NotFound),
            State::Ready => 0,
            State::Receiving { .. } => 1,
            State::Sending { .. } | State::Awaiting { .. } => 2,
            State::Sleeping => 3,
            State::Zombie(_) => 4,
        };
        let name = PROGRAMS[p.program].as_bytes();
        let mut info = ProcInfo {
            pid: p.pid,
            pages: p.pages,
            cpu_ms: self.ticks_to_ms(p.cpu),
            state,
            name_len: name.len() as u32,
            name: [0; 16],
        };
        info.name[..name.len()].copy_from_slice(name);
        self.write(me, ptr, &info)?;
        DONE
    }

    fn sys_info(&mut self, me: usize, ptr: usize) -> Outcome {
        self.require(me, flag::INFO)?;
        let info = SysInfo {
            total_pages: self.memory.total_pages() as u64,
            free_pages: self.memory.free_pages() as u64,
            uptime_ms: self.ticks_to_ms(arch::time() as u64),
        };
        self.write(me, ptr, &info)?;
        DONE
    }

    fn sys_power(&mut self, me: usize, what: u64) -> Outcome {
        self.require(me, flag::POWER)?;
        match what {
            POWER_OFF => {
                println!("[kernel] desligando");
                arch::power(false, false)
            }
            POWER_REBOOT => {
                println!("[kernel] reiniciando");
                arch::power(true, false)
            }
            _ => Err(Error::Invalid),
        }
    }
}
