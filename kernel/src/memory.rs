//! Páginas físicas e espaços de endereços (Sv39).
//!
//! Mapa virtual de cada processo:
//! - `0 .. USER_END`: memória do processo;
//! - `0x8000_0000 ..`: RAM, igual ao endereço físico, só para o kernel;
//! - `MMIO_WINDOW ..`: dispositivos, só para o kernel.

use crate::arch;
use crate::plic::MMIO_WINDOW;
use cplx_abi::Error;
use cplx_core::{fdt::Machine, frames::Frames};

pub const PAGE: usize = 4096;
/// Fim da memória de um processo (1 GiB: uma entrada da raiz).
pub const USER_END: usize = 1 << 30;
const RAM: usize = 0x8000_0000;
const MAX_RAM: usize = 1 << 30;
const BIG_PAGE: usize = 2 << 20;

const VALID: usize = 1;
pub const READ: usize = 2;
pub const WRITE: usize = 4;
pub const EXEC: usize = 8;
const USER: usize = 16;
const GLOBAL: usize = 32;
/// "Acessada" e "modificada" já ligadas, para o hardware não precisar marcá-las.
const ACCESSED_DIRTY: usize = 64 | 128;
/// Bit livre para o software: a página é de dispositivo, não deve ser devolvida.
const DEVICE: usize = 256;

type Table = [usize; 512];

extern "C" {
    static __rodata_start: u8;
    static __data_start: u8;
    static __guard: u8;
    static __kernel_end: u8;
}

fn table(pa: usize) -> &'static mut Table {
    debug_assert!(pa.is_multiple_of(PAGE) && pa >= RAM);
    // SAFETY: `pa` é uma página de tabela, alocada por este módulo e acessível
    // pelo mesmo endereço. Nenhuma função guarda duas referências à mesma tabela.
    unsafe { &mut *(pa as *mut Table) }
}

/// Conteúdo de uma página física que pertence a um processo.
pub fn page_bytes(pa: usize) -> &'static mut [u8] {
    debug_assert!(pa.is_multiple_of(PAGE) && pa >= RAM);
    // SAFETY: páginas de processo nunca se sobrepõem à memória do kernel, e as
    // referências são usadas e descartadas uma por vez.
    unsafe { core::slice::from_raw_parts_mut(pa as *mut u8, PAGE) }
}

const fn leaf(pa: usize, flags: usize) -> usize {
    (pa >> 12 << 10) | flags | VALID | ACCESSED_DIRTY
}
const fn branch(pa: usize) -> usize {
    (pa >> 12 << 10) | VALID
}
const fn address(entry: usize) -> usize {
    (entry >> 10 & ((1 << 44) - 1)) << 12
}

pub struct Memory {
    frames: Frames,
    /// Tabela de nível 1 que mapeia a RAM, compartilhada por todos os processos.
    kernel_table: usize,
    kernel_root: usize,
}

impl Memory {
    pub const fn new() -> Memory {
        Memory { frames: Frames::new(), kernel_table: 0, kernel_root: 0 }
    }

    pub fn init(&mut self, machine: &Machine) {
        assert!(machine.ram_start as usize == RAM, "a RAM deveria começar em {RAM:#x}");
        let ram = (machine.ram_size as usize).min(MAX_RAM) / BIG_PAGE * BIG_PAGE;
        let [rodata, data, guard, end] = {
            [&raw const __rodata_start, &raw const __data_start, &raw const __guard, &raw const __kernel_end]
                .map(|p| p as usize)
        };
        let kernel_end = end.next_multiple_of(PAGE) - RAM;
        assert!(kernel_end + BIG_PAGE < ram, "memória insuficiente");
        self.frames.add(kernel_end / PAGE..ram / PAGE);

        let level1 = self.alloc().unwrap();
        let first = 0x8020_0000;
        for big in (first..RAM + ram).step_by(BIG_PAGE) {
            let slot = &mut table(level1)[(big - RAM) / BIG_PAGE];
            if big >= RAM + kernel_end {
                *slot = leaf(big, READ | WRITE | GLOBAL);
                continue;
            }
            // Na imagem do kernel: código só executa, constantes só leem.
            let level0 = self.alloc().unwrap();
            for (i, entry) in table(level0).iter_mut().enumerate() {
                let pa = big + i * PAGE;
                *entry = match pa {
                    _ if pa < rodata => leaf(pa, READ | EXEC | GLOBAL),
                    _ if pa < data => leaf(pa, READ | GLOBAL),
                    _ if pa == guard => 0,
                    _ => leaf(pa, READ | WRITE | GLOBAL),
                };
            }
            *slot = branch(level0);
        }
        self.kernel_table = level1;
        self.kernel_root = self.new_space().unwrap();
        self.activate_kernel();
    }

