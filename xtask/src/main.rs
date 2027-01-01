//! Ferramenta do projeto: monta a imagem, abre o QEMU e roda os testes.

mod test;

use std::path::{Path, PathBuf};
use std::process::{exit, Command};

pub type Result<T> = std::result::Result<T, String>;

const TARGET: &str = "riscv64imac-unknown-none-elf";
const DISK_SIZE: u64 = 8 << 20;
const USAGE: &str = "\
Uso: cargo xtask <comando>

  build            compila; a imagem fica em target/cplx-kernel.elf
  run [disco.img]  compila e abre no QEMU (para sair: desligar, ou Ctrl+A e X)
  test [filtro]    compila e roda os testes no QEMU

O QEMU é procurado na variável QEMU, no PATH e em C:\\Program Files\\qemu.";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        ["build"] => build().map(|p| println!("Imagem pronta: {}", p.display())),
        ["run"] => run(&root().join("disco.img")),
        ["run", disk] => run(Path::new(disk)),
        ["test"] => test::run(""),
        ["test", filter] => test::run(filter),
        _ => Err(USAGE.into()),
    };
    if let Err(e) = result {
        eprintln!("{e}");
        exit(1);
    }
}

pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

fn cargo(args: &[&str], programs: &Path) -> Result<()> {
    let status = Command::new(env!("CARGO"))
        .current_dir(root())
        .args(["build", "--release", "--quiet", "--target", TARGET, "--target-dir", "target"])
        .args(args)
        .env("CPLX_PROGRAMS", programs)
        .status()
        .map_err(|e| format!("não foi possível rodar o cargo: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("a compilação falhou. Se faltar o alvo: rustup target add {TARGET}"))
    }
}

/// Compila os programas e depois o kernel, que os leva dentro da imagem.
pub fn build() -> Result<PathBuf> {
    let out = root().join("target").join(TARGET).join("release");
    cargo(&["-p", "cplx-user", "--bins"], &out)?;
    cargo(&["-p", "cplx-kernel"], &out)?;
    let image = root().join("target").join("cplx-kernel.elf");
    let new = std::fs::read(out.join("cplx-kernel")).map_err(|e| e.to_string())?;
    // No Windows, a imagem não pode ser trocada enquanto um QEMU a usa.
    if std::fs::read(&image).ok().as_ref() != Some(&new) {
        std::fs::write(&image, new)
            .map_err(|e| format!("não foi possível gravar {}; feche o QEMU que a usa ({e})", image.display()))?;
    }
    Ok(image)
}

pub fn create_disk(path: &Path) -> Result<()> {
    std::fs::File::create_new(path)
        .and_then(|f| f.set_len(DISK_SIZE))
        .map_err(|e| format!("não foi possível criar {}: {e}", path.display()))
}

fn find_qemu() -> PathBuf {
    if let Some(path) = std::env::var_os("QEMU") {
        return path.into();
    }
    let installed = Path::new(r"C:\Program Files\qemu\qemu-system-riscv64.exe");
    if cfg!(windows) && installed.exists() {
        return installed.into();
    }
    "qemu-system-riscv64".into()
}

/// QEMU com a máquina do projeto. Quem chama acrescenta memória, serial e disco.
pub fn qemu(image: &Path) -> Command {
    let mut c = Command::new(find_qemu());
    c.args(["-machine", "virt", "-display", "none", "-global", "virtio-mmio.force-legacy=false", "-kernel"]);
    c.arg(image);
    c
}

pub fn attach_disk(c: &mut Command, disk: &Path) {
    // Na linha de comando do QEMU, uma vírgula dentro do valor é escrita dobrada.
    let file = disk.display().to_string().replace(',', ",,");
    c.arg("-drive").arg(format!("file={file},if=none,format=raw,id=disco"));
    c.args(["-device", "virtio-blk-device,drive=disco"]);
}

fn run(disk: &Path) -> Result<()> {
    let image = build()?;
    if !disk.exists() {
        create_disk(disk)?;
        println!("Disco novo: {}", disk.display());
    }
    let mut c = qemu(&image);
    c.args(["-m", "128M", "-serial", "mon:stdio"]);
    attach_disk(&mut c, disk);
    let status = with_utf8_console(|| c.status()).map_err(qemu_missing)?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("o QEMU terminou com erro: {status}"))
    }
}

pub fn qemu_missing(e: std::io::Error) -> String {
    format!("não foi possível abrir o QEMU ({e}). Instale-o ou indique o caminho na variável QEMU.")
}

/// O console do Windows costuma vir em outra codificação, que estraga os acentos.
#[cfg(windows)]
fn with_utf8_console<T>(f: impl FnOnce() -> T) -> T {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetConsoleCP() -> u32;
        fn GetConsoleOutputCP() -> u32;
        fn SetConsoleCP(page: u32) -> i32;
        fn SetConsoleOutputCP(page: u32) -> i32;
    }
    const UTF8: u32 = 65001;
    // SAFETY: funções do Windows sem ponteiros; sem console, só devolvem erro.
    unsafe {
        let old = (GetConsoleCP(), GetConsoleOutputCP());
        SetConsoleCP(UTF8);
        SetConsoleOutputCP(UTF8);
        let result = f();
        SetConsoleCP(old.0);
        SetConsoleOutputCP(old.1);
        result
    }
}

#[cfg(not(windows))]
fn with_utf8_console<T>(f: impl FnOnce() -> T) -> T {
    f()
}
