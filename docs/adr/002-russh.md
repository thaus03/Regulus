# ADR 002 — SSH com russh

**Status:** aceita; integração futura

## Contexto

As sessões SSH precisam integrar terminal, configuração e autenticação à
interface do Regulus em ambas as plataformas.

## Decisão

Usar `russh` para o transporte SSH no crate `regulus-ssh`. Antes de autenticar,
verificar a chave do servidor e tratar explicitamente chaves desconhecidas ou
alteradas.

## Consequências

O terminal não depende de um executável OpenSSH externo. Caberá ao Regulus
integrar o terminal, as opções de autenticação e a política de chaves de
servidor. A Sprint 0 não abre conexões.