    /// Página física zerada.
    pub fn alloc(&mut self) -> Result<usize, Error> {
        let pa = RAM + self.frames.alloc().ok_or(Error::NoResources)? * PAGE;
        page_bytes(pa).fill(0);
        Ok(pa)
    }
    pub fn free(&mut self, pa: usize) {
        self.frames.release((pa - RAM) / PAGE);
    }
    pub fn total_pages(&self) -> usize {
        self.frames.total()
    }
    pub fn free_pages(&self) -> usize {
        self.frames.free()
    }

    pub fn new_space(&mut self) -> Result<usize, Error> {
        let root = self.alloc()?;
        table(root)[RAM >> 30] = branch(self.kernel_table);
        table(root)[MMIO_WINDOW >> 30 & 511] = leaf(0, READ | WRITE | GLOBAL);
        Ok(root)
    }

    pub fn activate_kernel(&self) {
        // SAFETY: `kernel_root` foi criada por `new_space`.
        unsafe { arch::activate(self.kernel_root) };
    }

    /// Mapeia uma página do processo. Falha se o endereço já estiver em uso.
    fn map_entry(&mut self, root: usize, va: usize, entry: usize) -> Result<(), Error> {
        if !va.is_multiple_of(PAGE) || va >= USER_END {
            return Err(Error::Invalid);
        }
        let mut at = root;
        for level in [2, 1] {
            let slot = &mut table(at)[va >> (12 + 9 * level) & 511];
            if *slot == 0 {
                *slot = branch(self.alloc()?);
            }
            at = address(*slot);
        }
        let slot = &mut table(at)[va >> 12 & 511];
        if *slot != 0 {
            return Err(Error::Invalid);
        }
        *slot = entry;
        Ok(())
    }

    /// Aloca e mapeia uma página para o processo; devolve o endereço físico.
    pub fn map_new(&mut self, root: usize, va: usize, flags: usize) -> Result<usize, Error> {
        let pa = self.alloc()?;
        self.map_entry(root, va, leaf(pa, flags | USER)).inspect_err(|_| self.free(pa))?;
        Ok(pa)
    }

    pub fn map_device(&mut self, root: usize, va: usize, pa: usize) -> Result<(), Error> {
        self.map_entry(root, va, leaf(pa, READ | WRITE | USER | DEVICE))
    }

    /// Devolve toda a memória de um processo. A tabela não pode estar ativa.
    pub fn free_space(&mut self, root: usize) {
        for top in table(root)[..USER_END >> 30].iter().filter(|e| **e != 0) {
            for middle in table(address(*top)).iter().filter(|e| **e != 0) {
                for page in table(address(*middle)).iter().filter(|e| **e != 0 && **e & DEVICE == 0) {
                    self.free(address(*page));
                }
                self.free(address(*middle));
            }
            self.free(address(*top));
        }
        self.free(root);
    }
}

/// Endereço físico de `va`, se o processo tiver a permissão `need` nela.
fn translate(root: usize, va: usize, need: usize) -> Result<usize, Error> {
    if va >= USER_END {
        return Err(Error::BadPointer);
    }
    let mut at = root;
    for level in [2, 1] {
        let entry = table(at)[va >> (12 + 9 * level) & 511];
        if entry & VALID == 0 {
            return Err(Error::BadPointer);
        }
        at = address(entry);
    }
    let entry = table(at)[va >> 12 & 511];
    let need = need | VALID | USER;
    // Registradores de dispositivo não servem como buffer.
    if entry & need != need || entry & DEVICE != 0 {
        return Err(Error::BadPointer);
    }
    Ok(address(entry) + va % PAGE)
}

/// Percorre `[va, va + len)` página a página, com o endereço físico de cada trecho.
fn each_page(
    root: usize,
    va: usize,
    len: usize,
    need: usize,
    mut f: impl FnMut(usize, core::ops::Range<usize>),
) -> Result<(), Error> {
    va.checked_add(len).ok_or(Error::BadPointer)?;
    let mut done = 0;
    while done < len {
        let pa = translate(root, va + done, need)?;
        let n = (PAGE - pa % PAGE).min(len - done);
        f(pa, done..done + n);
        done += n;
    }
    Ok(())
}

pub fn check_writable(root: usize, va: usize, len: usize) -> Result<(), Error> {
    each_page(root, va, len, WRITE, |_, _| {})
}

pub fn copy_in(root: usize, va: usize, out: &mut [u8]) -> Result<(), Error> {
    each_page(root, va, out.len(), READ, |pa, part| {
        let n = part.len();
        out[part].copy_from_slice(&page_bytes(pa / PAGE * PAGE)[pa % PAGE..][..n]);
    })
}

pub fn copy_out(root: usize, va: usize, data: &[u8]) -> Result<(), Error> {
    each_page(root, va, data.len(), WRITE, |pa, part| {
        let n = part.len();
        page_bytes(pa / PAGE * PAGE)[pa % PAGE..][..n].copy_from_slice(&data[part]);
    })
}
