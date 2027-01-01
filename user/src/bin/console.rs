//! Driver da porta serial (UART 16550), com edição de linha.
#![no_std]
#![no_main]

use cplx_user::{abi::*, *};

cplx_user::entry!(main);

const UART: usize = MMIO_BASE + DEV_UART as usize * 4096;
const DATA: usize = UART;
const INTERRUPT_ENABLE: usize = UART + 1;
const FIFO_CONTROL: usize = UART + 2;
const LINE_STATUS: usize = UART + 5;

fn get(reg: usize) -> u8 {
    // SAFETY: a UART foi cedida a este processo.
    unsafe { mmio_read(reg) }
}
fn put(reg: usize, value: u8) {
    // SAFETY: igual a `get`.
    unsafe { mmio_write(reg, value) }
}

fn send(bytes: &[u8]) {
    for b in bytes {
        while get(LINE_STATUS) & 0x20 == 0 {}
        put(DATA, *b);
    }
}

/// Programas usam `\n`; o terminal espera `\r\n`.
fn print(text: &[u8]) {
    for part in text.split_inclusive(|b| *b == b'\n') {
        match part.split_last() {
            Some((b'\n', rest)) => {
                send(rest);
                send(b"\r\n");
            }
            _ => send(part),
        }
    }
}

/// Posição em uma sequência de controle do terminal (setas, Delete...).
#[derive(PartialEq)]
enum Escape {
    No,
    Started,
    Inside,
}

struct Editor {
    line: [u8; MSG_DATA],
    len: usize,
    /// Linha completa, esperando alguém ler.
    ready: bool,
    escape: Escape,
}

impl Editor {
    fn input(&mut self, b: u8) {
        match self.escape {
            Escape::Started => {
                self.escape = if b == b'[' || b == b'O' { Escape::Inside } else { Escape::No };
                return;
            }
            Escape::Inside => {
                if (0x40..0x7f).contains(&b) {
                    self.escape = Escape::No;
                }
                return;
            }
            Escape::No => {}
        }
        match b {
            0x1b => self.escape = Escape::Started,
            b'\r' | b'\n' => {
                send(b"\r\n");
                self.ready = true;
            }
            0x08 | 0x7f if self.len > 0 => {
                // Um caractere UTF-8 pode ter vários bytes.
                while self.len > 0 {
                    self.len -= 1;
                    if self.line[self.len] & 0xC0 != 0x80 {
                        break;
                    }
                }
                send(b"\x08 \x08");
            }
            // Ctrl+U apaga a linha.
            0x15 => {
                while self.len > 0 {
                    self.input(0x7f);
                }
            }
            _ if b >= 0x20 && b != 0x7f && self.len < self.line.len() => {
                self.line[self.len] = b;
                self.len += 1;
                send(&[b]);
            }
            _ => {}
        }
    }
}

fn main(_: &[u8]) {
    let mut editor = Editor { line: [0; MSG_DATA], len: 0, ready: false, escape: Escape::No };
    let mut reader = 0;
    let mut msg = Message::EMPTY;
    // Liga a fila de 16 bytes: o aviso vem aos 14 ou quando a digitação pausa.
    put(FIFO_CONTROL, 0xC1);
    put(INTERRUPT_ENABLE, 1);
    loop {
        // O que vier depois da linha pronta fica na fila do hardware.
        while !editor.ready && get(LINE_STATUS) & 1 != 0 {
            editor.input(get(DATA));
        }
        if editor.ready && reader != 0 {
            reply(reader, &Message::new(status::OK, &editor.line[..editor.len]));
            reader = 0;
            editor.len = 0;
            editor.ready = false;
            continue;
        }
        if !editor.ready {
            let _ = irq_ack(DEV_UART);
        }
        if let Ok(Event::Request(client)) = recv(&mut msg, FOREVER) {
            match msg.kind {
                op::CONSOLE_WRITE => {
                    print(msg.bytes());
                    reply(client, &Message::new(status::OK, b""));
                }
                // O último a pedir leva a linha; um leitor anterior já morreu ou
                // desistiu, porque só o shell lê.
                op::CONSOLE_READ_LINE => reader = client,
                _ => reply(client, &Message::new(status::BAD_REQUEST, b"")),
            }
        }
    }
}
