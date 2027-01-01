//! Testes de ponta a ponta: cada um liga uma máquina no QEMU e digita comandos.

use crate::{attach_disk, build, create_disk, qemu, qemu_missing, Result};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};

const PROMPT: &str = "cplx> ";
const PATIENCE: Duration = Duration::from_secs(30);

struct Env {
    image: PathBuf,
    dir: PathBuf,
}

/// Máquina ligada, com tudo que ela já escreveu na serial.
struct Vm {
    child: Child,
    input: TcpStream,
    output: Arc<Mutex<Vec<u8>>>,
    /// Até onde a saída já foi conferida.
    seen: usize,
}

impl Drop for Vm {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Espera o QEMU se conectar à serial.
fn accept(listener: &TcpListener, child: &mut Child) -> Result<TcpStream> {
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let start = Instant::now();
    while start.elapsed() < PATIENCE {
        if let Ok((stream, _)) = listener.accept() {
            stream.set_nonblocking(false).map_err(|e| e.to_string())?;
            return Ok(stream);
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!("o QEMU terminou antes de começar: {status}"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Err("o QEMU não abriu a serial".into())
}

impl Vm {
    fn start(env: &Env, disk: Option<&Path>, options: &[&str]) -> Result<Vm> {
        let mut c = qemu(&env.image);
        // A serial vai por um soquete local: no Windows, o QEMU perde bytes da
        // entrada padrão quando a máquina demora a ler.
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        c.args(["-serial", &format!("tcp:127.0.0.1:{port}"), "-monitor", "none"]);
        if !options.contains(&"-m") {
            c.args(["-m", "128M"]);
        }
        c.args(options);
        if let Some(d) = disk {
            attach_disk(&mut c, d);
        }
        let mut child = c.stdin(Stdio::null()).spawn().map_err(qemu_missing)?;
        let input = match accept(&listener, &mut child) {
            Ok(stream) => stream,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };
        let output = Arc::new(Mutex::new(vec![]));
        let (mut pipe, shared) = (input.try_clone().map_err(|e| e.to_string())?, output.clone());
        std::thread::spawn(move || {
            let mut buf = [0; 4096];
            while let Ok(n @ 1..) = pipe.read(&mut buf) {
                shared.lock().unwrap().extend_from_slice(&buf[..n]);
            }
        });
        Ok(Vm { input, child, output, seen: 0 })
    }

    /// Liga e espera o shell.
    fn boot(env: &Env, disk: Option<&Path>, options: &[&str]) -> Result<Vm> {
        let mut vm = Vm::start(env, disk, options)?;
        vm.expect(PROMPT)?;
        Ok(vm)
    }

    fn log(&self) -> String {
        String::from_utf8_lossy(&self.output.lock().unwrap()).replace('\r', "")
    }

    /// Espera `text` aparecer na saída nova; devolve o que veio antes dele.
    fn expect(&mut self, text: &str) -> Result<String> {
        let start = Instant::now();
        loop {
            {
                let out = self.output.lock().unwrap();
                let new = &out[self.seen..];
                if let Some(at) = new.windows(text.len()).position(|w| w == text.as_bytes()) {
                    let before = String::from_utf8_lossy(&new[..at]).replace('\r', "");
                    self.seen += at + text.len();
                    return Ok(before);
                }
            }
            if start.elapsed() > PATIENCE {
                let log = self.log();
                let tail: Vec<&str> = log.lines().rev().take(8).collect();
                let tail: Vec<&str> = tail.into_iter().rev().collect();
                return Err(format!("esperava {text:?}; fim da saída:\n{}", tail.join("\n")));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn send(&mut self, bytes: &[u8]) -> Result<()> {
        self.input.write_all(bytes).and_then(|_| self.input.flush()).map_err(|e| e.to_string())
    }

    /// Roda um comando no shell e devolve tudo que ele mostrou.
    fn run(&mut self, line: &str) -> Result<String> {
        self.send(format!("{line}\r").as_bytes())?;
        self.expect(PROMPT)
    }

    /// Roda um comando e exige que a resposta contenha `expected`.
    fn check(&mut self, line: &str, expected: &str) -> Result<()> {
        let got = self.run(line)?;
        if got.contains(expected) {
            Ok(())
        } else {
            Err(format!("{line:?}: esperava {expected:?}, veio {got:?}"))
        }
    }

    /// Desliga pelo shell e exige que o QEMU termine sem erro.
    fn shutdown(mut self) -> Result<()> {
        self.send(b"desligar\r")?;
        let start = Instant::now();
        while start.elapsed() < PATIENCE {
            if let Some(status) = self.child.try_wait().map_err(|e| e.to_string())? {
                return if status.success() { Ok(()) } else { Err(format!("o QEMU saiu com {status}")) };
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Err("a máquina não desligou".into())
    }

    fn free_memory(&mut self) -> Result<u64> {
        let text = self.run("mem")?;
        text.lines()
            .find_map(|l| l.split_once(" KiB livres")?.0.parse().ok())
            .ok_or_else(|| format!("resposta inesperada de mem: {text:?}"))
    }

    fn count(&self, text: &str) -> usize {
        self.log().matches(text).count()
    }
}

fn ensure(ok: bool, message: impl Into<String>) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(message.into())
    }
}

impl Env {
    fn disk(&self, name: &str) -> Result<PathBuf> {
        let path = self.dir.join(format!("{name}.img"));
        create_disk(&path)?;
        Ok(path)
    }
}

type Test = (&'static str, fn(&Env) -> Result<()>);

const TESTS: &[Test] = &[
    ("comandos-basicos", basics),
    ("edicao-de-linha", line_editing),
    ("autoteste-do-kernel", self_test),
    ("programas-com-defeito", faults),
    ("programa-em-loop", preemption),
    ("servicos-voltam", recovery),
    ("queda-durante-gravacoes", crash_while_writing),
    ("quedas-seguidas", repeated_crashes),
    ("arquivos", files),
    ("disco-rapido", disk_speed),
    ("arquivos-persistem", persistence),
    ("queda-de-energia", power_loss),
    ("sem-disco", no_disk),
    ("disco-de-outro-sistema", foreign_disk),
    ("disco-somente-leitura", read_only_disk),
    ("maquinas-diferentes", machines),
    ("reiniciar", reboot),
];

fn basics(env: &Env) -> Result<()> {
    let mut vm = Vm::boot(env, Some(&env.disk("basics")?), &[])?;
    vm.check("ajuda", "gravar <nome> <texto>")?;
    let ps = vm.run("ps")?;
    for name in ["init", "console", "disco", "arquivos", "eco", "shell"] {
        ensure(ps.contains(name), format!("{name} não aparece em ps: {ps}"))?;
    }
    vm.check("eco olá, mundo", "\nolá, mundo\n")?;
    vm.check("tempo", " s\n")?;
    vm.check("xyz", "Comando desconhecido: xyz")?;
    vm.check("ler", "Falta um argumento")?;
    vm.check("kill ninguem", "Nenhum processo")?;
    vm.check("falha tipo-que-nao-existe", "saiu com código 2")?;
    vm.check("", "")?;
    vm.shutdown()
}

fn line_editing(env: &Env) -> Result<()> {
    let mut vm = Vm::boot(env, None, &[])?;
    vm.check("eco abç\x7f\x7fc", "\nac\n")?;
    vm.check("lixo\x15eco limpo", "\nlimpo\n")?;
    vm.check("eco se\x1b[A\x1b[3~tas", "\nsetas\n")?;
    vm.check(&format!("eco {}", "x".repeat(2000)), &format!("\n{}\n", "x".repeat(508)))?;
    // Muitas linhas seguidas: nenhuma tecla pode se perder nem travar o console.
    for n in 0..40 {
        let word = "k".repeat(100 + n);
        vm.check(&format!("eco {word}"), &format!("\n{word}\n"))?;
    }
    vm.send(b"\xff\xfe\r")?;
    ensure(vm.expect(PROMPT)?.contains("não é UTF-8"), "aceitou UTF-8 inválido")?;
    // Várias linhas de uma vez, como quem cola um texto.
    vm.send(b"eco um\reco dois\reco tres\r")?;
    // O eco das teclas se mistura com as respostas, mas cada palavra sai duas vezes.
    for word in ["um\r\n", "dois\r\n", "tres\r\n"] {
        let seen = vm.seen;
        vm.expect(word)?;
        vm.expect(word)?;
        vm.seen = seen;
    }
    vm.shutdown()
}

fn self_test(env: &Env) -> Result<()> {
    let mut vm = Vm::boot(env, None, &[])?;
    let out = vm.run("teste")?;
    ensure(out.contains(", 0 falhas") && out.contains("saiu com código 0"), out)?;
    vm.check("eco vivo", "\nvivo\n")?;
    vm.shutdown()
}

fn faults(env: &Env) -> Result<()> {
    let mut vm = Vm::boot(env, None, &[])?;
    vm.run("ls")?;
    let before = vm.free_memory()?;
    for _ in 0..3 {
        for (kind, expected) in [
            ("nulo", "acesso inválido em 0x0\n"),
            ("kernel", "acesso inválido em 0x80200000"),
            ("dispositivo", "acesso inválido em 0x21000000"),
            ("codigo", "acesso inválido"),
            ("executar", "acesso inválido"),
            ("instrucao", "instrução ilegal"),
            ("pilha", "acesso inválido"),
            ("panico", "saiu com código 101"),
        ] {
            vm.check(&format!("falha {kind}"), &format!("falha: {expected}"))?;
        }
    }
    let after = vm.free_memory()?;
    ensure(before == after, format!("vazou memória: {before} KiB antes, {after} KiB depois"))?;
    vm.shutdown()
}

fn preemption(env: &Env) -> Result<()> {
    let mut vm = Vm::boot(env, None, &[])?;
    let before = vm.free_memory()?;
    vm.check("falha loop", "segundo plano")?;
    vm.check("falha loop", "segundo plano")?;
    let start = Instant::now();
    vm.check("eco respondo", "\nrespondo\n")?;
    ensure(start.elapsed() < Duration::from_secs(5), "o sistema ficou lento demais")?;
    vm.run("kill falha")?;
    // O aviso do init pode sair antes ou depois do prompt.
    let start = Instant::now();
    while vm.count("): encerrado") < 2 {
        ensure(start.elapsed() < PATIENCE, "os programas em loop não foram encerrados")?;
        std::thread::sleep(Duration::from_millis(10));
    }
    ensure(!vm.run("ps")?.contains("falha"), "o programa em loop continua")?;
    ensure(vm.free_memory()? == before, "vazou memória")?;
    vm.shutdown()
}

fn recovery(env: &Env) -> Result<()> {
    let mut vm = Vm::boot(env, Some(&env.disk("recovery")?), &[])?;
    vm.run("gravar notas.txt funciona!")?;
    let before = vm.free_memory()?;
    for service in ["disco", "arquivos", "eco", "console"] {
        vm.run(&format!("kill {service}"))?;
        vm.check("ler notas.txt", "funciona!\n")?;
        vm.check("eco ok", "\nok\n")?;
        ensure(vm.count(&format!("[init] {service}: encerrado; reiniciando")) == 1, format!("{service} não caiu"))?;
    }
    vm.check("eco --falhar", "caiu; o resto do sistema continua")?;
    vm.check("eco voltou", "\nvoltou\n")?;
    ensure(vm.count("eco: acesso inválido em 0x0; reiniciando") == 1, "a queda do eco não foi registrada")?;
    ensure(vm.free_memory()? == before, "vazou memória")?;
    // O próprio shell também volta.
    vm.run("kill shell")?;
    vm.check("ler notas.txt", "funciona!\n")?;
    vm.shutdown()
}

/// Derruba o driver de disco enquanto comandos já digitados gravam arquivos.
fn crash_while_writing(env: &Env) -> Result<()> {
    let mut vm = Vm::boot(env, Some(&env.disk("crash")?), &[])?;
    for round in 0..4 {
        let mut script = String::new();
        for i in 0..5 {
            script += &format!("gravar f{i} rodada-{round}-{i}\r");
            if i == round {
                script += "kill disco\r";
            }
        }
        vm.send(script.as_bytes())?;
        for _ in 0..6 {
            vm.expect(PROMPT)?;
        }
        for i in 0..5 {
            vm.check(&format!("ler f{i}"), &format!("rodada-{round}-{i}\n"))?;
        }
    }
    vm.shutdown()
}

fn repeated_crashes(env: &Env) -> Result<()> {
    let mut vm = Vm::boot(env, None, &[])?;
    let before = vm.free_memory()?;
    for _ in 0..6 {
        vm.check("eco --falhar", "caiu")?;
        vm.check("eco de-novo", "\nde-novo\n")?;
    }
    for delay in [0, 100, 200, 400, 800, 1600] {
        ensure(vm.count(&format!("reiniciando em {delay} ms")) == 1, format!("faltou a espera de {delay} ms"))?;
    }
    ensure(vm.free_memory()? == before, "vazou memória")?;
    vm.shutdown()
}

fn files(env: &Env) -> Result<()> {
    let mut vm = Vm::boot(env, Some(&env.disk("files")?), &[])?;
    vm.check("ls", "0 arquivo(s)")?;
    vm.check("ler nada", "Arquivo não encontrado")?;
    vm.check("gravar a/b x", "Nome inválido")?;
    vm.run("gravar lista um")?;
    vm.run("anexar lista dois")?;
    vm.check("ler lista", "\num\ndois\n")?;
    vm.run("gravar lista outro")?;
    vm.check("ler lista", "\noutro\n")?;
    let line = "y".repeat(450);
    vm.run(&format!("gravar grande {line}"))?;
    for _ in 0..4 {
        vm.run(&format!("anexar grande {line}"))?;
    }
    let got = vm.run("ler grande")?;
    ensure(got.matches(&line).count() == 5, "arquivo de vários setores não confere")?;
    vm.check("ls", "  2255  grande")?;
    vm.run("apagar lista")?;
    vm.check("apagar lista", "Arquivo não encontrado")?;
    vm.check("ls", "1 arquivo(s)")?;
    vm.shutdown()
}

/// Uma interrupção perdida não trava o disco, mas faz cada pedido levar 2 s.
fn disk_speed(env: &Env) -> Result<()> {
    let mut vm = Vm::boot(env, Some(&env.disk("speed")?), &[])?;
    let start = Instant::now();
    for i in 0..40 {
        vm.run(&format!("gravar n{i} texto-{i}"))?;
        vm.check(&format!("ler n{i}"), &format!("\ntexto-{i}\n"))?;
    }
    let time = start.elapsed();
    // Folga para computadores ocupados: com o defeito, passaria de 160 s.
    ensure(time < Duration::from_secs(60), format!("40 gravações e leituras levaram {time:?}"))?;
    ensure(!vm.log().contains("disco não respondeu"), "o driver de disco perdeu uma resposta")?;
    vm.shutdown()
}

fn persistence(env: &Env) -> Result<()> {
    let disk = env.disk("persistence")?;
    let mut vm = Vm::boot(env, Some(&disk), &[])?;
    vm.run("gravar diario primeiro dia")?;
    vm.shutdown()?;
    let mut vm = Vm::boot(env, Some(&disk), &[])?;
    vm.check("ler diario", "\nprimeiro dia\n")?;
    vm.shutdown()
}

/// Mata o QEMU no meio de gravações. O arquivo tem de ficar inteiro: a versão
/// confirmada ou uma posterior.
fn power_loss(env: &Env) -> Result<()> {
    let disk = env.disk("power-loss")?;
    let mut version = 0;
    for round in 0..6u64 {
        let mut vm = Vm::boot(env, Some(&disk), &[])?;
        if version > 0 {
            let text = vm.run("ler f")?;
            let found: u32 = text
                .lines()
                .find_map(|l| l.strip_prefix("versao-")?.split('-').next()?.parse().ok())
                .ok_or_else(|| format!("arquivo perdido depois da queda: {text:?}"))?;
            ensure(found >= version, format!("voltou para a versão {found}; a {version} estava confirmada"))?;
            ensure(text.contains(&format!("versao-{found}-{}\n", "z".repeat(400))), "conteúdo misturado")?;
            version = found;
        }
        vm.run(&format!("gravar f versao-{}-{}", version + 1, "z".repeat(400)))?;
        version += 1;
        for i in 1..=20 {
            vm.send(format!("gravar f versao-{}-{}\r", version + i, "z".repeat(400)).as_bytes())?;
        }
        std::thread::sleep(Duration::from_millis(20 + round * 35));
    }
    Ok(())
}

fn no_disk(env: &Env) -> Result<()> {
    let mut vm = Vm::boot(env, None, &[])?;
    vm.check("ls", "Não há disco utilizável")?;
    vm.check("gravar a b", "Não há disco utilizável")?;
    vm.check("eco ok", "\nok\n")?;
    vm.shutdown()
}

fn foreign_disk(env: &Env) -> Result<()> {
    let disk = env.disk("foreign")?;
    let mut data = vec![0u8; 8 << 20];
    data.iter_mut().enumerate().for_each(|(i, b)| *b = ((i * 31) >> 3) as u8);
    std::fs::write(&disk, &data).map_err(|e| e.to_string())?;
    let mut vm = Vm::boot(env, Some(&disk), &[])?;
    vm.check("gravar a b", "nada foi alterado")?;
    vm.check("ls", "nada foi alterado")?;
    vm.shutdown()?;
    ensure(std::fs::read(&disk).map_err(|e| e.to_string())? == data, "o disco alheio foi modificado")
}

fn read_only_disk(env: &Env) -> Result<()> {
    let disk = env.disk("read-only")?;
    let mut vm = Vm::boot(env, Some(&disk), &[])?;
    vm.run("gravar a conteudo")?;
    vm.shutdown()?;
    let drive = format!("file={},if=none,format=raw,id=ro,readonly=on", disk.display().to_string().replace(',', ",,"));
    let mut vm = Vm::boot(env, None, &["-drive", &drive, "-device", "virtio-blk-device,drive=ro"])?;
    vm.check("ler a", "\nconteudo\n")?;
    vm.check("gravar a outro", "Falha no disco")?;
    vm.check("ler a", "\nconteudo\n")?;
    vm.shutdown()
}

fn machines(env: &Env) -> Result<()> {
    for options in [["-m", "32M", "-smp", "1"], ["-m", "2G", "-smp", "1"], ["-m", "128M", "-smp", "4"]] {
        let mut vm = Vm::boot(env, None, &options).map_err(|e| format!("{options:?}: {e}"))?;
        vm.check("eco ok", "\nok\n")?;
        vm.shutdown()?;
    }
    Ok(())
}

fn reboot(env: &Env) -> Result<()> {
    let mut vm = Vm::boot(env, Some(&env.disk("reboot")?), &[])?;
    vm.run("gravar a antes")?;
    vm.send(b"reiniciar\r")?;
    vm.expect("[kernel] CPLX-Kernel")?;
    vm.expect(PROMPT)?;
    vm.check("ler a", "\nantes\n")?;
    vm.shutdown()
}

pub fn run(filter: &str) -> Result<()> {
    let image = build()?;
    let dir = std::env::temp_dir().join(format!("cplx-kernel-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let env = Env { image, dir };
    let tests: Vec<&Test> = TESTS.iter().filter(|t| t.0.contains(filter)).collect();
    let (next, failed) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get() / 2).clamp(1, 6);
    println!("{} testes no QEMU, {workers} por vez", tests.len());
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                while let Some((name, test)) = tests.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let start = Instant::now();
                    let result = test(&env);
                    let time = start.elapsed().as_secs_f32();
                    match result {
                        Ok(()) => println!("  ok      {name} ({time:.1} s)"),
                        Err(e) => {
                            failed.fetch_add(1, Ordering::Relaxed);
                            println!("  FALHOU  {name} ({time:.1} s): {e}");
                        }
                    }
                }
            });
        }
    });
    let _ = std::fs::remove_dir_all(&env.dir);
    match failed.into_inner() {
        _ if tests.is_empty() => Err(format!("nenhum teste com {filter:?} no nome")),
        0 => {
            println!("Todos passaram.");
            Ok(())
        }
        n => Err(format!("{n} de {} testes falharam", tests.len())),
    }
}
