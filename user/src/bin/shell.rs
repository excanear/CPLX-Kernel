//! Interpretador de comandos.
#![no_std]
#![no_main]

use core::fmt::Write;
use cplx_user::{abi::*, *};

cplx_user::entry!(main);

const HELP: &str = "\
Arquivos
  ls                        lista os arquivos
  ler <nome>                mostra um arquivo
  gravar <nome> <texto>     cria ou substitui
  anexar <nome> <texto>     acrescenta uma linha
  apagar <nome>             apaga
Sistema
  ps                        processos
  mem                       uso de memória
  tempo                     tempo desde o início
  kill <processo>           encerra; se for um serviço, ele volta sozinho
  desligar | reiniciar
Demonstrações
  eco <texto>               pergunta ao serviço eco
  eco --falhar              derruba o serviço eco com um acesso inválido
  falha <tipo>              roda um programa com defeito: nulo, kernel, codigo,
                            executar, instrucao, dispositivo, pilha, panico, loop
  teste                     autoteste do kernel
";

fn main(_: &[u8]) {
    let mut out = Console::new();
    out.write("\nCPLX-Kernel. Digite \"ajuda\" para ver os comandos.\n".as_bytes());
    loop {
        out.write(b"cplx> ");
        let line = out.read_line();
        match core::str::from_utf8(line.bytes()) {
            Ok(text) => run(&mut out, text.trim()),
            Err(_) => out.write("Texto inválido (não é UTF-8).\n".as_bytes()),
        }
    }
}

/// Primeira palavra e o resto.
fn split(text: &str) -> (&str, &str) {
    text.split_once(char::is_whitespace).map_or((text, ""), |(a, b)| (a, b.trim_start()))
}

fn run(out: &mut Console, line: &str) {
    let (command, rest) = split(line);
    let _ = match (command, rest) {
        ("", _) => Ok(()),
        ("ajuda" | "help", _) => out.write_str(HELP),
        ("ls", _) => list(out),
        ("ler", name) if !name.is_empty() => read(out, name),
        ("gravar" | "anexar", args) if !args.is_empty() => store(out, command == "anexar", args),
        ("apagar", name) if !name.is_empty() => file_request(out, &Message::new(op::FS_DELETE, name.as_bytes())),
        ("ps", _) => processes(out),
        ("mem", _) => memory(out),
        ("tempo", _) => {
            let t = uptime_ms();
            writeln!(out, "{}.{:03} s", t / 1000, t % 1000)
        }
        ("kill", name) if !name.is_empty() => {
            let answer = ask(port::INIT, &Message::new(op::INIT_KILL, name.as_bytes()));
            report(out, answer, "Nenhum processo com esse nome.")
        }
        ("desligar" | "reiniciar", _) => {
            out.flush();
            let mut m = Message::new(op::INIT_POWER, b"");
            m.args[0] = if command == "desligar" { POWER_OFF } else { POWER_REBOOT };
            report(out, ask(port::INIT, &m), "")
        }
        ("eco", "--falhar") => match ask(port::ECHO, &Message::new(op::ECHO_CRASH, b"")) {
            Err(Error::PeerDied) => writeln!(out, "O serviço eco caiu; o resto do sistema continua."),
            other => report(out, other, ""),
        },
        ("eco", text) if !text.is_empty() => match ask(port::ECHO, &Message::new(op::ECHO_SAY, text.as_bytes())) {
            Ok(m) => print_text(out, m.bytes()),
            other => report(out, other, ""),
        },
        ("falha", kind) if !kind.is_empty() => start(out, program::FAULT, kind),
        ("teste", _) => start(out, program::SELFTEST, ""),
        ("ler" | "gravar" | "anexar" | "apagar" | "kill" | "eco" | "falha", _) => {
            writeln!(out, "Falta um argumento. Veja \"ajuda\".")
        }
        _ => {
            let _ = out.write_str("Comando desconhecido: ");
            print_text(out, command.as_bytes())
        }
    };
}

/// Faz um pedido. Só repete quando o pedido com certeza não foi entregue.
fn ask(port: u32, request: &Message) -> Result<Message, Error> {
    let limit = uptime_ms() + 10_000;
    loop {
        let mut msg = *request;
        match call(port, &mut msg, FOREVER) {
            Ok(()) => return Ok(msg),
            Err(Error::Unavailable) if uptime_ms() < limit => sleep(20),
            Err(e) => return Err(e),
        }
    }
}

/// Texto que veio de fora: sem caracteres de controle, que mexeriam no terminal.
fn print_text(out: &mut Console, bytes: &[u8]) -> core::fmt::Result {
    for b in bytes {
        out.write(&[if b.is_ascii_control() && *b != b'\n' { b'?' } else { *b }]);
    }
    if bytes.last() != Some(&b'\n') {
        out.write(b"\n");
    }
    Ok(())
}

