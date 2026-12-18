# Regulus
Cliente desktop em Rust para conexões SSH e RDP e transferências SCP/SFTP, inspirado no MobaXterm. O Regulus tem como alvo Windows e Linux.

A Sprint 0 fornece a janela com lista de sessões e área de abas, o modelo de configuração TOML e as interfaces iniciais dos backends. Ainda não conecta a servidores, carrega sessões do disco nem armazena credenciais.

## Requisitos

- Rust estável via [rustup](https://rustup.rs/).
- Windows: toolchain MSVC e ferramentas de compilação C++ do Visual Studio com o SDK do Windows.
- Linux: toolchain C/C++, X11 (ou XWayland) e OpenGL. No Ubuntu/Debian, instale as dependências de compilação com:

  ```sh
  sudo apt-get install build-essential pkg-config libx11-dev libxcursor-dev libxi-dev libxrandr-dev libxkbcommon-dev libgl1-mesa-dev
  ```

## Compilar e executar

```sh
cargo build --locked --workspace
cargo run --locked --bin regulus
```

## Roadmap

- Sessões salvas, terminal SSH e cofre de credenciais.
- Transferências por SFTP, com SCP para compatibilidade.
- Sessões RDP integradas, com alternativa via cliente externo.
- Encaminhamento X11 e tunelamento SSH em sprints futuras.

As decisões de arquitetura estão em [`docs/adr/`](docs/adr/). Licença [MIT](LICENSE).
