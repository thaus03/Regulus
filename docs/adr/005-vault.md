# ADR 005 — Cofre com Argon2id, XChaCha20-Poly1305 e keyring

**Status:** aceita; integração futura

## Contexto

A lista de sessões deve poder referenciar credenciais salvas, sem registrar
senhas ou chaves privadas em TOML.

## Decisão

Manter apenas identificadores de credenciais na configuração. Derivar a chave
de desbloqueio por senha mestra com Argon2id e um salt aleatório, e proteger o
conteúdo do cofre com criptografia autenticada XChaCha20-Poly1305, usando nonces
únicos por chave. Oferecer desbloqueio pelo cofre do sistema via `keyring` quando
disponível e habilitado pelo usuário.

## Consequências

Sem acesso ao keyring, o desbloqueio exige a senha mestra. A implementação
precisará versionar o formato e os parâmetros criptográficos e testar
desbloqueio, autenticação dos dados e indisponibilidade do keyring. Na Sprint 0
o stub não lê nem armazena credenciais.
