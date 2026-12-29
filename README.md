# Regulus
Cliente desktop em Rust para conexões SSH e RDP e transferências SFTP, inspirado no MobaXterm. O Regulus tem como alvo Windows e Linux.

Organize sessões SSH e RDP em pastas, busque por nome ou host e guarde senhas em um cofre local. SSH e RDP funcionam em abas.

## Instalar uma versão

Baixe o pacote x86-64 e o arquivo `SHA256SUMS` na página de [Releases](https://github.com/thaus03/Regulus/releases). Os pacotes oficiais não incluem o SCP legado nem são assinados.

- **Windows:** abra `Regulus-<versão>-x86_64.msi`. No Windows desktop, o MSI instala normalmente só para o usuário atual, sem exigir administrador. Abra o Regulus pelo menu Iniciar.
  - **Windows Server:** a política padrão do Windows Installer bloqueia a instalação de pacotes não gerenciados por usuários comuns, mesmo quando o MSI é por usuário. Nesse caso, o erro é **1625** (“proibido pela política do sistema”). Peça a um administrador para distribuir o MSI ou instalá-lo com elevação. Em um prompt de comando aberto como administrador, execute `msiexec /i "Regulus-0.2.0-x86_64.msi"`, ajustando o nome do arquivo à versão baixada.
- **Windows portátil:** extraia `Regulus-<versão>-x86_64-portable.zip` para uma pasta gravável e abra `regulus.exe`. O arquivo `portable` ao lado do executável faz o Regulus guardar seus dados em `.\data`, sem lembrar a senha mestra no cofre do sistema. Para levar os dados a outro local, feche o Regulus e mova a pasta inteira. Os dados da instalação MSI ficam separados.
- **Debian/Ubuntu:** execute `sudo apt install ./regulus_<versão>-1_amd64.deb`. O Regulus fica disponível no menu de aplicativos.
- **Linux (AppImage):** conceda permissão com `chmod +x Regulus-<versão>-x86_64.AppImage` e execute o arquivo. Se o sistema não tiver FUSE 2, execute com `--appimage-extract-and-run`.

Os pacotes Linux são compilados no Ubuntu 22.04 e exigem um ambiente gráfico com X11 ou XWayland.
O AppImage usa as bibliotecas X11, Wayland e OpenGL/EGL do ambiente gráfico. O Vulkan é opcional; mantenha os drivers gráficos do sistema instalados.
Para usar o seletor de arquivos da importação do MobaXterm no Linux, tenha um portal de arquivos do seu ambiente gráfico ou o Zenity. Também é possível arrastar o arquivo ou informar o caminho.

Antes de instalar, compare o SHA-256 do pacote com a linha do mesmo arquivo em `SHA256SUMS`:

```powershell
Get-FileHash -Algorithm SHA256 .\Regulus-0.2.0-x86_64.msi
```

```sh
sha256sum ./regulus_0.2.0-1_amd64.deb
# Ou, para o AppImage:
sha256sum ./Regulus-0.2.0-x86_64.AppImage
```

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

No menu **Aparência**, escolha **Sistema**, **Claro** ou **Escuro**. A preferência é salva separadamente das sessões e do cofre. O menu **Atalhos** lista os comandos locais: **Ctrl+Shift+F** busca sessões, **Ctrl+Shift+N** cria uma sessão e **Ctrl+Shift+Seta direita** seleciona a próxima aba. Esses atalhos não interceptam a entrada de uma sessão remota em foco nem funcionam com um diálogo modal aberto.

Use **Novo** no painel lateral ou o menu de contexto de uma pasta. Ao abrir o Regulus, crie ou desbloqueie o cofre com sua senha mestra. É possível adiar e editar sessões sem alterar credenciais. No editor, deixar a senha em branco mantém a credencial já salva.

O Regulus abre apenas uma instância por diretório de configuração. Uma segunda abertura tenta trazer a janela existente para a frente. É possível abrir várias abas SSH para a mesma sessão.

O Regulus guarda `sessions.toml` e `vault.bin` no diretório de configuração do sistema (Linux: `$XDG_CONFIG_HOME/regulus` ou `~/.config/regulus`; Windows: `%APPDATA%\Regulus\Regulus\config`). O TOML guarda apenas a referência à credencial, nunca a senha. Preserve os dois arquivos em backups; sem a senha mestra não há recuperação do cofre.

Em **Cofre → Credenciais**, cadastre uma senha compartilhada e selecione **Usar credencial…** nos hosts SSH ou RDP. A edição vale para as próximas conexões, inclusive para saltos SSH. A exclusão de uma credencial em uso é bloqueada por padrão; se você a permitir em **Configurações → Segurança**, os hosts afetados passam a pedir a senha ao conectar.

Na primeira gravação de uma credencial compartilhada em um cofre antigo, o Regulus guarda o cofre anterior criptografado em `vault.v1.bak`, ao lado de `vault.bin`. Essa cópia usa a senha mestra vigente na conversão e não é atualizada depois, nem quando a senha mestra muda.
Se você restaurar um cofre v1 e converter uma versão diferente dele, a nova cópia recebe um número, como `vault.v1.1.bak`, sem sobrescrever a anterior.

Lembrar a senha mestra no cofre do sistema é opcional e vem desabilitado. Para habilitar a opção, execute:

```sh
cargo run --locked --bin regulus --features regulus-ui/keyring
```

O recurso usa o Gerenciador de Credenciais do Windows ou o Secret Service via D-Bus no Linux. Se o serviço não estiver disponível, continue usando a senha mestra diretamente.

## Terminal SSH

Selecione uma sessão SSH e clique em **Conectar** ou dê duplo clique na árvore. Arraste para selecionar texto e use os atalhos de copiar e colar do sistema; com o terminal em foco e sem seleção, Ctrl+C envia a interrupção ao shell. Se a conexão cair, use **Reconectar** na aba. O keepalive é configurável por sessão (30 segundos por padrão, 0 desativa).

Use a senha salva no cofre desbloqueado, uma chave privada local ou um agente SSH. A frase secreta de uma chave criptografada é pedida ao conectar e não é gravada. O agente usa `SSH_AUTH_SOCK` no Linux; no Windows, tenta o pipe do OpenSSH (ou o definido por `SSH_AUTH_SOCK`) e recorre ao Pageant se não conseguir abri-lo.

O Regulus lê `~/.ssh/known_hosts` sem alterá-lo. Para um host novo, compare o fingerprint SHA256 com uma fonte confiável antes de aceitar. **Aceitar sempre** grava o host em `known_hosts` no diretório do Regulus; **Aceitar uma vez** vale só para a conexão atual. Uma chave diferente ou revogada bloqueia a conexão. Certificados de host ainda não são suportados.

## Arquivos por SSH

O painel **Arquivos** da aba SSH usa a mesma conexão autenticada do terminal. Dê duplo clique em uma pasta para navegar ou digite um caminho remoto e pressione Enter. Use o menu de cada item para renomear, baixar ou apagar (com confirmação); somente pastas vazias podem ser apagadas.

Arraste arquivos do gerenciador de arquivos com o painel aberto e confirme o destino no painel, ou use **Enviar…** e **Baixar…** para indicar os caminhos. A fila mostra progresso e permite cancelar cada transferência. Por padrão, o Regulus usa apenas SFTP sobre SSH para transferir arquivos individuais, sem sobrescrever o destino.

O SCP legado não é compilado por padrão porque depende da execução de comandos no shell remoto. Para compatibilidade com um servidor sem SFTP, compile com `cargo build --features scp` e selecione **SCP (compatibilidade)** no diálogo de transferência. Não há fallback automático. Um envio por SCP pode sobrescrever o destino ou deixar um arquivo parcial se for interrompido.

### Teste local com OpenSSH (Linux)

Instale `openssh-server` e `openssh-client`. O OpenSSH pode exigir que `/run/sshd` exista, com proprietário root. Rode como usuário local não bloqueado, com permissão para iniciar o `sshd` de teste via `sudo -n`: só o daemon precisa de privilégio para abrir o PTY e registrar a sessão.

```sh
cargo test --locked -p regulus-ssh --test openssh -- --ignored
```

O teste gera chaves descartáveis e inicia um `sshd` isolado em uma porta alta do loopback. Cobre shell e PTY, verificação de host, navegação, operações de arquivos e transferências por SFTP na mesma conexão. Não usa o serviço SSH do sistema nem altera as chaves do usuário.

Acrescente `--features scp` antes de `-- --ignored` para cobrir também o SCP.

## Área de trabalho RDP

Crie uma sessão **RDP** com usuário, senha no cofre e domínio, se necessário. Desbloqueie o cofre e clique em **Conectar** ou dê duplo clique na sessão. O cliente integrado exige **TLS com NLA/CredSSP**; não recua para TLS sem NLA nem para RDP legado.

Na primeira conexão, compare o fingerprint **SHA-256** do certificado com uma fonte confiável. **Aceitar uma vez** vale para aquela conexão; **Aceitar sempre** fixa o certificado para o host e a porta em `rdp-certs.toml`, no perfil do Regulus. Um certificado diferente bloqueia a conexão sem opção de ignorar o alerta.

Clique na área remota para enviar teclado e mouse. O tamanho da aba determina a resolução solicitada; sem suporte ao canal de ajuste, o Regulus reconecta com a nova resolução, desde que o cofre esteja desbloqueado. Texto copiado no remoto chega à área de transferência local quando a aba está ativa. Para enviar texto local, use o atalho de colar ou **Enviar área de transferência**.

**Abrir no cliente do sistema** lança o mstsc no Windows ou um cliente FreeRDP no Linux. O cliente externo aplica sua própria política de confiança e não lê `rdp-certs.toml`. A senha do cofre não é repassada: o mstsc solicita as credenciais, e o FreeRDP as lê da entrada padrão (inicie o Regulus em um terminal se precisar do prompt). O FreeRDP exige NLA e rejeita certificados não confiáveis. O mstsc é configurado para exigir autenticação do servidor e habilitar CredSSP; a imposição de NLA ainda será verificada no Windows.

## Roadmap

- Encaminhamento X11 e tunelamento SSH em sprints futuras.
- Assistente de IA integrado ao terminal, a avaliar após a estabilização do aplicativo.

As decisões de arquitetura estão em [`docs/adr/`](docs/adr/). Para mudanças de interface, veja o [guia de design](docs/design.md). Licença [MIT](LICENSE).

A interface utiliza [Inter](crates/regulus-ui/assets/fonts/Inter-OFL.txt),
[JetBrains Mono](crates/regulus-ui/assets/fonts/JetBrainsMono-OFL.txt) e
ícones [Phosphor](crates/regulus-ui/assets/fonts/Phosphor-MIT.txt) via
[`egui-phosphor`](crates/regulus-ui/assets/fonts/egui-phosphor-MIT.txt).
