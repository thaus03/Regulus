# ADR 008 — Canais de arquivos sobre a sessão SSH

**Status:** aceita

## Contexto

O painel lateral precisa transferir arquivos sem bloquear a interface nem
repetir a autenticação ou a confirmação da chave do servidor.

## Decisão

Usar `russh-sftp` em um canal de subsistema aberto sob demanda no mesmo
transporte autenticado do terminal. A aba processa operações de arquivos em
fila, no runtime Tokio já usado pelo SSH. Progresso e cancelamento são
independentes do canal do shell. Downloads e uploads SFTP escrevem em
arquivos temporários antes de publicar o nome final, sem substituir destinos
existentes. Uma interrupção da conexão pode deixar um temporário remoto
`.regulus-*` para remoção manual.

## Consequências

A confiança do servidor e as credenciais são compartilhadas; abas distintas
mantêm filas e diretórios independentes. Fechar a aba ou perder o SSH
interrompe as transferências e não retoma a fila em uma nova conexão.

## Transferências exclusivamente por SFTP

Por decisão de produto, o Regulus removeu o SCP legado e usa somente SFTP
sobre SSH para operações de arquivos. O SCP legado depende da execução de um
comando pelo shell remoto; o SFTP usa um subsistema SSH, sem executar comandos
de shell para transferir arquivos. Servidores sem SFTP continuam acessíveis
pelo terminal SSH, mas não pelo painel de transferências.

Este adendo substitui a [ADR 004](004-sftp-scp.md).
