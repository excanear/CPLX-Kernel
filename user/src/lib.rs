//! Biblioteca dos programas: chamadas de sistema e acesso ao console.
#![no_std]

pub use cplx_abi as abi;
use cplx_abi::*;

/// Define o ponto de entrada. `$main` recebe o argumento do processo.
#[macro_export]
macro_rules! entry {
    ($main:path) => {
        #[no_mangle]
        extern "C" fn _start(arg: *const u8, len: usize) -> ! {
            // SAFETY: o kernel passa um trecho da pilha deste processo.
            $main(unsafe { core::slice::from_raw_parts(arg, len) });
            $crate::exit(0)
        }
    };
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    use core::fmt::Write;
    let mut text = Text::<200>::new();
    let _ = write!(text, "pânico: {info}");
    log(text.as_str());
    exit(101)
}

fn syscall(number: usize, args: [usize; 3]) -> Result<u64, Error> {
    let result: i64;
    // SAFETY: o kernel confere todo ponteiro; os que esta biblioteca passa vêm
    // de referências válidas durante a chamada.
    unsafe {
        core::arch::asm!("ecall", in("a7") number, inlateout("a0") args[0] => result,
                         in("a1") args[1], in("a2") args[2], options(nostack));
    }
    if result < 0 {
        Err(Error::from_code(result))
    } else {
        Ok(result as u64)
    }
}

/// Chamada com números crus, para testar o kernel com argumentos inválidos.
///
/// # Safety
/// Com um ponteiro válido, o kernel pode escrever nele.
pub unsafe fn raw_syscall(number: usize, args: [usize; 3]) -> Result<u64, Error> {
    syscall(number, args)
}

pub fn exit(code: u64) -> ! {
    let _ = syscall(sys::EXIT, [code as usize, 0, 0]);
    unreachable!()
}

/// Envia `msg` à porta e espera a resposta, que a substitui.
pub fn call(port: u32, msg: &mut Message, timeout_ms: u64) -> Result<(), Error> {
    syscall(sys::CALL, [port as usize, msg as *mut _ as usize, timeout_ms as usize]).map(|_| ())
}

pub enum Event {
    /// Avisos do kernel: um bit por dispositivo, mais `NOTIFY_CHILD`.
    Notify(u64),
    /// Pedido do processo com este pid, que espera um `reply`.
    Request(u64),
}

pub fn recv(msg: &mut Message, timeout_ms: u64) -> Result<Event, Error> {
    Ok(match syscall(sys::RECV, [msg as *mut _ as usize, 0, timeout_ms as usize])? {
        0 => Event::Notify(msg.kind),
        pid => Event::Request(pid),
    })
}

/// Espera só avisos do kernel; os pedidos continuam na fila.
pub fn recv_notification(timeout_ms: u64) -> Result<u64, Error> {
    let mut msg = Message::EMPTY;
    syscall(sys::RECV, [&mut msg as *mut _ as usize, RECV_NOTIFY_ONLY as usize, timeout_ms as usize])?;
    Ok(msg.kind)
}

/// Responde a um pedido. Se o cliente já desistiu, não há nada a fazer.
pub fn reply(pid: u64, msg: &Message) {
    let _ = syscall(sys::REPLY, [pid as usize, msg as *const _ as usize, 0]);
}

