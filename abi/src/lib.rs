//! Contrato entre o kernel e os programas: chamadas de sistema, mensagens,
//! portas e permissões. Nada aqui depende do hardware.
#![no_std]

/// Números das chamadas de sistema (registrador `a7`).
pub mod sys {
    pub const EXIT: usize = 0;
    pub const CALL: usize = 1;
    pub const RECV: usize = 2;
    pub const REPLY: usize = 3;
    pub const SLEEP: usize = 4;
    pub const UPTIME: usize = 5;
    pub const LOG: usize = 6;
    pub const SPAWN: usize = 7;
    pub const KILL: usize = 8;
    pub const REAP: usize = 9;
    pub const IRQ_ACK: usize = 10;
    pub const DMA_ALLOC: usize = 11;
    pub const PROC_INFO: usize = 12;
    pub const SYS_INFO: usize = 13;
    pub const POWER: usize = 14;
}

/// Erros devolvidos pelo kernel, como valor negativo em `a0`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i64)]
pub enum Error {
    /// O processo não tem permissão para a operação.
    Denied = -1,
    /// Argumento inválido.
    Invalid = -2,
    /// Ponteiro fora da memória do processo ou sem a permissão necessária.
    BadPointer = -3,
    /// Ninguém atende a porta; a mensagem não foi entregue.
    Unavailable = -4,
    /// O servidor morreu depois de receber a mensagem: o efeito é incerto.
    PeerDied = -5,
    Timeout = -6,
    /// Sem memória ou sem espaço nas tabelas do kernel.
    NoResources = -7,
    NotFound = -8,
}

impl Error {
    pub fn from_code(code: i64) -> Error {
        match code {
            -1 => Error::Denied,
            -3 => Error::BadPointer,
            -4 => Error::Unavailable,
            -5 => Error::PeerDied,
            -6 => Error::Timeout,
            -7 => Error::NoResources,
            -8 => Error::NotFound,
            _ => Error::Invalid,
        }
    }
}

/// Tipos que o kernel copia byte a byte de e para os processos.
///
/// # Safety
/// O tipo precisa ser `repr(C)`, sem preenchimento entre campos, e aceitar
/// qualquer sequência de bits.
pub unsafe trait Pod: Copy {
    fn as_bytes(&self) -> &[u8] {
        // SAFETY: garantido por quem implementa `Pod`.
        unsafe { core::slice::from_raw_parts(self as *const Self as *const u8, size_of::<Self>()) }
    }
    fn as_bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: garantido por quem implementa `Pod`.
        unsafe { core::slice::from_raw_parts_mut(self as *mut Self as *mut u8, size_of::<Self>()) }
    }
}

pub const MSG_DATA: usize = 512;
/// Valor de tempo limite que significa "esperar para sempre".
pub const FOREVER: u64 = u64::MAX;

#[derive(Clone, Copy)]
#[repr(C)]
pub struct Message {
    /// Operação no pedido; 0 ou um código de erro na resposta.
    pub kind: u64,
    pub args: [u64; 3],
    /// Bytes válidos em `data`.
    pub len: u64,
    pub data: [u8; MSG_DATA],
}
// SAFETY: só inteiros, todos alinhados, sem preenchimento.
unsafe impl Pod for Message {}

impl Message {
    pub const EMPTY: Message = Message { kind: 0, args: [0; 3], len: 0, data: [0; MSG_DATA] };

    /// Mensagem com `data` copiado; o que passar de `MSG_DATA` é descartado.
    pub fn new(kind: u64, data: &[u8]) -> Message {
        let mut m = Message { kind, ..Message::EMPTY };
        let n = data.len().min(MSG_DATA);
        m.data[..n].copy_from_slice(&data[..n]);
        m.len = n as u64;
        m
    }
    pub fn bytes(&self) -> &[u8] {
        &self.data[..(self.len as usize).min(MSG_DATA)]
    }
}

/// `RECV`: receber só avisos do kernel, deixando os pedidos na fila.
pub const RECV_NOTIFY_ONLY: u64 = 1;
/// Bit de aviso: um processo filho terminou.
pub const NOTIFY_CHILD: u64 = 1 << 63;

pub const NUM_PORTS: u32 = 16;
pub const NO_PORT: u32 = u32::MAX;
pub mod port {
    pub const INIT: u32 = 0;
    pub const CONSOLE: u32 = 1;
    pub const DISK: u32 = 2;
    pub const FS: u32 = 3;
    pub const ECHO: u32 = 4;
}

/// Dispositivos que podem ser cedidos a um driver.
pub const DEV_UART: u32 = 0;
/// Os 8 dispositivos virtio-mmio são os de número 1 a 8.
pub const DEV_VIRTIO_FIRST: u32 = 1;
pub const NUM_DEVICES: u32 = 9;
pub const ALL_VIRTIO: u32 = 0x1FE;
/// Onde o dispositivo `n` aparece na memória do driver: `MMIO_BASE + n * 4096`.
pub const MMIO_BASE: usize = 0x2000_0000;
pub const DMA_BASE: usize = 0x2100_0000;
pub const MAX_DMA_PAGES: u32 = 4;

