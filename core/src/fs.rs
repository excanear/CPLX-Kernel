//! CPLXFS: sistema de arquivos pequeno e resistente a queda de energia.
//!
//! Cada arquivo tem um setor de entrada e **duas** áreas de dados. Gravar
//! escreve na área fora de uso, descarrega o cache do disco e só então troca a
//! entrada, que cabe em um setor. Uma queda no meio deixa o conteúdo antigo ou o
//! novo, nunca uma mistura (supondo que o disco grave cada setor por inteiro).

pub const SECTOR: usize = 512;
pub type Sector = [u8; SECTOR];

pub const MAX_FILES: usize = 64;
pub const MAX_NAME: usize = 48;
const AREA_SECTORS: usize = 64;
pub const MAX_SIZE: usize = AREA_SECTORS * SECTOR;
const FIRST_ENTRY: u64 = 1;
const FIRST_DATA: u64 = 128;
/// Menor disco aceito, em setores.
pub const MIN_SECTORS: u64 = FIRST_DATA + (MAX_FILES * 2 * AREA_SECTORS) as u64;

const MAGIC: &[u8; 8] = b"CPLXFS1\0";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FsError {
    /// O disco falhou.
    Io,
    NoDisk,
    /// O disco tem dados que não são do CPLXFS. Nada é gravado nele.
    Foreign,
    TooSmall,
    NotFound,
    BadName,
    TooBig,
    Full,
    /// A soma de verificação não confere.
    Corrupt,
}

pub trait Disk {
    fn sectors(&mut self) -> Result<u64, FsError>;
    fn read(&mut self, lba: u64, out: &mut Sector) -> Result<(), FsError>;
    fn write(&mut self, lba: u64, data: &Sector) -> Result<(), FsError>;
    fn flush(&mut self) -> Result<(), FsError>;
}

pub fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |mut crc, byte| {
        crc ^= *byte as u32;
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
        crc
    })
}

pub fn valid_name(name: &[u8]) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && core::str::from_utf8(name).is_ok_and(|s| !s.chars().any(|c| c.is_control() || c.is_whitespace() || c == '/'))
}

#[derive(Clone, Copy, Debug)]
pub struct Entry {
    name: [u8; MAX_NAME],
    name_len: usize,
    pub size: usize,
    area: u64,
    data_crc: u32,
}

impl Entry {
    pub fn name(&self) -> &[u8] {
        &self.name[..self.name_len]
    }

    // 0: marca, 1: área, 2: tamanho do nome, 4: tamanho, 8: CRC dos dados,
    // 16: nome, 508: CRC do setor.
    fn encode(&self) -> Sector {
        let mut s = [0; SECTOR];
        s[0] = b'F';
        s[1] = self.area as u8;
        s[2] = self.name_len as u8;
        s[4..8].copy_from_slice(&(self.size as u32).to_le_bytes());
        s[8..12].copy_from_slice(&self.data_crc.to_le_bytes());
        s[16..16 + MAX_NAME].copy_from_slice(&self.name);
        seal(&mut s);
        s
    }

    /// `None` para uma entrada livre (setor todo zerado).
    fn decode(s: &Sector) -> Result<Option<Entry>, FsError> {
        if s.iter().all(|b| *b == 0) {
            return Ok(None);
        }
        let mut name = [0; MAX_NAME];
        name.copy_from_slice(&s[16..16 + MAX_NAME]);
        let e =
            Entry { name, name_len: s[2] as usize, size: word(s, 4) as usize, area: s[1] as u64, data_crc: word(s, 8) };
        if !sealed(s) || s[0] != b'F' || e.area > 1 || e.name_len > MAX_NAME || e.size > MAX_SIZE {
            return Err(FsError::Corrupt);
        }
        Ok(Some(e))
    }
}

fn word(s: &Sector, at: usize) -> u32 {
    u32::from_le_bytes([s[at], s[at + 1], s[at + 2], s[at + 3]])
}
fn seal(s: &mut Sector) {
    let crc = crc32(&s[..508]);
    s[508..].copy_from_slice(&crc.to_le_bytes());
}
fn sealed(s: &Sector) -> bool {
    word(s, 508) == crc32(&s[..508])
}

pub struct Fs<D: Disk> {
    disk: D,
}

