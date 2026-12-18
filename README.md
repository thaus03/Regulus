# Regulus
Cliente desktop em Rust para conexões SSH e RDP e transferências SCP/SFTP, inspirado no MobaXterm. O Regulus tem como alvo Windows e Linux.

A Sprint 1 permite organizar sessões SSH e RDP em pastas, buscar por nome ou host e salvar credenciais em um cofre local. O botão **Conectar** permanece desabilitado até a implementação dos protocolos.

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

## Sessões e credenciais

Use **Novo** no painel lateral ou o menu de contexto de uma pasta. Ao abrir o Regulus, crie ou desbloqueie o cofre com sua senha mestra. É possível adiar e editar sessões sem alterar credenciais. No editor, deixar a senha em branco mantém a credencial já salva.

O Regulus abre apenas uma instância por diretório de configuração. Uma segunda abertura tenta trazer a janela existente para a frente. Isso não impede ter várias sessões ou conexões para o mesmo servidor dentro do Regulus quando os protocolos forem implementados.

O Regulus guarda `sessions.toml` e `vault.bin` no diretório de configuração do sistema (Linux: `$XDG_CONFIG_HOME/regulus` ou `~/.config/regulus`; Windows: `%APPDATA%\Regulus\Regulus\config`). O TOML guarda apenas a referência à credencial, nunca a senha. Preserve os dois arquivos em backups; sem a senha mestra não há recuperação do cofre.

Lembrar a senha mestra no cofre do sistema é opcional e vem desabilitado. Para habilitar a opção, execute:

```sh
cargo run --locked --bin regulus --features regulus-ui/keyring
```

O recurso usa o Gerenciador de Credenciais do Windows ou o Secret Service via D-Bus no Linux. Se o serviço não estiver disponível, continue usando a senha mestra diretamente.

## Roadmap

- Terminal SSH integrado com as sessões salvas.
- Transferências por SFTP, com SCP para compatibilidade.
- Sessões RDP integradas, com alternativa via cliente externo.
- Encaminhamento X11 e tunelamento SSH em sprints futuras.

As decisões de arquitetura estão em [`docs/adr/`](docs/adr/). Licença [MIT](LICENSE).
