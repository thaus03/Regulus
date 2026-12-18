# ADR 001 — Rust e egui

**Status:** aceita

## Contexto

O Regulus precisa de uma interface desktop leve para Windows e Linux, com lista
de sessões e área de trabalho em abas.

## Decisão

Usar Rust estável, organizar os componentes em um workspace Cargo e usar
egui/eframe com o renderizador OpenGL (`glow`). No Linux, a Sprint 0 usa X11,
incluindo XWayland quando disponível.

## Consequências

A GUI é nativa e não depende de uma WebView. O suporte nativo a Wayland fica
para uma etapa futura. A integração de terminal e a exibição de RDP serão
avaliadas à medida que os respectivos backends forem implementados.

## Adendo — renderizador (Sprint 3)

O Regulus inicia com wgpu (DX12, Vulkan ou GL, conforme o sistema e os
drivers disponíveis). Isso evita depender de OpenGL 2.0 no Windows,
indisponível em alguns ambientes como o Windows Server sem GPU. Se a
inicialização do wgpu falhar, o Regulus tenta o renderizador OpenGL (`glow`)
antes de criar o aplicativo. Manter os dois renderizadores aumenta o tamanho
do binário e o custo da compilação.