impl<D: Disk> Fs<D> {
    /// Abre o disco. Só formata quando o primeiro setor está todo zerado.
    pub fn mount(mut disk: D) -> Result<Fs<D>, FsError> {
        if disk.sectors()? < MIN_SECTORS {
            return Err(FsError::TooSmall);
        }
        let mut s = [0; SECTOR];
        disk.read(0, &mut s)?;
        if s.iter().all(|b| *b == 0) {
            for i in 0..MAX_FILES as u64 {
                disk.write(FIRST_ENTRY + i, &[0; SECTOR])?;
            }
            disk.flush()?;
            s[..8].copy_from_slice(MAGIC);
            seal(&mut s);
            disk.write(0, &s)?;
            disk.flush()?;
        } else if &s[..8] != MAGIC {
            return Err(FsError::Foreign);
        } else if !sealed(&s) {
            return Err(FsError::Corrupt);
        }
        Ok(Fs { disk })
    }

    /// Entrada na posição `index`; `None` se estiver livre.
    pub fn entry(&mut self, index: usize) -> Result<Option<Entry>, FsError> {
        let mut s = [0; SECTOR];
        self.disk.read(FIRST_ENTRY + index as u64, &mut s)?;
        Entry::decode(&s)
    }

    fn find(&mut self, name: &[u8]) -> Result<(usize, Entry), FsError> {
        if !valid_name(name) {
            return Err(FsError::BadName);
        }
        let mut damaged = false;
        for i in 0..MAX_FILES {
            match self.entry(i) {
                Ok(Some(e)) if e.name() == name => return Ok((i, e)),
                Ok(_) => {}
                Err(FsError::Corrupt) => damaged = true,
                Err(e) => return Err(e),
            }
        }
        // Com uma entrada danificada não dá para afirmar que o arquivo não existe.
        Err(if damaged { FsError::Corrupt } else { FsError::NotFound })
    }

    fn first_free(&mut self) -> Result<usize, FsError> {
        for i in 0..MAX_FILES {
            match self.entry(i) {
                Ok(None) => return Ok(i),
                Ok(Some(_)) | Err(FsError::Corrupt) => {}
                Err(e) => return Err(e),
            }
        }
        Err(FsError::Full)
    }

    fn area(index: usize, area: u64) -> u64 {
        FIRST_DATA + (index as u64 * 2 + area) * AREA_SECTORS as u64
    }

    /// Lê o arquivo inteiro para `out`, confere a soma e devolve o tamanho.
    pub fn read(&mut self, name: &[u8], out: &mut [u8; MAX_SIZE]) -> Result<usize, FsError> {
        let (index, e) = self.find(name)?;
        let base = Self::area(index, e.area);
        for (i, chunk) in out[..e.size].chunks_mut(SECTOR).enumerate() {
            let mut s = [0; SECTOR];
            self.disk.read(base + i as u64, &mut s)?;
            chunk.copy_from_slice(&s[..chunk.len()]);
        }
        if crc32(&out[..e.size]) != e.data_crc {
            return Err(FsError::Corrupt);
        }
        Ok(e.size)
    }

    /// Cria ou substitui o arquivo, de uma vez só.
    pub fn write(&mut self, name: &[u8], data: &[u8]) -> Result<(), FsError> {
        if data.len() > MAX_SIZE {
            return Err(FsError::TooBig);
        }
        let (index, area) = match self.find(name) {
            Ok((i, e)) => (i, 1 - e.area),
            Err(FsError::NotFound) => (self.first_free()?, 0),
            Err(e) => return Err(e),
        };
        let base = Self::area(index, area);
        for (i, chunk) in data.chunks(SECTOR).enumerate() {
            let mut s = [0; SECTOR];
            s[..chunk.len()].copy_from_slice(chunk);
            self.disk.write(base + i as u64, &s)?;
        }
        self.disk.flush()?;
        let mut e = Entry { name: [0; MAX_NAME], name_len: name.len(), size: data.len(), area, data_crc: crc32(data) };
        e.name[..name.len()].copy_from_slice(name);
        self.disk.write(FIRST_ENTRY + index as u64, &e.encode())?;
        self.disk.flush()
    }