pub mod flag {
    /// Criar, encerrar e recolher processos.
    pub const SPAWN: u32 = 1;
    /// Escrever no log do kernel.
    pub const LOG: u32 = 2;
    /// Listar processos e memória.
    pub const INFO: u32 = 4;
    /// Desligar ou reiniciar.
    pub const POWER: u32 = 8;
}

pub const ARG_MAX: usize = 64;

/// Permissões e argumento de um novo processo.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct SpawnArgs {
    pub program: u32,
    /// Porta que o processo atende, ou `NO_PORT`.
    pub port: u32,
    /// Um bit por porta que o processo pode chamar.
    pub call_mask: u32,
    /// Um bit por dispositivo cedido.
    pub devices: u32,
    pub flags: u32,
    pub arg_len: u32,
    pub arg: [u8; ARG_MAX],
}
// SAFETY: só inteiros de 4 bytes e um vetor de bytes múltiplo de 4.
unsafe impl Pod for SpawnArgs {}

/// Programas embutidos na imagem, na ordem usada por `SpawnArgs::program`.
pub const PROGRAMS: [&str; 8] = ["init", "console", "disco", "arquivos", "eco", "shell", "falha", "teste"];
pub mod program {
    pub const INIT: u32 = 0;
    pub const CONSOLE: u32 = 1;
    pub const DISK: u32 = 2;
    pub const FS: u32 = 3;
    pub const ECHO: u32 = 4;
    pub const SHELL: u32 = 5;
    pub const FAULT: u32 = 6;
    pub const SELFTEST: u32 = 7;
}

/// Motivo do fim de um processo (`ExitInfo::reason`).
pub mod exit {
    /// Saiu sozinho; `detail` é o código de saída.
    pub const EXITED: u64 = 0;
    pub const KILLED: u64 = 1;
    /// Acesso inválido à memória; `detail` é o endereço.
    pub const BAD_ACCESS: u64 = 2;
    /// Instrução ilegal ou privilegiada.
    pub const ILLEGAL: u64 = 3;
    /// Outra exceção; `detail` é o `scause`.
    pub const OTHER: u64 = 4;
}

#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct ExitInfo {
    pub pid: u64,
    pub reason: u64,
    pub detail: u64,
}
// SAFETY: só `u64`.
unsafe impl Pod for ExitInfo {}

#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct ProcInfo {
    pub pid: u64,
    pub pages: u64,
    pub cpu_ms: u64,
    /// 0 pronto, 1 esperando mensagem, 2 esperando resposta, 3 dormindo, 4 encerrado.
    pub state: u32,
    pub name_len: u32,
    pub name: [u8; 16],
}
// SAFETY: campos alinhados, sem preenchimento (3*8 + 2*4 + 16).
unsafe impl Pod for ProcInfo {}

#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct SysInfo {
    pub total_pages: u64,
    pub free_pages: u64,
    pub uptime_ms: u64,
}
// SAFETY: só `u64`.
unsafe impl Pod for SysInfo {}

pub const POWER_OFF: u64 = 0;
pub const POWER_REBOOT: u64 = 1;

/// Operações de cada serviço (`Message::kind` do pedido).
pub mod op {
    pub const CONSOLE_WRITE: u64 = 1;
    pub const CONSOLE_READ_LINE: u64 = 2;

    /// `data` = nome do serviço.
    pub const INIT_KILL: u64 = 1;
    /// `args[0]` = programa, `args[1]` = 1 para não esperar, `data` = argumento.
    pub const INIT_RUN: u64 = 2;
    /// `args[0]` = `POWER_OFF` ou `POWER_REBOOT`.
    pub const INIT_POWER: u64 = 3;

    pub const ECHO_SAY: u64 = 1;
    /// Faz o serviço eco acessar o endereço 0 de propósito.
    pub const ECHO_CRASH: u64 = 2;

    /// Resposta: `args[0]` = número de setores.
    pub const DISK_INFO: u64 = 1;
    /// `args[0]` = setor.
    pub const DISK_READ: u64 = 2;
    pub const DISK_WRITE: u64 = 3;
    pub const DISK_FLUSH: u64 = 4;

    /// `args[0]` = posição. Resposta: nome em `data`, tamanho em `args[0]`.
    pub const FS_LIST: u64 = 1;
    /// `args[0]` = deslocamento, `data` = nome. Resposta: trecho em `data`, tamanho total em `args[0]`.
    pub const FS_READ: u64 = 2;
    /// `args[0]` = tamanho do nome, `data` = nome seguido do conteúdo.
    pub const FS_WRITE: u64 = 3;
    pub const FS_APPEND: u64 = 4;
    pub const FS_DELETE: u64 = 5;
}

/// Códigos de erro dos serviços (`Message::kind` da resposta).
pub mod status {
    pub const OK: u64 = 0;
    pub const BAD_REQUEST: u64 = 100;
    pub const NOT_FOUND: u64 = 101;
    pub const IO: u64 = 102;
    pub const NO_DISK: u64 = 103;
    pub const FULL: u64 = 104;
    pub const TOO_BIG: u64 = 105;
    pub const BAD_NAME: u64 = 106;
    pub const CORRUPT: u64 = 107;
    pub const FOREIGN_DISK: u64 = 108;
    pub const BUSY: u64 = 109;
}
