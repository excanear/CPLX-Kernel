# CPLX-Kernel

Microkernel pequeno, escrito em Rust para RISC-V de 64 bits, que roda no QEMU.

O kernel cuida só de memória, processos, mensagens, interrupções e permissões.
O console, o disco e os arquivos são programas comuns, isolados uns dos outros.
Se um deles cai, o sistema o reinicia e continua:

```
cplx> gravar notas.txt funciona!
cplx> kill disco
[init] disco: encerrado; reiniciando em 0 ms
cplx> ler notas.txt
funciona!
cplx> falha nulo
[kernel] falha (8) caiu: acesso inválido em 0x0, pc 0x10078
falha: acesso inválido em 0x0
```

## Como usar

1. Instale o [Rust](https://rustup.rs) pelo `rustup`. A versão certa e o
   suporte a RISC-V são baixados na primeira compilação. No Windows, o
   instalador também pede as ferramentas de C++ da Microsoft.
2. Instale o QEMU:
   - Windows: `winget install SoftwareFreedomConservancy.QEMU`
   - Debian e Ubuntu: `sudo apt install qemu-system-misc opensbi`
   - macOS: `brew install qemu`
3. Na pasta do projeto:

```
cargo xtask run
```

Digite `ajuda` para ver os comandos e `desligar` para sair. Se algo travar,
`Ctrl+A` seguido de `X` fecha o QEMU. Os arquivos ficam em `disco.img`, criado
na primeira vez; para usar outro disco, `cargo xtask run caminho.img`.

Se o QEMU estiver em outro lugar, indique o executável `qemu-system-riscv64` na
variável de ambiente `QEMU`.

### Sem compilar

Para só experimentar, instale o QEMU (passo 2), baixe `cplx-kernel.elf` da
[página de versões](https://github.com/excanear/CPLX-Kernel/releases/latest) e,
na pasta do arquivo, rode:

```
qemu-img create -f raw disco.img 8M
qemu-system-riscv64 -machine virt -m 128M -display none -serial mon:stdio -global "virtio-mmio.force-legacy=false" -drive "file=disco.img,if=none,format=raw,id=d" -device "virtio-blk-device,drive=d" -kernel cplx-kernel.elf
```

A primeira linha cria o disco e só é necessária uma vez: repeti-la apaga os
arquivos. No Windows, se os comandos não forem encontrados, rode antes
`$env:PATH += ";C:\Program Files\qemu"` no PowerShell; para os acentos,
`chcp 65001`.

## Testes

```
cargo test -p cplx-core    # lógica de arquivos, ELF e memória, sem QEMU
cargo xtask test           # liga máquinas no QEMU e digita comandos nelas
```

Os testes no QEMU cobrem, entre outros: programas com defeito, programas em
loop, queda de cada serviço (inclusive do disco durante gravações), vazamento de
memória, 100 mil chamadas de sistema aleatórias, QEMU encerrado no meio de
gravações, máquina sem disco e disco com dados de outro sistema. O CI roda tudo
a cada mudança.

## Como funciona

| Pasta | Conteúdo |
|---|---|
| `kernel/` | o microkernel |
| `user/` | os programas: `init`, `console`, `disco`, `arquivos`, `eco`, `shell`, `falha`, `teste` |
| `abi/` | chamadas de sistema e mensagens, compartilhadas pelos dois lados |
| `core/` | lógica sem hardware, testável em qualquer computador |
| `xtask/` | compilação, execução e testes |

- **Mensagens.** Um programa chama uma porta e espera a resposta. A porta
  continua a mesma quando o serviço reinicia. Quem chama sabe se o pedido não
  foi entregue, e pode repetir, ou se o serviço caiu no meio.
- **Permissões.** Cada processo recebe ao nascer a lista de portas, dispositivos
  e chamadas que pode usar. O `arquivos`, por exemplo, só fala com o `disco`.
- **Memória.** Cada processo tem seu espaço de endereços. Nenhuma página aceita
  escrita e execução ao mesmo tempo, e o kernel confere todo ponteiro recebido.
- **Reinício.** O `init` reinicia um serviço na hora; se ele cai sem parar, a
  espera dobra até 5 segundos.
- **Arquivos.** Cada gravação vai para uma área livre e só depois troca a
  entrada do arquivo, com soma de verificação. Uma queda de energia deixa a
  versão antiga ou a nova, nunca uma mistura. Um disco que não está vazio nem é
  do CPLX não é alterado.

## Limites

- Roda na máquina `virt` do QEMU. Não foi testado em nenhuma placa real.
- Usa um só núcleo, mesmo que a máquina tenha mais, e até 1 GiB de memória.
- Não tem rede, vídeo, usuários, pastas nem programas carregados do disco: os
  programas vão dentro da imagem.
- Até 64 arquivos de 32 KiB.
- O driver de disco é isolado, mas confiável: a máquina não tem IOMMU, então um
  driver malicioso poderia usar o disco para alcançar a memória de outros.
- Não passou por auditoria de segurança externa. Serve para estudar,
  experimentar e servir de base; não o use para proteger dados importantes.

## Licença

[MIT](LICENSE)
