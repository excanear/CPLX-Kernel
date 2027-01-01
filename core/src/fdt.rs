//! Leitor mínimo da árvore de dispositivos (FDT) que o firmware entrega ao kernel.

#[derive(Debug, Default, PartialEq, Eq, Clone, Copy)]
pub struct Machine {
    pub ram_start: u64,
    pub ram_size: u64,
    /// Frequência do relógio, em Hz.
    pub timebase: u64,
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

fn be64(b: &[u8], at: usize) -> Option<u64> {
    Some((be32(b, at)? as u64) << 32 | be32(b, at.checked_add(4)?)? as u64)
}

fn c_str(b: &[u8], at: usize) -> Option<&[u8]> {
    let s = b.get(at..)?;
    Some(&s[..s.iter().position(|c| *c == 0)?])
}

/// Tamanho total declarado no cabeçalho, se ele for válido.
pub fn total_size(header: &[u8]) -> Option<usize> {
    (be32(header, 0)? == 0xd00d_feed).then_some(be32(header, 4)? as usize)
}

pub fn parse(blob: &[u8]) -> Option<Machine> {
    total_size(blob)?;
    let mut at = be32(blob, 8)? as usize;
    let strings = be32(blob, 12)? as usize;
    let mut machine = Machine::default();
    let mut depth = 0usize;
    let mut in_memory = false;
    loop {
        let token = be32(blob, at)?;
        at += 4;
        match token {
            1 => {
                let name = c_str(blob, at)?;
                at += (name.len() + 1).next_multiple_of(4);
                depth += 1;
                in_memory = depth == 2 && name.starts_with(b"memory@");
            }
            2 => {
                depth = depth.checked_sub(1)?;
                in_memory = false;
            }
            3 => {
                let len = be32(blob, at)? as usize;
                let name = c_str(blob, strings.checked_add(be32(blob, at + 4)? as usize)?)?;
                at += 8;
                // Endereço e tamanho de 64 bits, como em toda máquina riscv64 `virt`.
                if in_memory && name == b"reg" && len >= 16 && machine.ram_size == 0 {
                    machine.ram_start = be64(blob, at)?;
                    machine.ram_size = be64(blob, at + 8)?;
                }
                if name == b"timebase-frequency" && len == 4 {
                    machine.timebase = be32(blob, at)? as u64;
                }
                at = at.checked_add(len.checked_next_multiple_of(4)?)?;
            }
            4 => {}
            9 => return (machine.ram_size > 0 && machine.timebase > 0).then_some(machine),
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        let strings = b"reg\0timebase-frequency\0";
        let mut s: Vec<u8> = vec![];
        let word = |s: &mut Vec<u8>, v: u32| s.extend_from_slice(&v.to_be_bytes());
        let begin = |s: &mut Vec<u8>, name: &str| {
            s.extend_from_slice(&1u32.to_be_bytes());
            s.extend_from_slice(name.as_bytes());
            s.push(0);
            while !s.len().is_multiple_of(4) {
                s.push(0);
            }
        };
        begin(&mut s, "");
        begin(&mut s, "memory@80000000");
        for v in [3, 16, 0, 0, 0x8000_0000, 0, 0x0800_0000, 2] {
            word(&mut s, v);
        }
        begin(&mut s, "cpus");
        for v in [3, 4, 4, 10_000_000, 2, 2, 9] {
            word(&mut s, v);
        }
        let mut f = vec![];
        let total = 40 + s.len() + strings.len();
        for v in [0xd00d_feed, total as u32, 40, (40 + s.len()) as u32, 0, 17, 16, 0, 0, 0] {
            word(&mut f, v);
        }
        f.extend(s);
        f.extend_from_slice(strings);
        f
    }

    #[test]
    fn le_memoria_e_relogio() {
        let expected = Machine { ram_start: 0x8000_0000, ram_size: 0x0800_0000, timebase: 10_000_000 };
        assert_eq!(parse(&sample()), Some(expected));
    }

    #[test]
    fn nunca_entra_em_panico_com_lixo() {
        let good = sample();
        for cut in 0..good.len() {
            let _ = parse(&good[..cut]);
        }
        for i in 0..good.len() {
            for v in [0u8, 1, 3, 0x7f, 0xff] {
                let mut f = good.clone();
                f[i] = v;
                let _ = parse(&f);
            }
        }
    }
}
