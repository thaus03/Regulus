# ADR 009 — Sessões RDP com IronRDP

## Decisão

Implementar a ADR 003 com o IronRDP publicado, sem forks ou patches. Cada conexão executa a negociação, I/O e decodificação do desktop em um runtime Tokio fora da thread do egui. A aba consome o framebuffer mais recente, em vez de enfileirar todos os quadros.

Anunciar apenas NLA/CredSSP (`HYBRID`/`HYBRID_EX`), que usa TLS. TLS sem NLA e a segurança RDP legada não são anunciados nem aceitos. O verificador rustls confere o pin SHA-256 do certificado DER e valida a assinatura do handshake. Para um certificado novo, concluímos a prova de posse da chave antes de pedir confirmação e não iniciamos CredSSP até o usuário aceitar. **Aceitar uma vez** vale para aquela conexão e suas reconexões automáticas por redimensionamento na mesma aba, para o mesmo host e porta. **Aceitar sempre** grava em `rdp-certs.toml`, por host e porta. Mudanças no certificado bloqueiam a conexão, sem exceção na interface. O pin substitui a validação pela cadeia PKI do sistema no cliente integrado.

A senha sai do cofre em um `Zeroizing<String>`. O conector só recebe uma cópia depois da verificação TLS e da decisão de confiança, imediatamente antes de CredSSP. A cópia do Regulus é zerada nessa transferência; não registramos credenciais em logs. A fábrica de reativação mantida após o login não contém senha. **Risco residual:** o IronRDP faz cópias internas em `String` que não são zeradas. Contribuir zeroização upstream é um trabalho futuro.

## Interação e fallback

- O canal Display Control recebe o tamanho da área da aba após um breve debounce. Se o servidor não oferecer o canal, uma nova conexão usa a resolução solicitada e consulta o cofre novamente. Certificados aceitos uma vez precisam de nova confirmação.
- O canal cliprdr sincroniza texto Unicode: a aba ativa recebe cópias do servidor, e o usuário envia texto local ao colar ou clicar em **Enviar área de transferência**. Não oferecemos arquivos ou imagens.
- As teclas físicas disponíveis no egui geram scancodes para digitação, navegação e atalhos. O servidor aplica Shift, AltGr e a composição de teclas mortas conforme o layout anunciado na conexão. No Windows usamos o layout ativo da thread da interface; no Linux buscamos o grupo ativo do XKB no X11, com mapeamento aproximado, fallback pelo locale e finalmente US (0x0409). Reconecte após mudar o layout. Texto sem tecla física correspondente e commits do IME usam eventos Unicode; alguns servidores não os processam.
- O egui não distingue Enter numérico do principal nem expõe todas as teclas físicas de layouts regionais. Para AltGr, consultamos o estado da tecla de terceiro nível no X11 ou do Alt direito no Windows, sem capturar eventos nativos. A consulta reflete o estado atual, não o de cada evento; combinações pressionadas e soltas no mesmo quadro podem não ser reconhecidas.
- No X11, o IME local pode consumir as teclas mortas antes que o egui veja os eventos físicos. Por padrão a aba RDP deixa a composição a cargo do servidor; habilite **IME local** na aba quando precisar enviar commits Unicode de um método de entrada local.
- O FreeRDP recebe `/sec:nla`, `/cert:deny` e `/from-stdin`, sem senha. O mstsc lê um `.rdp` temporário sem senha, com autenticação de servidor obrigatória, prompt e CredSSP habilitado. A imposição de NLA pelo mstsc ainda precisa ser verificada no Windows. Clientes externos não usam a confiança do Regulus.
- Redirecionamento para outros servidores, RemoteApp, áudio e gráficos RDPGFX ficam fora desta implementação.

A otimização do perfil de release fica para a Sprint 5.
