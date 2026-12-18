# ADR 006 — Formato do cofre local

**Status:** aceita

## Contexto

Metadados das sessões e credenciais têm requisitos diferentes. A configuração
deve ficar legível e portátil, enquanto as senhas precisam de armazenamento
autenticado e criptografado.

## Decisão

O arquivo `sessions.toml` contém somente referências UUID para as credenciais.
O cofre `vault.bin` tem um cabeçalho binário autenticado: assinatura
`REGVAULT`, versão (1 byte), memória, iterações e paralelismo do Argon2id
(três inteiros de 32 bits em little-endian), salt (16 bytes) e nonce (24 bytes).
Após o cabeçalho, há os registros criptografados e a tag de autenticação
XChaCha20-Poly1305 (16 bytes). Cada registro consiste em UUID (16 bytes),
tamanho (32 bits em little-endian) e segredo (UTF-8).

A versão 1 usa Argon2id v1.3, com 19 MiB de memória, 2 iterações e 1 lane ao
criar o cofre. A leitura limita os parâmetros antes de derivar a chave.
Cada gravação gera um novo nonce aleatório, e a troca da senha mestra gera
também um novo salt. Os dois arquivos são gravados em arquivos temporários
no diretório de destino e substituídos atomicamente, cada um por vez.

## Consequências

Senha mestra incorreta e falha de autenticação do conteúdo têm a mesma
mensagem, pois não podem ser distinguidas com segurança. Bloquear o cofre
descarta a chave derivada e as credenciais em buffers com `zeroize`.
Isso não garante limpeza de buffers do sistema, bibliotecas ou área de
transferência; não use a área de transferência para digitar segredos se
precisar evitar cópias fora do aplicativo.

A referência TOML é publicada só depois da nova credencial. Quando nenhuma
sessão precisar da credencial anterior, ela é removida após salvar o TOML.
Uma interrupção entre as duas gravações pode deixar credenciais órfãs, mas
não publica referências para segredos ainda não gravados.
