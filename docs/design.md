# Guia de design do Regulus

O Regulus é um app desktop egui de uso técnico. Busque a densidade, a sobriedade e a legibilidade de um terminal profissional.

## Formas

1. Ajuste o raio dos cantos ao tamanho do componente: controles pequenos pedem raios menores que painéis e diálogos.
2. Em camadas aninhadas, ajuste o raio interno ao externo e ao recuo entre eles.
3. Reserve cápsulas para casos em que a forma ajude a reconhecer o componente; não as use em todos os botões e rótulos.
4. Use o mesmo raio para componentes do mesmo tipo.

## Espaçamento

5. Prefira a escala de 4, 8, 12, 16, 24, 32 e 48 px lógicos do app.
6. Use menos espaço dentro de um grupo do que entre grupos.
7. Dê margem interna ao texto para que não encoste nas bordas, inclusive em cards compactos.
8. Elimine vazios sem função; diálogos e menus devem acompanhar o conteúdo.

## Alinhamento e layout

9. Alinhe títulos, textos, ícones e botões a eixos comuns.
10. Padronize tamanho e espessura dos ícones e o espaçamento entre caracteres, sem esticar rótulos.
11. Use recuos para indicar níveis de navegação, como em menus e árvores de pastas.
12. Use a estrutura que melhor apresenta o conteúdo: não transforme tudo em cards do mesmo tamanho.

## Tipografia e hierarquia

13. Dê a cada área um foco visual claro.
14. Reserve o negrito para o que precisa de destaque.
15. Diminua a ênfase do texto auxiliar sem sacrificar a legibilidade.
16. Destaque e alinhe números comparáveis; use algarismos tabulares quando a fonte oferecer esse recurso.

## Cor e decoração

17. Evite decoração gratuita: gradientes e brilhos não são padrão.
18. Use fundos coloridos em ícones só quando tiverem uma função.
19. Reduza cards aninhados e bordas repetidas. Prefira espaçamento, alinhamento ou separadores discretos.
20. Quando usar sombras, prefira sombras suaves e naturais, nunca pesadas.
21. Nunca indique o estado só pela cor: combine ícone, texto e cor para que o significado permaneça claro sem a cor.

## Identidade do produto

22. Evite layouts genéricos de site ou página inicial. Organize a interface em torno das tarefas do Regulus.
23. Ajuste a densidade à tarefa: priorize espaço para terminal, conexões e métricas, sem prejudicar a operação.
24. Use dados realistas nos mocks, sem inventar funcionalidades. Parta da `main` atual em uma branch descartável e reutilize as telas e os componentes do app real.
25. Mantenha a marca, a tipografia e os padrões de interação consistentes entre telas, temas e plataformas.

## Checklist antes da entrega

Abra o Regulus e faça capturas reais da área afetada nos tamanhos de janela mínimo, padrão e maximizado, nos temas claro e escuro. Inclua pelo menos uma captura no Windows.

- [ ] Cantos: raios proporcionais, coerentes e consistentes.
- [ ] Espaçamento: grupos bem separados, sem texto colado nas bordas nem vazios gratuitos.
- [ ] Alinhamento: eixos, recuos, ícones e números consistentes.
- [ ] Foco visual: hierarquia e ações principais fáceis de reconhecer.
- [ ] Decoração: sem bordas, brilhos ou sombras pesadas desnecessárias.
- [ ] Densidade: informação suficiente sem poluir a leitura.
- [ ] Cores: contraste legível nos dois temas; estados identificáveis sem depender da cor.
- [ ] Tamanho de janela: conteúdo e ações acessíveis, sem cortes ou rolagem evitável.
- [ ] Identidade: aparência e interações coerentes com o app.

Corrija o que falhar e refaça as capturas afetadas. Revisar o código, sem abrir e conferir o app, não conclui a verificação visual.
