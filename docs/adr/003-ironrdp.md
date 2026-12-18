# ADR 003 — IronRDP com clientes externos como alternativa

**Status:** aceita; integração futura

## Contexto

O objetivo é renderizar sessões RDP dentro das abas. Um cliente externo também
pode atender a casos em que o backend embutido ainda não seja compatível.

## Decisão

Usar IronRDP como backend principal do `regulus-rdp`. Oferecer, quando
disponíveis, `mstsc` no Windows e `xfreerdp` no Linux como alternativas
explícitas. Não passar senhas na linha de comando.

## Consequências

A integração com IronRDP precisa tratar renderização, entrada e autenticação.
O fallback depende do cliente externo instalado e abrirá fora das abas.
Nenhum backend ou fallback é executado na Sprint 0.
