//! Serviço de exemplo: devolve o texto recebido. `ECHO_CRASH` o derruba de
//! propósito, para demonstrar a recuperação.
#![no_std]
#![no_main]

use cplx_user::{abi::*, *};

cplx_user::entry!(main);

fn main(_: &[u8]) {
    let mut msg = Message::EMPTY;
    loop {
        if let Ok(Event::Request(client)) = recv(&mut msg, FOREVER) {
            msg.kind = match msg.kind {
                op::ECHO_SAY => status::OK,
                op::ECHO_CRASH => {
                    // SAFETY: nenhuma; o acesso inválido é o objetivo.
                    unsafe { core::arch::asm!("ld {0}, 0(zero)", out(reg) _) };
                    status::OK
                }
                _ => status::BAD_REQUEST,
            };
            reply(client, &msg);
        }
    }
}