pub fn sleep(ms: u64) {
    let _ = syscall(sys::SLEEP, [ms as usize, 0, 0]);
}
pub fn uptime_ms() -> u64 {
    syscall(sys::UPTIME, [0; 3]).unwrap_or(0)
}
pub fn log(text: &str) {
    let _ = syscall(sys::LOG, [text.as_ptr() as usize, text.len(), 0]);
}
pub fn spawn(args: &SpawnArgs) -> Result<u64, Error> {
    syscall(sys::SPAWN, [args as *const _ as usize, 0, 0])
}
pub fn kill(pid: u64) -> Result<(), Error> {
    syscall(sys::KILL, [pid as usize, 0, 0]).map(|_| ())
}
pub fn reap() -> Result<ExitInfo, Error> {
    let mut info = ExitInfo::default();
    syscall(sys::REAP, [&mut info as *mut _ as usize, 0, 0]).map(|_| info)
}
/// Avisa que a interrupção foi tratada e pode chegar de novo.
pub fn irq_ack(device: u32) -> Result<(), Error> {
    syscall(sys::IRQ_ACK, [device as usize, 0, 0]).map(|_| ())
}
/// Página zerada para o dispositivo: endereço neste processo e endereço físico.
pub fn dma_alloc() -> Result<(usize, u64), Error> {
    let mut physical = 0u64;
    let va = syscall(sys::DMA_ALLOC, [&mut physical as *mut _ as usize, 0, 0])?;
    Ok((va as usize, physical))
}
pub fn proc_info(index: usize) -> Result<ProcInfo, Error> {
    let mut info = ProcInfo::default();
    syscall(sys::PROC_INFO, [index, &mut info as *mut _ as usize, 0]).map(|_| info)
}
pub fn sys_info() -> Result<SysInfo, Error> {
    let mut info = SysInfo::default();
    syscall(sys::SYS_INFO, [&mut info as *mut _ as usize, 0, 0]).map(|_| info)
}
pub fn power(what: u64) {
    let _ = syscall(sys::POWER, [what as usize, 0, 0]);
}

/// Texto de tamanho fixo; o que não couber é descartado.
pub struct Text<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> Text<N> {
    #[allow(clippy::new_without_default)]
    pub const fn new() -> Text<N> {
        Text { buf: [0; N], len: 0 }
    }
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("?")
    }
}

impl<const N: usize> core::fmt::Write for Text<N> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for c in s.chars() {
            let n = c.len_utf8();
            if self.len + n > N {
                break;
            }
            c.encode_utf8(&mut self.buf[self.len..]);
            self.len += n;
        }
        Ok(())
    }
}

/// Console com reenvio: se o driver cair, espera ele voltar.
pub struct Console {
    buf: [u8; MSG_DATA],
    len: usize,
}

impl Console {
    #[allow(clippy::new_without_default)]
    pub const fn new() -> Console {
        Console { buf: [0; MSG_DATA], len: 0 }
    }

    pub fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            if self.len == MSG_DATA {
                self.flush();
            }
            self.buf[self.len] = *b;
            self.len += 1;
        }
    }

    pub fn flush(&mut self) {
        if self.len > 0 {
            let request = Message::new(op::CONSOLE_WRITE, &self.buf[..self.len]);
            self.len = 0;
            Self::request(&request);
        }
    }

    /// Lê uma linha, sem o fim de linha.
    pub fn read_line(&mut self) -> Message {
        self.flush();
        Self::request(&Message::new(op::CONSOLE_READ_LINE, b""))
    }

    fn request(request: &Message) -> Message {
        loop {
            let mut msg = *request;
            match call(port::CONSOLE, &mut msg, FOREVER) {
                Ok(()) => return msg,
                Err(Error::Unavailable | Error::PeerDied) => sleep(10),
                // Sem permissão para usar o console: não há para quem reclamar.
                Err(_) => exit(102),
            }
        }
    }
}

impl core::fmt::Write for Console {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        Console::write(self, s.as_bytes());
        Ok(())
    }
}

/// Lê um registrador de um dispositivo cedido a este processo.
///
/// # Safety
/// `address` precisa estar na área de um dispositivo cedido pelo kernel.
pub unsafe fn mmio_read<T>(address: usize) -> T {
    (address as *const T).read_volatile()
}
/// # Safety
/// Igual a `mmio_read`.
pub unsafe fn mmio_write<T>(address: usize, value: T) {
    (address as *mut T).write_volatile(value)
}
