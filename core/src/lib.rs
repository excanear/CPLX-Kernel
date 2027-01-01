//! Lógica sem dependência de hardware, testada no computador de desenvolvimento.
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

pub mod elf;
pub mod fdt;
pub mod frames;
pub mod fs;
