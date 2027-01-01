//! Alocador de páginas físicas. Um bit por página: 1 = livre.

/// Até 1 GiB em páginas de 4 KiB.
const WORDS: usize = 4096;
pub const MAX_FRAMES: usize = WORDS * 64;

pub struct Frames {
    bits: [u64; WORDS],
    total: usize,
    free: usize,
    hint: usize,
}

impl Default for Frames {
    fn default() -> Self {
        Self::new()
    }
}

impl Frames {
    pub const fn new() -> Frames {
        Frames { bits: [0; WORDS], total: 0, free: 0, hint: 0 }
    }

    /// Marca `range` como livre. Chamado uma vez, na inicialização.
    pub fn add(&mut self, range: core::ops::Range<usize>) {
        for i in range.start..range.end.min(MAX_FRAMES) {
            self.release(i);
            self.total += 1;
        }
    }

    pub fn alloc(&mut self) -> Option<usize> {
        for step in 0..WORDS {
            let w = (self.hint + step) % WORDS;
            if self.bits[w] != 0 {
                let bit = self.bits[w].trailing_zeros() as usize;
                self.bits[w] &= !(1 << bit);
                self.hint = w;
                self.free -= 1;
                return Some(w * 64 + bit);
            }
        }
        None
    }

    /// Devolve uma página. Devolver duas vezes é defeito do kernel e para tudo.
    pub fn release(&mut self, frame: usize) {
        let (w, mask) = (frame / 64, 1u64 << (frame % 64));
        assert!(self.bits[w] & mask == 0, "página física devolvida duas vezes");
        self.bits[w] |= mask;
        self.free += 1;
    }

    pub fn total(&self) -> usize {
        self.total
    }
    pub fn free(&self) -> usize {
        self.free
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn entrega_cada_pagina_uma_vez() {
        let mut f = Box::new(Frames::new());
        f.add(100..1100);
        let got: HashSet<_> = std::iter::from_fn(|| f.alloc()).collect();
        assert_eq!(got, (100..1100).collect());
        assert_eq!(f.free(), 0);
        got.iter().for_each(|i| f.release(*i));
        assert_eq!((f.free(), f.total()), (1000, 1000));
    }

    #[test]
    #[should_panic(expected = "duas vezes")]
    fn detecta_devolucao_dupla() {
        let mut f = Box::new(Frames::new());
        f.add(0..10);
        f.release(3);
    }
}