    pub fn delete(&mut self, name: &[u8]) -> Result<(), FsError> {
        let (index, _) = self.find(name)?;
        self.disk.write(FIRST_ENTRY + index as u64, &[0; SECTOR])?;
        self.disk.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Disco em memória que "perde a energia" depois de `budget` gravações.
    #[derive(Clone)]
    struct Ram {
        data: Vec<Sector>,
        budget: usize,
    }
    impl Ram {
        fn new() -> Ram {
            Ram { data: vec![[0; SECTOR]; MIN_SECTORS as usize], budget: usize::MAX }
        }
    }
    impl Disk for &mut Ram {
        fn sectors(&mut self) -> Result<u64, FsError> {
            Ok(self.data.len() as u64)
        }
        fn read(&mut self, lba: u64, out: &mut Sector) -> Result<(), FsError> {
            *out = self.data[lba as usize];
            Ok(())
        }
        fn write(&mut self, lba: u64, data: &Sector) -> Result<(), FsError> {
            if self.budget == 0 {
                return Err(FsError::Io);
            }
            self.budget -= 1;
            self.data[lba as usize] = *data;
            Ok(())
        }
        fn flush(&mut self) -> Result<(), FsError> {
            Ok(())
        }
    }

    fn read(ram: &mut Ram, name: &[u8]) -> Result<Vec<u8>, FsError> {
        let mut buf = Box::new([0; MAX_SIZE]);
        let n = Fs::mount(ram)?.read(name, &mut buf)?;
        Ok(buf[..n].to_vec())
    }

    #[test]
    fn crc_conhecido() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn grava_le_substitui_e_apaga() {
        let mut ram = Ram::new();
        for size in [0, 1, 511, 512, 513, MAX_SIZE] {
            let data: Vec<u8> = (0..size).map(|i| (i * 7 + size) as u8).collect();
            Fs::mount(&mut ram).unwrap().write(b"a.txt", &data).unwrap();
            assert_eq!(read(&mut ram, b"a.txt").unwrap(), data);
        }
        Fs::mount(&mut ram).unwrap().delete(b"a.txt").unwrap();
        assert_eq!(read(&mut ram, b"a.txt"), Err(FsError::NotFound));
    }

    #[test]
    fn respeita_os_limites() {
        let mut ram = Ram::new();
        let mut fs = Fs::mount(&mut ram).unwrap();
        assert_eq!(fs.write(b"x", &vec![0; MAX_SIZE + 1]), Err(FsError::TooBig));
        for bad in [&b""[..], b"a b", b"a/b", b"a\x1b", b"\xff", &[b'a'; MAX_NAME + 1]] {
            assert_eq!(fs.write(bad, b""), Err(FsError::BadName));
        }
        for i in 0..MAX_FILES {
            fs.write(format!("f{i}").as_bytes(), &[i as u8]).unwrap();
        }
        assert_eq!(fs.write(b"mais-um", b""), Err(FsError::Full));
        for i in 0..MAX_FILES {
            assert_eq!(read(&mut ram, format!("f{i}").as_bytes()).unwrap(), [i as u8]);
        }
    }

    #[test]
    fn nao_formata_disco_de_outro_sistema() {
        let mut ram = Ram::new();
        ram.data[0][510] = 0x55;
        let before = ram.data.clone();
        assert_eq!(Fs::mount(&mut ram).err(), Some(FsError::Foreign));
        assert!(ram.data == before);
    }

    #[test]
    fn queda_em_qualquer_ponto_preserva_o_antigo_ou_o_novo() {
        let (old, new) = (vec![1u8; 3000], vec![2u8; 5000]);
        let mut base = Ram::new();
        Fs::mount(&mut base).unwrap().write(b"f", &old).unwrap();
        let mut seen = [false; 2];
        for budget in 0..=11 {
            let mut ram = Ram { budget, ..base.clone() };
            let done = Fs::mount(&mut ram).unwrap().write(b"f", &new).is_ok();
            ram.budget = usize::MAX;
            let now = read(&mut ram, b"f").unwrap();
            assert!(now == old || now == new, "mistura após {budget} gravações");
            assert_eq!(done, now == new);
            seen[done as usize] = true;
        }
        assert_eq!(seen, [true; 2]);
    }

    #[test]
    fn queda_durante_a_formatacao_permite_tentar_de_novo() {
        for budget in 0..=MAX_FILES {
            let mut ram = Ram { budget, ..Ram::new() };
            assert!(Fs::mount(&mut ram).is_err());
            ram.budget = usize::MAX;
            Fs::mount(&mut ram).unwrap().write(b"f", b"ok").unwrap();
        }
    }

    #[test]
    fn detecta_dados_e_entradas_danificados() {
        let mut ram = Ram::new();
        Fs::mount(&mut ram).unwrap().write(b"f", b"conteudo").unwrap();
        let mut a = ram.clone();
        a.data[FIRST_DATA as usize][0] ^= 1;
        assert_eq!(read(&mut a, b"f"), Err(FsError::Corrupt));
        let mut b = ram.clone();
        b.data[FIRST_ENTRY as usize][20] ^= 1;
        assert_eq!(read(&mut b, b"f"), Err(FsError::Corrupt));
    }
}
