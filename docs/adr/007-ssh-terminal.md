# ADR 007 — Emulação de terminal SSH com alacritty_terminal

- **Status:** aceita

## Contexto

O terminal deve receber os bytes do canal SSH do `russh` e enviar entrada e mudanças de tamanho para o PTY remoto. A interface usa egui/eframe 0.33. O `egui_term` publicado usa egui 0.31 e cria um subprocesso em um PTY local. A versão de desenvolvimento consultada (`31bbc7a`) usa egui 0.35.

## Decisão

Usar `alacritty_terminal` diretamente para interpretar sequências ANSI/VT e manter grade, cursor, seleção e histórico. O adaptador do Regulus desenha a grade em egui 0.33 e envia entrada e redimensionamento ao canal SSH. O transporte é executado em um runtime Tokio fora da thread da UI; canais limitam o volume de eventos pendentes e cada aba tem seu próprio emulador e conexão.

## Consequências

Não é necessário atualizar egui nem criar um processo SSH local para cada terminal, em Linux ou Windows. O Regulus mantém o adaptador de interface, incluindo teclas, cores e seleção. O servidor remoto não tem acesso direto à área de transferência local: copiar e colar exigem uma ação do usuário.
