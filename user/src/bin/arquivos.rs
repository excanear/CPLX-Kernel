//! Servidor de arquivos: liga o CPLXFS (`cplx_core::fs`) ao driver de disco.
#![no_std]
#![no_main]

use cplx_core::fs::{Disk, Fs, FsError, Sector, MAX_FILES, MAX_SIZE};
use cplx_user::{abi::*, *};

cplx_user::entry!(main);

/// Por quanto tempo insistir enquanto o driver de disco reinicia.
const PATIENCE_MS: u64 = 15_000;

struct DiskService;

impl DiskService {
    /// Repetir é seguro: ler, gravar o mesmo setor e descarregar o cache dão no
    /// mesmo resultado quando feitos duas vezes.
    fn request(&self, kind: u64, lba: u64, data: &[u8]) -> Result<Message, FsError> {
        let limit = uptime_ms() + PATIENCE_MS;
        let mut request = Message::new(kind, data);
        request.args[0] = lba;
        loop {
            let mut msg = request;
            match call(port::DISK, &mut msg, 3000) {
                Ok(()) => {
                    return match msg.kind {
                        status::OK => Ok(msg),
                        status::NO_DISK => Err(FsError::NoDisk),
                        _ => Err(FsError::Io),
                    }
                }
                Err(Error::Unavailable | Error::PeerDied | Error::Timeout) if uptime_ms() < limit => sleep(20),
                Err(_) => return Err(FsError::Io),
            }
        }
    }
}

impl Disk for DiskService {
    fn sectors(&mut self) -> Result<u64, FsError> {
        Ok(self.request(op::DISK_INFO, 0, b"")?.args[0])
    }
    fn read(&mut self, lba: u64, out: &mut Sector) -> Result<(), FsError> {
        *out = self.request(op::DISK_READ, lba, b"")?.data;
        Ok(())
    }
    fn write(&mut self, lba: u64, data: &Sector) -> Result<(), FsError> {
        self.request(op::DISK_WRITE, lba, data).map(|_| ())
    }
    fn flush(&mut self) -> Result<(), FsError> {
        self.request(op::DISK_FLUSH, 0, b"").map(|_| ())
    }
}

fn code(e: FsError) -> u64 {
    match e {
        FsError::Io => status::IO,
        FsError::NoDisk | FsError::TooSmall => status::NO_DISK,
        FsError::Foreign => status::FOREIGN_DISK,
        FsError::NotFound => status::NOT_FOUND,
        FsError::BadName => status::BAD_NAME,
        FsError::TooBig => status::TOO_BIG,
        FsError::Full => status::FULL,
        FsError::Corrupt => status::CORRUPT,
    }
}

struct Server {
    fs: Option<Fs<DiskService>>,
}

static mut BUFFER: [u8; MAX_SIZE] = [0; MAX_SIZE];

impl Server {
    fn handle(&mut self, msg: &Message) -> Result<Message, FsError> {
        // Abre no primeiro uso, e tenta de novo se antes não deu.
        if self.fs.is_none() {
            self.fs = Some(Fs::mount(DiskService)?);
        }
        let fs = self.fs.as_mut().ok_or(FsError::Io)?;
        // SAFETY: este processo tem uma só linha de execução e `handle` não é reentrante.
        let buffer = unsafe { &mut *core::ptr::addr_of_mut!(BUFFER) };
        let bytes = msg.bytes();
        let mut answer = Message::EMPTY;
        match msg.kind {
            op::FS_LIST => {
                let index = usize::try_from(msg.args[0]).ok().filter(|i| *i < MAX_FILES).ok_or(FsError::NotFound)?;
                // Nome vazio na resposta: posição livre.
                if let Some(e) = fs.entry(index)? {
                    answer = Message::new(0, e.name());
                    answer.args[0] = e.size as u64;
                }
            }
            op::FS_READ => {
                let size = fs.read(bytes, buffer)?;
                let start = (msg.args[0].min(size as u64)) as usize;
                answer = Message::new(0, &buffer[start..size]);
                answer.args[0] = size as u64;
            }
            op::FS_WRITE | op::FS_APPEND => {
                let (name, data) =
                    bytes.split_at_checked(msg.args[0].min(MSG_DATA as u64) as usize).ok_or(FsError::BadName)?;
                if msg.kind == op::FS_WRITE {
                    fs.write(name, data)?;
                } else {
                    let size = match fs.read(name, buffer) {
                        Err(FsError::NotFound) => 0,
                        other => other?,
                    };
                    let end = size + data.len();
                    buffer.get_mut(size..end).ok_or(FsError::TooBig)?.copy_from_slice(data);
                    fs.write(name, &buffer[..end])?;
                }
            }
            op::FS_DELETE => fs.delete(bytes)?,
            _ => answer.kind = status::BAD_REQUEST,
        }
        Ok(answer)
    }
}

fn main(_: &[u8]) {
    let mut server = Server { fs: None };
    let mut msg = Message::EMPTY;
    loop {
        if let Ok(Event::Request(client)) = recv(&mut msg, FOREVER) {
            let answer = server.handle(&msg).unwrap_or_else(|e| Message::new(code(e), b""));
            reply(client, &answer);
        }
    }
}
