# ADR 009 — Sessões RDP com IronRDP

## Decisão

Implementar a ADR 003 com o IronRDP publicado, sem forks ou patches. Cada conexão executa a negociação, I/O e decodificação do desktop em um runtime Tokio fora da thread do egui. A aba consome o framebuffer mais recente, em vez de enfileirar todos os quadros.

Anunciar apenas NLA/CredSSP (`HYBRID`/`HYBRID_EX`), que usa TLS. TLS sem NLA e a segurança RDP legada não são anunciados nem aceitos. O verificador rustls confere o pin SHA-256 do certificado DER e valida a assinatura do handshake. Para um certificado novo, concluímos a prova de posse da chave antes de pedir confirmação e não iniciamos CredSSP até o usuário aceitar. **Aceitar uma vez** vale só para aquela conexão; **Aceitar sempre** grava em `rdp-certs.toml`, por host e porta. Mudanças no certificado bloqueiam a conexão, sem exceção na interface. O pin substitui a validação pela cadeia PKI do sistema no cliente integrado.

A senha sai do cofre em um `Zeroizing<String>`. O conector só recebe uma cópia depois da verificação TLS e da decisão de confiança, imediatamente antes de CredSSP. A cópia do Regulus é zerada nessa transferência; não registramos credenciais em logs. A fábrica de reativação mantida após o login não contém senha. **Risco residual:** o IronRDP faz cópias internas em `String` que não são zeradas. Contribuir zeroização upstream é um trabalho futuro.

## Interação e fallback

- O canal Display Control recebe o tamanho da área da aba após um breve debounce. Se o servidor não oferecer o canal, uma nova conexão usa a resolução solicitada e consulta o cofre novamente. Certificados aceitos uma vez precisam de nova confirmação.
- O canal cliprdr sincroniza texto Unicode: a aba ativa recebe cópias do servidor, e o usuário envia texto local ao colar ou clicar em **Enviar área de transferência**. Não oferecemos arquivos ou imagens.
- As teclas físicas disponíveis no egui geram scancodes para navegação e atalhos. Os eventos de texto e commits do IME geram eventos Unicode, incluindo resultados de teclas mortas e AltGr quando entregues pelo egui. Não capturamos eventos nativos: o egui pode não distinguir Enter numérico do principal nem Alt direito do esquerdo. O egui também pode suprimir texto do AltGr quando o sistema o reporta como Ctrl+Alt.
- O FreeRDP recebe `/sec:nla`, `/cert:deny` e `/from-stdin`, sem senha. O mstsc lê um `.rdp` temporário sem senha, com autenticação de servidor obrigatória, prompt e CredSSP habilitado. A imposição de NLA pelo mstsc ainda precisa ser verificada no Windows. Clientes externos não usam a confiança do Regulus.
- Redirecionamento para outros servidores, RemoteApp, áudio e gráficos RDPGFX ficam fora desta implementação.

A otimização do perfil de release fica para a Sprint 5.
