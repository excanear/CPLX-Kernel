//! Leitor de ELF de 64 bits para RISC-V, só com o necessário para carregar programas.

pub const PAGE: usize = 4096;

#[derive(Debug, PartialEq, Eq)]
pub struct BadElf;

#[derive(Debug)]
pub struct Segment<'a> {
    pub vaddr: usize,
    pub mem_size: usize,
    pub data: &'a [u8],
    pub write: bool,
    pub exec: bool,
}

#[derive(Debug)]
pub struct Elf<'a> {
    file: &'a [u8],
    pub entry: usize,
    table: usize,
    count: usize,
    limit: usize,
}

fn num(file: &[u8], at: usize, size: usize) -> Result<usize, BadElf> {
    let bytes = at.checked_add(size).and_then(|end| file.get(at..end)).ok_or(BadElf)?;
    let value = bytes.iter().rev().fold(0u64, |acc, b| acc << 8 | *b as u64);
    usize::try_from(value).map_err(|_| BadElf)
}

impl<'a> Elf<'a> {
    /// Valida o cabeçalho. Nenhum segmento pode passar de `limit`.
    pub fn parse(file: &'a [u8], limit: usize) -> Result<Elf<'a>, BadElf> {
        // ELF, 64 bits, little-endian; executável (2) para RISC-V (243).
        if file.get(..6) != Some(b"\x7fELF\x02\x01")
            || num(file, 16, 2)? != 2
            || num(file, 18, 2)? != 243
            || num(file, 54, 2)? != 56
        {
            return Err(BadElf);
        }
        let elf = Elf { file, entry: num(file, 24, 8)?, table: num(file, 32, 8)?, count: num(file, 56, 2)?, limit };
        let mut entry_ok = false;
        for segment in elf.segments() {
            let s = segment?;
            entry_ok |= s.exec && (s.vaddr..s.vaddr + s.mem_size).contains(&elf.entry);
        }
        if entry_ok {
            Ok(elf)
        } else {
            Err(BadElf)
        }
    }

    /// Segmentos a carregar.
    pub fn segments(&self) -> impl Iterator<Item = Result<Segment<'a>, BadElf>> + '_ {
        (0..self.count).filter_map(|i| self.segment(i).transpose())
    }

    fn segment(&self, index: usize) -> Result<Option<Segment<'a>>, BadElf> {
        let at = self.table.checked_add(index * 56).ok_or(BadElf)?;
        if num(self.file, at, 4)? != 1 {
            return Ok(None);
        }
        let flags = num(self.file, at + 4, 4)?;
        let offset = num(self.file, at + 8, 8)?;
        let vaddr = num(self.file, at + 16, 8)?;
        let file_size = num(self.file, at + 32, 8)?;
        let mem_size = num(self.file, at + 40, 8)?;
        if mem_size == 0 {
            return Ok(None);
        }
        let (exec, write) = (flags & 1 != 0, flags & 2 != 0);
        let end = vaddr.checked_add(mem_size).ok_or(BadElf)?;
        // A página 0 fica sempre livre, para que ponteiro nulo seja erro.
        // Memória gravável e executável ao mesmo tempo é recusada.
        if vaddr % PAGE != 0 || vaddr == 0 || end > self.limit || file_size > mem_size || (exec && write) {
            return Err(BadElf);
        }
        let data = offset.checked_add(file_size).and_then(|e| self.file.get(offset..e)).ok_or(BadElf)?;
        Ok(Some(Segment { vaddr, mem_size, data, write, exec }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: usize = 0x4000_0000;

    fn sample(vaddr: u64, flags: u32, file_size: u64, mem_size: u64) -> Vec<u8> {
        let mut f = vec![0u8; 64 + 56];
        f[..6].copy_from_slice(b"\x7fELF\x02\x01");
        f[16] = 2;
        f[18] = 243;
        f[24..32].copy_from_slice(&0x10000u64.to_le_bytes());
        f[32] = 64;
        f[54] = 56;
        f[56] = 1;
        f[64] = 1;
        f[68..72].copy_from_slice(&flags.to_le_bytes());
        f[72..80].copy_from_slice(&120u64.to_le_bytes());
        f[80..88].copy_from_slice(&vaddr.to_le_bytes());
        f[96..104].copy_from_slice(&file_size.to_le_bytes());
        f[104..112].copy_from_slice(&mem_size.to_le_bytes());
        f.extend_from_slice(&[7u8; 16]);
        f
    }

    #[test]
    fn le_um_segmento() {
        let f = sample(0x10000, 5, 16, 5000);
        let elf = Elf::parse(&f, LIMIT).unwrap();
        let s = elf.segments().next().unwrap().unwrap();
        assert_eq!((s.vaddr, s.mem_size, s.data, s.write, s.exec), (0x10000, 5000, &[7u8; 16][..], false, true));
    }

    #[test]
    fn recusa_arquivos_invalidos() {
        let bad = [
            sample(0x10010, 5, 16, 16),           // desalinhado
            sample(0x10000, 7, 16, 16),           // gravável e executável
            sample(0x10000, 5, 17, 17),           // dados além do fim do arquivo
            sample(0x10000, 5, 16, 8),            // arquivo maior que a memória
            sample(0x10000, 5, 16, u64::MAX),     // estouro
            sample(0x10000, 5, 16, LIMIT as u64), // passa do limite
            sample(0x20000, 5, 16, 16),           // entrada fora do segmento
            sample(0x10000, 4, 16, 16),           // entrada não executável
        ];
        for (i, f) in bad.iter().enumerate() {
            assert!(Elf::parse(f, LIMIT).is_err(), "caso {i}");
        }
    }

    #[test]
    fn nunca_entra_em_panico_com_lixo() {
        let good = sample(0x10000, 5, 16, 5000);
        for cut in 0..good.len() {
            let _ = Elf::parse(&good[..cut], LIMIT);
        }
        for i in 0..good.len() {
            for v in [0u8, 1, 0x7f, 0x80, 0xff] {
                let mut f = good.clone();
                f[i] = v;
                let _ = Elf::parse(&f, LIMIT);
            }
        }
    }
}
