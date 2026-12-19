# ADR 004 — SFTP principal, SCP por compatibilidade

**Status:** substituída pelo [adendo à ADR 008 — Transferências exclusivamente por SFTP](008-ssh-file-channels.md#transferências-exclusivamente-por-sftp).

## Contexto

O Regulus precisa transferir arquivos por SSH, inclusive em ambientes onde o
servidor não oferece SFTP.

## Decisão

Adotar SFTP como opção principal para transferências, navegação e operações
remotas de arquivo. Oferecer SCP como modo de compatibilidade explícito, sem
trocar de protocolo silenciosamente.

## Consequências

Os fluxos normais podem usar as operações próprias do SFTP. O modo SCP ficará
limitado a transferências e precisará de testes de interoperabilidade
separados. Os dois modos devem respeitar a verificação da chave do host SSH.