fn report(out: &mut Console, answer: Result<Message, Error>, not_found: &str) -> core::fmt::Result {
    let text = match answer {
        Ok(m) => match m.kind {
            status::OK => return Ok(()),
            status::NOT_FOUND => not_found,
            status::IO => "Falha no disco.",
            status::NO_DISK => "Não há disco utilizável.",
            status::FULL => "Não cabem mais arquivos.",
            status::TOO_BIG => "O arquivo passaria do limite de 32 KiB.",
            status::BAD_NAME => "Nome inválido: use até 48 bytes, sem espaços nem \"/\".",
            status::CORRUPT => "Dados danificados no disco.",
            status::FOREIGN_DISK => "O disco tem dados de outro sistema; nada foi alterado.",
            status::BUSY => "Há programas demais rodando.",
            _ => "Pedido inválido.",
        },
        Err(Error::PeerDied) => "O serviço caiu no meio do pedido; confira se ele foi feito.",
        Err(Error::Unavailable) => "O serviço está fora do ar.",
        Err(e) => return writeln!(out, "Erro do kernel: {e:?}"),
    };
    writeln!(out, "{text}")
}

const NO_FILE: &str = "Arquivo não encontrado.";

fn file_request(out: &mut Console, request: &Message) -> core::fmt::Result {
    report(out, ask(port::FS, request), NO_FILE)
}

fn store(out: &mut Console, append: bool, args: &str) -> core::fmt::Result {
    let (name, text) = split(args);
    // O nome vai junto com o texto na mesma mensagem.
    let mut data = Text::<MSG_DATA>::new();
    let _ = writeln!(data, "{name}{text}");
    if name.len() + text.len() + 1 > MSG_DATA {
        return writeln!(out, "Linha longa demais.");
    }
    let mut m = Message::new(if append { op::FS_APPEND } else { op::FS_WRITE }, data.as_str().as_bytes());
    m.args[0] = name.len() as u64;
    file_request(out, &m)
}

fn read(out: &mut Console, name: &str) -> core::fmt::Result {
    let mut offset = 0;
    loop {
        let mut m = Message::new(op::FS_READ, name.as_bytes());
        m.args[0] = offset;
        match ask(port::FS, &m) {
            Ok(m) if m.kind == status::OK => {
                offset += m.len;
                for b in m.bytes() {
                    out.write(&[if b.is_ascii_control() && *b != b'\n' { b'?' } else { *b }]);
                }
                if m.len == 0 || offset >= m.args[0] {
                    return Ok(());
                }
            }
            other => return report(out, other, NO_FILE),
        }
    }
}

fn list(out: &mut Console) -> core::fmt::Result {
    let mut count = 0;
    for index in 0.. {
        let mut m = Message::new(op::FS_LIST, b"");
        m.args[0] = index;
        match ask(port::FS, &m) {
            Ok(m) if m.kind == status::OK && m.len > 0 => {
                count += 1;
                let name = core::str::from_utf8(m.bytes()).unwrap_or("?");
                writeln!(out, "{:>6}  {name}", m.args[0])?;
            }
            Ok(m) if m.kind == status::OK => {}
            Ok(m) if m.kind == status::NOT_FOUND => break,
            Ok(m) if m.kind == status::CORRUPT => writeln!(out, "     ?  (entrada danificada)")?,
            other => return report(out, other, ""),
        }
    }
    writeln!(out, "{count} arquivo(s)")
}

fn processes(out: &mut Console) -> core::fmt::Result {
    writeln!(out, "  PID  NOME        ESTADO     MEMÓRIA  CPU")?;
    for index in 0.. {
        match proc_info(index) {
            Ok(p) => {
                let name = core::str::from_utf8(&p.name[..p.name_len as usize]).unwrap_or("?");
                let state = ["pronto", "espera", "chamando", "dormindo", "encerrado"][p.state as usize];
                writeln!(out, "{:>5}  {name:<10}  {state:<9}  {:>4} KiB  {} ms", p.pid, p.pages * 4, p.cpu_ms)?;
            }
            Err(Error::NotFound) => {}
            Err(_) => break,
        }
    }
    Ok(())
}

fn memory(out: &mut Console) -> core::fmt::Result {
    match sys_info() {
        Ok(i) => writeln!(out, "{} KiB livres de {} KiB", i.free_pages * 4, i.total_pages * 4),
        Err(e) => writeln!(out, "Erro do kernel: {e:?}"),
    }
}

fn start(out: &mut Console, program: u32, arg: &str) -> core::fmt::Result {
    out.flush();
    let background = arg == "loop";
    let mut m = Message::new(op::INIT_RUN, arg.as_bytes());
    m.args = [program as u64, background as u64, 0];
    match ask(port::INIT, &m) {
        Ok(m) if m.kind == status::OK && background => {
            writeln!(out, "Rodando sem parar em segundo plano. Use \"kill falha\" para encerrar.")
        }
        Ok(m) if m.kind == status::OK => {
            let _ = write!(out, "{}: ", PROGRAMS[program as usize]);
            print_text(out, m.bytes())
        }
        other => report(out, other, ""),
    }
}
