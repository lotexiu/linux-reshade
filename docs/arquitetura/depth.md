# Depth buffer (marco 5): desenho

Pedido do dono: o depth buffer é o diferencial do projeto; 38 dos 150 efeitos da pasta dele pedem depth. Pesquisa
(docs/projeto/reshade-feedback.md): no ReShade a detecção é o ponto que mais frustra (não acha, pega a interface em vez da
cena, MSAA atrapalha). No vkBasalt o depth é experimental e "pode dar muitos problemas". Por isso o desenho abaixo
torna a escolha do buffer **visível e ajustável por jogo**. Teste de referência: Haste (Unity, Vulkan nativo, tela
inicial em 3D, abre rápido) e o `vkcube` (tem depth).

## O que o ReShade faz de verdade (lido no código)
Lido em `examples/09-depth/generic_depth_addon.cpp` do ReShade
([fonte](https://github.com/crosire/reshade/blob/main/examples/09-depth/generic_depth_addon.cpp)); a documentação do add-on
só descreve opções ([Depth3D](https://www.depth3d.info/generic-depth-mod.html), [guia do Marty](https://guides.martysmods.com/reshade/depth/)).
- Ao **criar** a imagem de profundidade, acrescenta `copy_source` (em Vulkan e D3D12 **sempre** trabalha com uma
  cópia, por causa de aliasing de recursos).
- A cada **desenho**, soma vértices e chamadas por imagem de profundidade (`vertices`, `drawcalls`,
  `drawcalls_indirect`) e guarda o último viewport. Se há muitos desenhos indiretos, compara por chamadas; senão, por vértices.
- Quando o jogo **limpa** a profundidade (ou a troca por outra, ou faz um desenho de tela cheia), copia a imagem para
  a cópia **antes** da limpeza, se a carga de trabalho desde a última limpeza for **maior ou igual** à melhor deste
  quadro. Ou seja, pode copiar várias vezes por quadro e o último "melhor" vence. Ignora limpezas depois de pouco trabalho
  e viewports pequenos (sombras renderizadas na mesma imagem).
- No **present**, escolhe a candidata: descarta as sem desenhos, as que só apareceram agora, as multiamostradas (sem
  resolve) e as de **proporção diferente** da tela (tolerância de 0,1 na razão largura/altura e razão de tamanho entre
  0,5 e 1,85); entre as que sobram, a de mais vértices. Há uma escolha manual por sessão (por *handle*) e um "índice de limpeza" por jogo.
- Com MSAA, faz *resolve* (precisa de `VK_KHR_depth_stencil_resolve`). Se o passe descarta a profundidade ao terminar
  (`storeOp` = descartar), o próprio código admite que uma cópia depois "provavelmente terá dados quebrados".

## O que dá para fazer melhor numa layer Vulkan nativa
A pergunta do dono foi "quando e como obter o depth, com pouco consumo e de forma estável". Respostas, em ordem:
1. **Só quando alguém precisa.** O ReShade rastreia sempre. Aqui o plano já diz se alguma técnica ligada lê `DEPTH`
   (`analysis`: característica "usa profundidade"). Sem técnica de profundidade: **custo zero** (nem cópia, nem contagem).
   Com ela, 2 quadros de aquecimento para aprender.
2. **Aprender num quadro e copiar uma vez no seguinte.** Em vez de copiar a cada limpeza e deixar o último "melhor"
   valer, o quadro N só *observa* (qual passe de renderização, em que posição dentro do quadro, foi o da cena principal) e
   o quadro N+1 copia **uma vez**, no fim desse passe (posição conhecida). Se as estatísticas deixarem de bater, volta a aprender.
3. **O melhor ponto para copiar é o fim do passe da cena** (`vkCmdEndRenderPass`/`vkCmdEndRendering`): ali o layout da
   imagem é conhecido (o `finalLayout` do passe, ou o `imageLayout` do anexo), então a barreira é correta sem adivinhar.
   Amostrar a imagem original no momento do present só serve quando o jogo não a toca depois, e o layout aí é incerto.
4. **Corrigir o `storeOp`**: se o passe da cena descarta a profundidade ao fim, a layer troca para guardar (nos passes
   candidatos, na criação do render pass ou ao copiar o `VkRenderingInfo`), em vez de torcer para dar certo.
5. **Descobrir sozinha o que o ReShade pede ao usuário**: profundidade **invertida** (reversed-Z) sai do `depthCompareOp` dos
   pipelines (`GREATER`) e do valor de limpeza (0 em vez de 1); "de cabeça para baixo" e "logarítmica" ficam como
   ajuste manual. Isso elimina a configuração que mais confunde (o ReShade a deixa nas macros
   `RESHADE_DEPTH_INPUT_IS_REVERSED` etc.).
6. **A escolha persiste por jogo**, por assinatura (formato, tamanho, posição do passe), não por *handle* (que muda a
   cada execução), e fica no preset do jogo; o painel mostra as candidatas e permite fixar uma.
7. **Dois tipos de passe**: tratar `vkCmdBeginRenderPass`(2/KHR) e `vkCmdBeginRendering`(KHR). Passes dentro de
   *secondary command buffers* (`vkCmdExecuteCommands`) contam para o passe do primário (o DXVK e a Unity usam).
8. **Informações que precisamos observar**: por imagem de profundidade: formato, tamanho, amostras, uso, e por quadro
   número de desenhos e vértices, viewport, posição do passe no quadro, `loadOp`/`storeOp`/valor de limpeza e layout;
   por pipeline: `depthCompareOp` e se escreve profundidade; do swapchain: tamanho.
9. **MSAA fica de fora do primeiro passo** (precisa de resolve de profundidade); a candidata multiamostrada é
   marcada "indisponível: MSAA", com o motivo visível, não ignorada em silêncio.

*Limite da pesquisa:* não consegui ler o código do vkBasalt (`depthCapture`, "pode dar muitos problemas fora da NVIDIA");
a conclusão sobre ele vem só do FAQ resumido por terceiros
([vkBasalt](https://awesome.ecosyste.ms/projects/github.com%2Fdadschoorse%2Fvkbasalt)). O que a Vulkan exige para copiar
profundidade (aspecto `DEPTH`, uso `TRANSFER_SRC`, `D16`/`D32` com amostragem obrigatória) vem do
[guia da Khronos](https://docs.vulkan.org/guide/latest/depth.html). Unity expõe `_CameraDepthTexture` por um passe de
profundidade ou do G-buffer ([doc da Unity](https://docs.unity3d.com/2018.3/Documentation/Manual/SL-CameraDepthTexture.html)),
o que muda de jogo para jogo: motivo a mais para observar antes de copiar.

## Pergunta do dono: a cópia é mesmo necessária? (2026-10-11)
**Não sempre.** A cópia do ReShade (em Vulkan, sempre) existe por três motivos, e dá para tratar cada um sem copiar:
1. *Uso:* a imagem precisa ter `SAMPLED` para um shader lê-la. A layer acrescenta o uso na criação (armado com
   `LINUX_RESHADE_DEPTH=1`; sem MSAA e só se o formato aceita).
2. *Layout:* para amostrar, a imagem tem de estar em layout de leitura, e o jogo a deixa onde quiser. A layer acompanha o
   layout (fim dos passes e barreiras, na ordem dos envios à fila), então sabe o layout exato no present: leva a imagem
   ao layout de leitura antes dos efeitos e a devolve depois, sem mudar nada para o jogo. **Foi implementado (D2a).**
3. *Tempo de vida:* o conteúdo pode ser limpo ou descartado antes do fim do quadro. É o único caso em que copiar é
   preciso: copiar no ponto certo (antes da limpeza), dentro do command buffer do jogo, onde o layout é conhecido
   (D2b, ainda não feito). No Haste a profundidade da cena sobrevive até o fim do quadro (`store`), então a cópia nem seria usada.

Custo estimado de uma cópia (não medido): profundidade D32 a 1920x1080 são ~8,3 MB lidos e ~8,3 MB escritos, uns
0,05 ms numa GPU de ~360 GB/s, mais a espera entre passes; a 1280x720 (FSR do Haste), menos da metade. Para um jogo de
200 fps (5 ms por quadro), do que se espera algo em torno de 1 a 4 por cento no pior caso. Amostrar a original custa zero
de banda extra. A medição de verdade fica para a medição de custo por técnica (timestamp queries; ver docs/arquitetura/interface.md).

## Haste (Unity, Vulkan nativo): o que se mediu (2026-10-10)

Teste ao vivo com `lrctl depth pick pass N` (foto da profundidade depois do N-ésimo passe) e uma captura de tela de cada uma.

- A imagem original lida no fim do quadro (e as candidatas 1 e o "passe 1") saía **estragada**: um desenho torto e grande
  cobria a cena (o "quadrado" que acompanha a câmera). Os passes 2 a 48 eram idênticos e corretos; o 49 e o 50 estragavam.
- O número de passes varia entre quadros (11 numa sessão, 50 em outra): **escolher por número de passe não é estável**.
- Regra automática adotada (sem pedido): a profundidade é a foto do passe anterior ao **primeiro passe, depois do primeiro,
  que começa com `DontCare`** (o jogo descarta o conteúdo e recomeça a imagem: outra câmera ou camada no mesmo alvo).
  Exige o modo armado (`LINUX_RESHADE_DEPTH=1`); sem ele vale a imagem original. Regra empírica, validada em um jogo só.
  A causa exata do passe 49 não foi achada (os contadores de comparação por passe vieram zerados).
- Orientação: o buffer do Unity é invertido (Reversed) **e** de cabeça para baixo. A layer detecta o Reversed
  (macro automática); o `RESHADE_DEPTH_INPUT_IS_UPSIDE_DOWN=1` precisa ser posto à mão (campo Macros do painel).
  Desde 25/12/2026 a layer endireita sozinha (ver "Orientação automática nos jogos da Unity"). Com o "Show live preview" ligado os controles
  `iUIReversed`/`iUIUpsideDown` valem; com ele desligado valem só as macros.
- Efeitos de profundidade reais no Haste (2026-10-10, regra do `DontCare`, `UPSIDE_DOWN=1`, preset de teste apagado depois):
  `DepthHaze`, `AdaptiveFog` (névoa por distância, correta), `CinematicDOF` (desfoque) e `DepthDarkness` (tela preta é o
  padrão do próprio efeito: foco em 0,0005 do plano distante) funcionam. `HeightFog` não aplica: pede `fognoise.jpg` (JPEG
  ainda não suportado). O DOF borra também o texto da UI do jogo: falta o modo "antes da UI". `smoke-depth` e
  `smoke-depth-effect` passaram depois da regra.

- ATLYSS (Proton, 2026-10-11): a candidata automática tinha 2 passes; o 1º é a cena e o 2º, com `Clear`, desenha outra
  câmera (os personagens da criação) no mesmo alvo. O painel (botão "Profundidade…") mostrou isso e "depois do passe 1" deu a
  profundidade certa. A regra automática agora também recomeça em `Clear` (como o "copiar antes de limpar" do ReShade):
  `observe::scene_pass`.
- **Escolha por limpeza (2026-10-11, inspirada no "copiar antes de limpar" do ReShade):** no ATLYSS (DXVK) o ReShade lista
  `CLEAR 1/2/3` com 4, 1399 e 1 desenhos; o número de passes de renderização muda de quadro para quadro (o DXVK os divide como
  quer), o de limpezas não. A layer agora conta as limpezas da profundidade observada (`vkCmdBeginRendering` que recomeça a
  imagem com `Clear` ou `DontCare`, `vkCmdClearAttachments` com profundidade dentro do passe, `vkCmdClearDepthStencilImage`),
  guarda quantos desenhos cada uma apaga e copia a profundidade **logo antes** da que apaga mais (com histerese de 8 quadros).
  Uma limpeza dentro de um passe de renderização dinâmica é partida: `vkCmdEndRendering`, cópia, `vkCmdBeginRendering` com
  `LOAD`. Só vale para passes sem estruturas encadeadas e sem suspender/retomar; sem isso a limpeza não é "partível" e a
  regra antiga (passe) continua. Pedido manual: `lrctl depth pick clear N` ou "Antes da limpeza" no painel.
  Testado com `smoke-dynamic` (app headless com limpezas dentro do passe, validation layer limpa na lavapipe); **não** com o
  jogo ainda.
- Falha achada no teste: uma cadeia que falhava por falta de profundidade nunca era tentada de novo (corrigido).

## Passos (cada um verificável e commitado)
- **D1, só observar:** ganchos de `vkCreateImage`, `vkCreateImageView`, `vkCreateFramebuffer`, `vkCreateRenderPass`(2),
  início/fim de passe (os dois tipos), `vkCmdExecuteCommands` e desenhos; contadores baratos e ligados só quando pedido
  (variável de ambiente no D1); as candidatas aparecem em `lrctl layers` com os dados do item 8. Teste: `vkcube`
  (uma candidata, com desenhos) e, depois, o Haste. Nenhuma mudança no que o jogo desenha.
- **F6, macros que recompilam:** `PreprocessorDefinitions` nos três níveis (global, preset, efeito) chegam ao
  `fx2spv -D` e invalidam o bundle.
- **D2a (feito):** amostrar a original: uso `SAMPLED` (armado), layout acompanhado, `DepthInput` no `postfx`, a layer entrega a candidata escolhida, reconstrói a cadeia quando ela muda e libera a view se o jogo destruir a imagem. Teste: `smoke-depth-effect` (vkcube com `LINUX_RESHADE_DEPTH_FORCE_STORE=1`, que guarda a profundidade que o vkcube descartaria), com a validation layer sem mensagens.
- **D2b (a fazer):** cópia antes da limpeza para jogos que limpam a profundidade no meio do quadro.
- **D2c (a fazer):** macros de profundidade automáticas (invertida detectada) e o `DisplayDepth` do ReShade.
- **D2, original:** copiar e entregar: aprender num quadro, copiar uma vez no fim do passe no seguinte, corrigir `storeOp`, e a textura `DEPTH` no `postfx`. Teste: um efeito
  simples que desenha a profundidade como cinza (o `DisplayDepth.fx` do próprio ReShade) no vkcube e no Haste.
- **D3, escolha no painel:** lista das candidatas por jogo (tamanho, formato, desenhos), "automático" ou fixar uma, "de cabeça para baixo",
  logarítmico e distância do plano distante (a profundidade invertida é detectada sozinha, com opção de forçar); a escolha vai para o preset do jogo.

## Riscos (ditos de antemão)
- Jogos que reusam a mesma imagem de profundidade para a cena e para a interface, ou que a limpam antes de o quadro acabar:
  a cópia tem de acontecer no ponto certo, e a heurística pode errar.
- Jogos com depth em formato que não pode ser copiado como está ou sem `SAMPLED`: tratar como indisponível, com o motivo.
- MSAA: depth multiamostrado precisa de resolve; fora do primeiro passo.
- Custo: uma cópia por quadro da imagem de profundidade.
- Isso mexe em command buffers do jogo: o mais arriscado de todo o projeto; exige a validation layer em cada passo.

## Modo cópia (o desenho do ReShade), 2026-11-06
Depois de seis Xid 69 num dia (Slime Rancher 2 e A Hat in Time) e da leitura da fonte do add-on (`generic_depth_addon.cpp`), a layer passou
a seguir o ReShade nos pontos em que divergia de um jeito arriscado. Cada ponto tem uma variável de ambiente para voltar ao de antes.

- **Os efeitos leem sempre uma cópia (a foto), nunca a imagem do jogo.** Antes a cadeia lia a imagem original, com a barreira de layout
  gravada uma vez, na criação da cadeia, a partir do layout que a layer rastreava; se o jogo deixasse a imagem noutro layout num quadro
  (carregamento, menu, passe a menos), a barreira mentia. Agora, a cada present, a layer grava (num command buffer próprio, à frente dos
  efeitos no mesmo envio) a cópia original → foto com o layout **daquele momento**, e a foto está sempre no layout de leitura que a
  própria layer gravou. É a "cópia na hora dos efeitos" do ReShade. `LINUX_RESHADE_DEPTH_DIRECT=1` volta a amostrar a original.
- **A cópia da hora dos efeitos só acontece se nenhuma regra copiou no quadro** (limpeza, passe), como o `copied_during_frame` do ReShade.
  Isso também elimina a foto velha: se a limpeza escolhida não existe num quadro, a foto vem da profundidade viva.
- **A partição do passe numa `vkCmdClearAttachments` continua (é o que corrigiu o A Hat in Time), mas só quando é válida.** O ReShade não
  copia dentro de um passe ativo (é inválido). A layer parte o passe (`vkCmdEndRendering`, cópia, `vkCmdBeginRendering` com `LOAD`) só se:
  nenhuma consulta, renderização condicional ou transform feedback foi aberta no passe (têm de acabar na mesma instância; o DXVK usa os
  três: a layer agora conta `vkCmdBeginQuery`/`EndQuery` e os `EXT`); o passe e os anexos não têm estrutura encadeada (`pNext`) que a
  layer não saiba reconstruir, nem suspender/retomar; nenhum anexo é transitório (o conteúdo morre no fim do passe e forçar `STORE` não
  preserva); e **todos** os anexos — cor, profundidade e estêncil — são guardados ao fim da primeira metade, porque a segunda reabre
  com `LOAD` em todos eles (um `storeOp` `DONT_CARE`/`NONE` do jogo vira `STORE` no passe da imagem observada, quando a partição pode
  acontecer; desde 25/12/2026 vale igual com profundidade MSAA). O custo de guardar a cor, em GPU de tile, é escrever e reler os anexos de cor no meio do passe observado (e guardá-los no
  fim mesmo quando o jogo os descartaria); em GPU de desktop o conteúdo já mora na memória. A partição só acontece se a cópia para a
  foto vai acontecer de fato (foto existe, formato e tamanho conferem), e `passes partidos` só conta cópia gravada. Se não é válido, o
  passe não é partido, a layer avisa no log (`passe não partido: ...`, com o motivo) e a cópia da hora dos efeitos cobre. O
  `lrctl layers` mostra `passes partidos/pulados`. `LINUX_RESHADE_DEPTH_NO_SPLIT=1` (ou `lrctl depth policy split=off`) desliga a
  partição e o custo de guardar os anexos.
- Custo da cópia: ~8 MB lidos e ~8 MB escritos por quadro a 1080p (D32), na ordem de 0,05 a 0,15 ms numa RTX 3060, e só com algum efeito
  de profundidade ligado.
- Os roteiros `smoke-depth-effect` (vkcube, validation layer) e `smoke-dynamic` (partição, consulta aberta, `DONT_CARE` de profundidade/cor/estêncil, cor transitória, `pNext` de anexo, sem foto e MSAA) passam.

## Ajustes na hora, vários jogos, Xid (2026-11-06)
- `lrctl depth policy [split|copy|snapshot=on|off|default ...] [--layer jogo]` muda a política da profundidade **no jogo aberto, sem reiniciar** (a
  layer lê `depth-policy-<id>` a cada 20 quadros): `split` (partir o passe numa limpeza), `copy` (os efeitos leem a cópia; `off` = a imagem do jogo) e
  `snapshot` (qualquer foto). Sem argumentos mostra o que vale em cada jogo. Serve para comparar estratégias ao vivo em vários jogos.
- `scripts/dev.sh xid-watch` segue os Xid da NVIDIA ao vivo e, a cada um, grava em `~/.local/state/linux-reshade/xid-watch.log` o jogo (pelo pid), a
  política em vigor, o último estado publicado pela layer e o fim do log dela. Para vários jogos ao mesmo tempo (cada um com `LINUX_RESHADE_LOG` no
  mesmo arquivo: as linhas levam o pid).
- Uma candidata que "não serve" por proporção diferente ou sem desenhos agora **pode ser escolhida** (em amarelo no painel: "pode não dar o
  resultado esperado"); só a MSAA sem `SAMPLED` (impossível de amostrar) continua bloqueada.

## O quadrado do Haste voltava (2026-11-07)
O "quadrado" do Haste é um desenho torto e grande que cobre a cena e que entra na profundidade **depois** do passe da cena (ver "Haste" acima); a regra do
passe (foto depois do passe N, antes do primeiro `DontCare`) existe para evitá-lo. Com o modo cópia a cópia da hora dos efeitos passou a entrar nos
quadros em que a regra não copiou (o número de passes do Haste varia entre quadros): era a profundidade viva de agora, já com o quadrado. Agora, se uma
regra de ponto (limpeza ou passe) está ativa e a foto já foi gravada, o quadro sem cópia da regra **mantém a foto anterior**; a cópia viva só preenche a
primeira vez ou quando nenhuma regra vale.

## Um trinco por fila (2026-11-07)
Os Xid 69 de 07/11 só aconteciam com o preset pesado e o Proton Experimental (janela e tela cheia); com o GE-Proton 11-7 ou com o preset leve o jogo não
travava. Uma `VkQueue` não pode ser usada por duas threads ao mesmo tempo, e a layer submete o trabalho dos efeitos (e o `vkQueueWaitIdle` da criação da
cadeia) na fila do jogo de dentro do gancho do present, enquanto o jogo submete na mesma fila de outra thread; o DXVK sincroniza o próprio submit e o
próprio present, não o nosso submit extra. Agora existe um trinco por fila (`queue_lock.rs`) que os submits do jogo (os ganchos `vkQueueSubmit` e
`vkQueueSubmit2`) e os nossos (efeitos, criação da cadeia, captura de tela) passam a respeitar. O present em si não é trancado (ele pode bloquear).

## DXVK novo e o present (2026-11-07)
O DXVK do Proton Experimental (3.1.1-97) cria o swapchain com `PRESENT_ID_2`/`PRESENT_WAIT_2` e usa `VK_EXT_swapchain_maintenance1` (fence de apresentação e modo
de apresentação em cada present: estruturas `1000275001`/`1000275003`, mais `1000479001`); o GE-Proton 11-7 (DXVK 3.1-19) não. O preset pesado só travava no Experimental. A layer
trocava os semáforos de espera do present pelo próprio. Modo `resignal` (padrão desde 2026-11-07; `LINUX_RESHADE_RESIGNAL=0` ao abrir o jogo ou `lrctl depth policy resignal=off` voltam ao antigo): o envio
dos efeitos espera os semáforos do jogo e os sinaliza de novo, e o present continua esperando os que o jogo entregou. O `vkCreateDevice`, o pedido de swapchain e os primeiros
presents vão para o log (extensões, filas e estruturas encadeadas) para comparar os dois Protons.

**Resultado (2026-11-07):** com `resignal` o Slime Rancher 2 no Proton Experimental, preset `Padrão` de 9 efeitos, passou do título e do carregamento sem Xid (antes travava sempre em até 3 minutos). Foi o que resolveu o travamento nesse cenário.

## 2026-11-07 (tarde): A Hat in Time trava com o Proton Experimental, não com o GE-Proton

- Preset pesado de 9 efeitos (MartysMods, com profundidade) no A Hat in Time: Xid 69 (`c797`, offset `2158`, data `9e04c002`) 8 vezes em ~2 horas no
  **Proton Experimental**, mesmo com o modo `resignal`. Com o **GE-Proton** o mesmo preset, as mesmas trocas de definição e a mesma sessão não travam.
- Não é a troca de definições: um dos Xid veio 35 s depois da última reconstrução da cadeia, e vários vieram quando o jogo criava muitos
  pipelines (área nova). Também não é o lsfg-vk (desligado), nem o cache (limpo), nem a compilação (8 threads, prioridade normal).
- O pedido de swapchain e o present têm as mesmas estruturas encadeadas nos dois Protons (`swapchain_maintenance1`, fence de apresentação,
  `present_id`) e as 53 extensões do dispositivo são iguais: a diferença está dentro do DXVK (3.1.1-97 do Experimental x 3.1-19 do GE).
- Descartado: reconstrução incremental com a cadeia velha desenhando (corrigida), `LINUX_RESHADE_QUIET_SWAP=1` (cadeia velha parada na criação),
  o travamento do PC inteiro ao rodar com a validation layer (não repetir).
- Aberto: bisseção no Experimental com `lrctl depth policy` (split/copy/snapshot/resignal) e com presets sem profundidade, para saber se é o caminho da
  profundidade ou o do present. Recomendação enquanto isso: GE-Proton.

### Fechamento do dia (07/11): é o Proton Experimental, não a layer nem os shaders

> **Revisto em 25/12/2026.** A mesma falha foi reproduzida num jogo Vulkan nativo, sem Proton. O que se mediu aqui continua valendo, mas a
> conclusão do título não: ver "Xid 69: comandos gravados uma vez e reenviados", no fim deste documento.

- No GE-Proton o A Hat in Time aguenta qualquer troca de definição (macros de profundidade e `DIFFUSE_GI_Q`, rápidas ou lentas), com o mesmo preset.
  No Proton Experimental, qualquer troca de definição (que recria a cadeia) leva ao Xid 69 em 2 a 35 s; o preset completo sem trocas fica estável.
- Os 4 conjuntos de shaders que a layer carregou nos travamentos rodam 600 quadros a 1920x1080 sem erro no harness (`LINUX_RESHADE_CHAIN_BUNDLES`),
  com profundidade D24S8: não são os shaders. A captura de profundidade é idêntica nos dois Protons.
- Descartado por teste: destruir a cadeia velha antes/depois (`LATE_FREE`, `SAFE_SWAP`), a cadeia velha desenhando junto (`QUIET_SWAP`), reaproveitar efeitos
  entre cadeias, recriar tudo do zero (agora o padrão para mudança de macros), lsfg-vk, cache, threads de compilação.
- Em aberto: o que o DXVK do Experimental faz que o do GE não. Recomendação: GE-Proton para usar a layer com troca de definições ao vivo.

## 2026-11-07 (noite): Rocket League, profundidade congelada em quadro antigo (ghosting) com a escolha automática

- Log: o jogo alterna entre 2 e 3 limpezas de profundidade por quadro (`desenhos antes de cada: [0, 306, 2]`); a regra automática escolhia a limpeza 2.
  Nos quadros com menos limpezas que o número escolhido a regra não copiava nada e a foto do quadro anterior ficava na tela (congelada); depois de 30 quadros
  a escolha era largada e só voltava depois de 8 quadros (`limpeza automática = 2` a cada ~8 s no log), com a profundidade viva (errada) nesse meio tempo.
- Correção: o pedido vale `min(escolhida, limpezas do último quadro)` (a última limpeza que existe), então a foto é gravada em todo quadro; a regra não larga
  mais a escolha por falta de limpeza (só depois de 600 quadros sem nenhuma). Fora isso nada mudou (Haste continua com a regra de ponto).
- "Antes da limpeza 1" (manual) tem um quadro de atraso por natureza: copia a profundidade que sobrou do quadro anterior.
- Rocket League, causa do ghosting (log de 08/11): a limpeza da cena é um `vkCmdClearAttachments` dentro de um passe com consulta aberta (`passe não partido: ... (1)`),
  que não pode ser partido; a regra automática ignorava limpezas que não dá para partir e ficava sem escolha por minutos no jogo (só no menu, onde a limpeza é fora de passe,
  ela pegava), caindo na profundidade viva (já sobreposta pela interface). Agora, se nenhuma limpeza relevante dá para partir, vale a última que dá antes dela
  (a do começo do quadro: a profundidade do quadro anterior, estável, com um quadro de atraso), o mesmo que "Antes da limpeza 1" manual.

> **Revisto em 26/12/2026.** A limpeza que não dá para partir só apaga o estêncil: a profundidade segue inteira até o fim do quadro, e o quadro
> de atraso saiu. Ver "Rocket League: um quadro de atraso, por duas causas", no fim deste documento.

### 08/11, teste com `GE-Proton11-7-dxvk-exp` (GE-Proton com o DXVK 3.1.1-97 do Experimental)
A Hat in Time, preset Padrão, trocas de macros: **não travou**. Logo o DXVK do Experimental não é a causa dos Xid; sobra o resto do Proton Experimental (Wine,
`winevulkan`, o caminho do present). O GE-Proton fica como padrão; o Experimental continua sem suporte para trocas de definição ao vivo.

> **Revisto em 25/12/2026.** Uma sessão sem travar não separa nada: a falha aparece em cerca de 1 a cada 4 aberturas. Ver "Xid 69: comandos
> gravados uma vez e reenviados", no fim deste documento.

## Fase 4 (2026-12-22): coleta, assinatura e telemetria — decisão intacta

A cascata de decisão **não mudou** nesta fase; o que mudou é o que se sabe e como se nomeia.
A suíte de caracterização (`crates/layer/src/depth/characterization.rs`) registra o
comportamento atual cenário a cenário (Sober, FSR, atlas, deferred, A Hat in Time, Rocket
League, MSAA, compare, clear parcial, resize, menu→cena), inclusive onde ele erra, com o
desejado marcado para a fase 5 (decisão nova, em shadow mode primeiro).

- **Foto MSAA**: a foto do resolve era sempre D32; o formato publicado passou a ser o da foto, não o
  D24/D16 do jogo (view incompatível antes). Desde 25/12/2026 o resolve é um passe vazio e a foto tem o
  formato do jogo (ver "Tela preta com anti-aliasing", no fim deste documento).
- **Coleta nova** (tudo dentro do guard de pânico, sem alocação por desenho): anexos de cor do
  passe (formato, load/store, vai para a tela, resolve; até 4, com truncamento declarado),
  `render_area.offset`, viewport por passe (`vkCmdSetViewport*` e `pViewportState`, com a
  origem declarada), limpezas certas (`vkCmdClearAttachments`, `vkCmdClearDepthStencilImage`
  e o `loadOp` clássico como evento — este último registrado mas ainda fora do conjunto que a
  regra atual enxerga, para não mudar a decisão), transferências com offsets
  (`vkCmdBlit/Copy/ResolveImage` e as variantes `2`, flip de Y detectado) e o
  `pre_transform` do swapchain. Limites declarados: offsets só da primeira região; clear
  clássico não decide ainda.
- **Atribuição por submissão**: os contadores são de execução (`vkQueueSubmit`/`Submit2`,
  inclusive lote e command buffer secundário), não de gravação; buffer pré-gravado reusado
  conta a cada submit. Limite: desenhos depois de uma limpeza no mesmo buffer seguidos de
  limpeza em outro buffer podem ser subcontados em `draws_before`.
- **Assinatura versionada** `sig1:LxA:f<formato>:s<amostras>:u<uso>:m<mips>:l<camadas>#<ocorrência>`
  no lugar de handle/número: incumbente, sticky e a escolha completa do `game.ini`
  (`v1;sig=...;capture=clear:2;reversed=yes;upside=no`) são chaveados por ela e sobrevivem a
  recriação da imagem. Candidatas idênticas desempatam pela ocorrência (ordem do primeiro
  passe no quadro) — se duas idênticas trocarem de ordem entre quadros, a escolha pode trocar
  junto; a ocorrência fica visível no diagnóstico. O formato antigo `candidate:N` migra na
  leitura para a assinatura publicada, sem perder a escolha; enquanto não há candidatas, o
  número antigo continua valendo.
- **Telemetria estruturada**: o status IPC (teto de 8192 bytes respeitado; o texto legado de
  700 caracteres é o primeiro a sair quando aperta) publica por candidata assinatura,
  dimensões/formato, desenhos/vértices, votos greater/less, primeiro clear, área/offset,
  viewport, anexos de cor e contagens de limpezas; e o estado da regra (manual/sticky/
  automática, captura, desde quando, margem em desenhos, idade da foto em quadros,
  `pre_transform`, submits). O diagnóstico completo (com transferências) vai num arquivo
  separado `depth-diag-<layer>.json` (versionado, fora do teto), gravado no máximo a cada 30
  quadros. `lrctl depth diag [--json]` e o botão "Copiar diagnóstico de profundidade" do
  painel entregam o mesmo conteúdo legível + máquina, sem parsear o texto de 700 caracteres
  (que virou só fallback para layer antiga). O log registra decisões (quando assinatura/
  captura/estado mudam), não quadros. A idade da foto é declarada; degradar por idade ≥ 2 é
  fase 5.

## Fase 5, passo 1 (2026-12-22): decisor novo em shadow mode — a cascata continua mandando

O decisor por evidência (`crates/layer/src/depth/shadow.rs`) roda ao lado da cascata sobre a
telemetria da fase 4 e **só loga/publica o que decidiria**: candidata em uso, ponto de captura
e macros continuam saindo da cascata antiga, e a caracterização da fase 4 não mudou. Uma
máquina só, quatro dimensões (candidata, segmento, reversed, upside-down), cada uma com
histerese margem+K e **abstenção como estado publicado** (com motivo e margem), nunca chute:

- **Veto só para impossível**: sem desenhos, MSAA sem `SAMPLED`, tamanho zero — e segmento
  não-partível não pode ser o ponto decidido (o fallback partível anterior pode vencer, como
  no Rocket League). Proporção/escala são sinal suave: FSR a 50% decide no shadow (margem
  3,02 no cenário sintético) onde a cascata rejeita.
- **Sinais limitados**: cada sinal tem teto, o grupo correlacionado {cor na tela, cópia da
  engine} é limitado a 2,5, o score é clampado e passa por EWMA por assinatura só em quadro
  informativo (≥32 desenhos). Adoção de candidata: margem ≥1,2 por 8 quadros e score ≥2,6;
  troca: margem ≥2,0 por 30 quadros. Segmento: adoção/troca 0,25/0,6 por 8 quadros
  (esquecimento em 600). Reversed: votos com teto 1,5 + clear ±1,0, decide com |score| ≥0,75
  — empate abstém em vez de virar "normal". Pesos são ponto de partida, **não calibração**:
  nenhum jogo real rotulou estes números ainda.
- **Upside-down intrínseco**: o caminho da cor é classificado pelo grafo de anexos/blit/
  copy/resolve/viewport/`preTransform` (`direct`, `blit_flip`, `copy_to_screen`,
  `fullscreen_opaque`, `conflict`, ...). Caminho declarado decide sozinho (±3,0); viewport
  negativo (+0,8) e `preTransform` não-identidade (+0,3) juntos não passam da margem — o
  caminho fullscreen opaco abstém até a métrica de arestas (passo posterior, não feito).
- **Divergência estruturada**: log `depth-shadow v1` só quando a chave de decisão muda
  (margem/contadores fora da chave) e com teto (depois de 20 linhas, uma a cada 120 quadros: há
  cena em que o segmento oscila de quadro em quadro), contadores de concordância/divergência/abstenção por
  dimensão só em quadros informativos (escolha manual não conta como divergência), estado no
  status/diagnóstico (`lrctl depth diag`) e linha no painel ("shadow: X margem Y" /
  "shadow: abstendo (motivo)").

Nos cenários sintéticos da caracterização (quadro estável): atlas 16:9 sem sinais de
estrutura abstém (margem 1,15 < 1,2; com viewport por cascata + cor na tela a cena decide),
deferred de imagens separadas sem cor abstém (0,21), Sober alternando converge para empate e
abstém (incumbente adotada segura), A Hat in Time decide `clear:2` (1,16), Rocket League
`clear:1` (0,40), clear parcial não delimita (`live`), menu→cena decide `live` onde a cascata
copia o menu. Isso **não** afirma acerto em jogo real: a paridade em shadow nos jogos
conhecidos, com a escolha manual como rótulo, é o que autoriza os passos seguintes (reversed
com abstenção mandando, candidata/segmento pontuados, arestas). O primeiro rótulo real em que ele errou um
segmento está em "Uma cena escondida no mesmo quadro", no fim deste documento. Limites da coleta atual:
sem nomes debug-utils, sem write/test de pipeline (votos por desenho), sem histograma/arestas,
anexos de cor sem tamanho, transferências sem ordem no quadro, viewport do passe final não
coletado.

## Xid 69: comandos gravados uma vez e reenviados (2026-12-25)

**Em uma frase:** a layer gravava os comandos dos efeitos uma vez, na criação da cadeia, e reenviava os mesmos command buffers em todos os
quadros; no driver da NVIDIA isso às vezes derruba a GPU pouco depois de uma cadeia nova. Gravando a cada envio, não aconteceu em nenhuma das 22 aberturas
testadas (contra 14 em 63 antes).

Ambiente: RTX 3060, driver 620.85.02, Fedora 45. Proton Experimental buildid 27566432 (`experimental-11.0-20261221`).

### O que foi medido

- **Não é do Proton.** Reproduz no Haste, que é Vulkan nativo, e no A Hat in Time com o Proton Experimental, com a mesma assinatura de
  novembro: Xid 69, classe `c797`, offset `2158`, data `9e04c002`.
- **Quando:** só depois de recriar a cadeia, de 1,1 a 2,4 s depois de a nova ficar pronta.
- **Onde:** com marcas de diagnóstico na GPU (`VK_NV_device_diagnostic_checkpoints`), 4 de 4 quedas marcadas pararam dentro de um command
  buffer da layer, da cadeia mais nova, ao ligar o pipeline de um passe. Foram efeitos diferentes, e os buffers já tinham rodado dezenas de vezes.
- **O que a GPU leu:** `2158` é `SET_PIPELINE_PROGRAM_ADDRESS_B(5)`, a metade baixa do endereço do shader de pixel. No lugar do endereço veio
  `9e04c002`, que tem a forma de um NOP da fila de comandos.

### Contagens (25/12/2026)

Uma "abertura" é o jogo aberto do zero, com trocas de definição que recriam a cadeia, até fechar ou cair.

| Jogo | Gravados uma vez | Gravados a cada envio | p (Fisher, por abertura) |
|---|---|---|---|
| Haste, Vulkan nativo | 13 quedas em 56 aberturas (415 trocas) | 0 em 15 (112 trocas) | 0,033 |
| A Hat in Time, Proton Experimental 27566432 | 1 em 5 (56 trocas) | 0 em 5 (56 trocas) | 0,50 |
| A Hat in Time, GE-Proton11-7 | 0 em 2 (24 trocas) | 0 em 2 (24 trocas) | 1,00 |
| Tudo | 14 em 63 (495 trocas) | 0 em 22 (192 trocas) | 0,010 |

**Ressalva.** As 13 quedas do Haste foram todas até as 19:25. Dali em diante a gravação única também passou 14 aberturas seguidas sem cair. Pode
haver um segundo fator que não foi achado, então isto é indício forte, não prova.

### O que não resolveu (teve queda mesmo assim)

Desligar a medição de desempenho; `VK_PIPELINE_CREATE_DISABLE_OPTIMIZATION`; nunca destruir nada da cadeia velha; gravar uma vez, mas na thread
do present; pool com `RESET_COMMAND_BUFFER` e gravação única.

Sem queda, mas com tentativas de menos para concluir (2 a 4 aberturas cada): sem `VkPipelineCache`; `SIMULTANEOUS_USE`; pool separado para a
inicialização das texturas.

### A correção

`Chain::record_next` grava os comandos do próximo uso de cada imagem logo depois do envio, com `ONE_TIME_SUBMIT`. São dois command buffers por
efeito e por imagem, que se revezam. O ReShade também grava a cada quadro.

- `LINUX_RESHADE_STATIC_COMMANDS=1` ao abrir o jogo volta ao comportamento antigo, para medir ou bissectar.
- Custo, no título do A Hat in Time a 1080p com 9 efeitos, três medições intercaladas de cada: a CPU da layer passa de 0,26 a 0,34 ms para 0,86 a
  0,98 ms por quadro. FPS (59,7 a 61,6 contra 60,4 a 62,1) e tempo de GPU ficam iguais.

### O que não foi provado

**Por que** o driver erra. A hipótese é que ele altera no lugar command buffers já gravados (por exemplo, ao trocar um shader pela versão
otimizada em segundo plano) enquanto a GPU os lê; um buffer de um envio só não passaria por isso. Também não se sabe por que o GE-Proton não
travava em novembro.

## Xid 13: a profundidade destruída com a cópia do present na fila (2026-12-25)

**Em uma frase:** ao trocar de cena, o jogo destruía a imagem de profundidade enquanto a cópia que a layer faz dela no present ainda esperava na
fila da GPU, e a GPU lia memória já liberada.

- **Sintoma:** o ATLYSS ficava congelado na passagem da abertura para o menu. No log do sistema: `Xid 13 … Graphics SM Warp Exception …
  MMU Fault`.
- **Por que acontece:** o jogo espera os envios dele antes de destruir a imagem, mas não conhece a cópia da layer, que vai para a fila depois do
  último envio dele. Quanto mais pesada a cadeia, mais cópias ficam na fila: no ATLYSS eram 5, e a espera foi de 85 ms.
- **Correção:** a layer guarda de que imagem cada cópia em andamento leu (`Built::depth_sources`) e, no `vkDestroyImage`, espera essas cópias
  antes de repassar a chamada. A view do resolve MSAA também só sai depois.
- **Contagem** (GE-Proton11-7-x86_64, driver 620.85.02, 1920x1080, cadeia de 9 efeitos): sem a correção, 9 de 9 aberturas com a cadeia já compilada
  caíram (2 delas com a layer do master 9acdd91), e mais 1 do master só com o DepthView; com ela, 0 de 5.
- **Teste:** `scripts/dev.sh smoke-dynamic` destrói e recria a profundidade a cada 5 quadros (`DYN_RECREATE`). Sem a correção, a validation layer
  acusa `VUID-vkDestroyImage-image-01000`.
- **Limite:** `vkFreeMemory` sem `vkDestroyImage` antes não é acompanhado.

## DXVK 3: passes com estrutura encadeada nos anexos (2026-12-25)

**Em uma frase:** o DXVK 3 põe uma estrutura no `pNext` de todos os anexos, a layer passou a recusar partir passes com `pNext`, e os efeitos
recebiam uma profundidade vazia.

- A partir da v3.1 (GE-Proton11-7), cada anexo traz `VkAttachmentFeedbackLoopInfoEXT`. A recusa entrou para não descartar em silêncio uma
  estrutura que a layer não conhece ao reabrir o passe; com o DXVK 3 ela recusava **todos** os passes, e a foto caía na limpeza do começo do quadro.
- A layer agora copia e repete as duas estruturas de anexo que conhece, `VkAttachmentFeedbackLoopInfoEXT` e `VkRenderingAttachmentFlagsInfoKHR`.
  Uma desconhecida continua a bloquear, e o log diz o `sType`.
- **Teste:** `DYN_FEEDBACK_LOOP` no `dynamic_clear`.

## Tela preta com anti-aliasing: o resolve não pode desenhar no command buffer do jogo (2026-12-25)

**Em uma frase:** para resolver uma profundidade MSAA a layer gravava um desenho no meio do command buffer do jogo, trocando o pipeline, o viewport e
os descritores que ele tinha ligado; o jogo seguia desenhando com o estado errado e a tela saía preta.

- **Onde:** ATLYSS com anti-aliasing, GE-Proton11-7. O DXVK 3 liga os heaps de descritores (`VK_EXT_descriptor_heap`) uma vez por command buffer, e
  um `vkCmdBindDescriptorSets` invalida todos. O defeito já existia antes dos patches de dezembro.
- **Correção:** o resolve virou um **passe vazio** com `VkSubpassDescriptionDepthStencilResolve` (Vulkan 1.2 ou `VK_KHR_depth_stencil_resolve`), que
  não liga nada. A foto fica no formato do jogo. Onde o driver não tem isso, o desenho continua, mas só no command buffer da layer no present.
- Como o passe vazio pode ir no meio do quadro, a regra "antes da limpeza N" passou a valer com MSAA também.
- **Teste:** `DYN_KEEP_STATE` no `dynamic_clear`: outro passe desenha sem ligar nada de novo, e o app lê a cor final de volta.
- **Limite:** o passe vazio usa `vkCmdBeginRenderPass`, que só pode ir num command buffer primário.

## A limpeza da cena quando a cena encolhe (2026-12-25)

A regra automática só adota uma limpeza que apaga pelo menos 32 desenhos. No menu do ATLYSS a câmera gira e a cena vai de 57 a 22: abaixo de 32 a
escolha era esquecida, e os efeitos liam a profundidade de depois da limpeza, vazia, até a cena crescer. Agora uma limpeza **já adotada** continua
valendo enquanto apaga mais do que se desenha depois da última limpeza do quadro. Adotar uma do zero ainda exige os 32 desenhos.

## Uma cena escondida no mesmo quadro (2026-12-25, resolvido em 2026-12-27)

Na seleção de save do A Hat in Time a profundidade entregue aos efeitos era a de outra cena. O jogo continua desenhando a do título (893
desenhos), limpa a **mesma** imagem de profundidade e desenha a personagem e a sala por cima (49 desenhos). A regra "a primeira limpeza que
apaga uma parte relevante" fica com a primeira cena, que ninguém vê.

- **Por que contar desenhos não resolve:** no jogo o quadro tem o mesmo formato. Depois da cena ele apaga a profundidade e desenha a interface
  em 3D (15 desenhos), com os mesmos tipos de passe. "O último trecho" erraria ali.
- **O que separa é a tela coberta.** Quando há uma segunda cena candidata (`observe::second_scene`: a profundidade toda é apagada depois da cena
  escolhida, vêm 8 desenhos ou mais, com teste de profundidade, na **mesma imagem de cor**), a layer lê 144 pontos da profundidade do fim do
  quadro (`coverage.rs`). Com 90% deles desenhados e pelo menos 12 valores diferentes, a segunda cena é a que se vê, e a cópia passa a ser a do
  fim do quadro. Ela deixa de valer abaixo de 70%.
- **Relevo** (os 12 valores) existe para não confundir um painel da interface, que enche a tela com uma profundidade só, com uma cena.
- **A mesma imagem de cor** existe para um espelho ou um mapa, desenhado depois numa textura à parte, não tomar o lugar da cena.
- **Custo:** a leitura vai no command buffer da layer, junto dos efeitos, a cada 4 quadros, e só com a segunda cena presente. O resultado é lido
  quando a imagem do swapchain volta, sem esperar a GPU. A troca leva 8 quadros, como as outras.
- **Fora da regra:** imagem com MSAA, e a escolha feita à mão, que continua mandando.
- **Testes:** `smoke-dynamic` com `DYN_SECOND_SCENE` (tela toda, canto e painel liso, em D32, D24 e D16, com a validation layer), e os quadros
  gravados no jogo em `observe.rs`. O diagnóstico mostra "cobertura do fim do quadro".

## Rocket League: um quadro de atraso, por duas causas (2026-12-26)

**Em uma frase:** a layer não conseguia copiar a profundidade no ponto certo do quadro, e a regra recuava para a que sobrou do quadro anterior.

- **O sinal:** com a câmera girando, a profundidade ficava deslocada da imagem. A 60 FPS, no mesmo trecho de um replay, em 10 de 15 fotos de cor e
  profundidade do mesmo quadro (de 2 a 14 px). Com a layer de antes da fase 1, em 0 de 15.
- **Causa 1, uma flag nova.** O DXVK 3.1 liga `VK_RENDERING_LOCAL_READ_CONCURRENT_ACCESS_CONTROL_BIT_KHR` no passe quando um alvo dele também pode ser
  lido como input attachment. A fase 1 passou a recusar passes com flags desconhecidas, e nenhum passe da cena era mais partido (antes, 17.603 numa
  sessão). As flags que descrevem o passe inteiro agora são repetidas na reabertura (`REPEATABLE_FLAGS`, em `hooks/clears.rs`). O log diz o valor
  da flag que impedir: se outro jogo cair nisso, é essa que falta avaliar.
- **Causa 2, a regra.** Com uma consulta aberta o passe não pode mesmo ser partido (o log de 08/11), e a regra tomava por "a cena é apagada aqui" uma
  limpeza que só apaga o estêncil. Agora (`scene_depth`), se a limpeza relevante não dá para partir, só apaga o estêncil, e nada dela em diante apaga
  a profundidade, a cena chega inteira ao fim do quadro (`Kept`), e a cópia sai na hora dos efeitos. A foto é a mesma imagem, então nada é
  reconstruído. Sem poder partir o passe: 21 de 30 fotos deslocadas antes, 0 de 30 depois.
- **Por que não "ignorar toda limpeza de estêncil":** no A Hat in Time a limpeza da cena também é só de estêncil, e dá para partir. Ela é o marco
  estável do quadro (sempre a 2); a que apaga a profundidade de verdade muda de número (13, 7, 11...).
- **Por que não "sempre a do fim do quadro":** na explosão de um gol o jogo apaga a profundidade no meio do quadro e desenha mais uns 50 objetos. Nesse
  segundo a do fim está vazia, e a regra volta a copiar antes da limpeza. Nos quadros até ela ser adotada, quem cobre é a cópia por passe.
- **Histerese:** sair de uma limpeza para `Kept` leva 8 quadros, como qualquer troca, e não os 600 do esquecimento: a foto da limpeza que sumiu não
  seria mais renovada. A cópia por passe também sai na hora quando as limpezas provam que a cena está inteira.
- **Testes:** `smoke-dynamic` com `DYN_LOCAL_READ` liga a flag de verdade e roda com a validation layer. `scene_depth`, `AutoClear` e `AutoPass` têm
  testes em `observe.rs`, com os padrões gravados no jogo.
- **Quem escolheu "Antes da limpeza 1" à mão** no Rocket League continua com um quadro de atraso até voltar para a escolha automática.

## Orientação automática nos jogos da Unity (2026-12-25)

A Unity, quando desenha a cena numa textura em vez de direto na tela, espelha a projeção: a profundidade fica guardada de cabeça para baixo. Um
mesmo jogo tem telas dos dois jeitos, e a opção de anti-aliasing muda quais. Medido no ATLYSS (GE-Proton11-7, 1080p), com a cor e a profundidade do
mesmo quadro:

| tela | sem anti-aliasing | com anti-aliasing (8 amostras) |
|---|---|---|
| menu | de cabeça para baixo | de cabeça para baixo |
| seleção de personagem | **de pé** | de cabeça para baixo |
| jogo | de cabeça para baixo | de cabeça para baixo |

Nenhum valor de `RESHADE_DEPTH_INPUT_IS_UPSIDE_DOWN` serve para as três telas; quem usava o preset tinha de trocar a definição a cada uma.

- **O sinal**: a Unity modela tudo com a frente no sentido horário. Espelhada a projeção, os triângulos que o descarte por face deixa passar
  aparecem no sentido anti-horário. O sentido à vista sai do que o jogo já declara (`frontFace` × `cullMode`, do pipeline ou de
  `vkCmdSetFrontFace`/`vkCmdSetCullMode`), sem ler nenhum pixel. Desenhos sem descarte (interface, telas cheias) não votam.
- **A decisão** (`observe::unity_vote` e `Orientations`): três quartos dos triângulos de um quadro para um lado são um voto, e os votos somam por
  imagem. Uma cena cheia decide no primeiro quadro; a tela de carregamento do Haste, com 4 objetos, em dois. Uma orientação firme só muda depois de
  vários quadros seguidos do outro lado. Uma imagem nova começa com a da última usada, para a troca de cena não piscar.
- **A correção**: a foto da profundidade sai espelhada (`vkCmdBlitImage` com o Y invertido no lugar de `vkCmdCopyImage`; com MSAA, o resolve cai
  numa imagem intermediária e é ela que se copia espelhada) quando a orientação guardada discorda da que os efeitos esperam, isto é, da definição com
  que os bundles foram compilados. Por isso um preset com `UPSIDE_DOWN=1` e outro sem dão a mesma imagem.
- **Só nos jogos da Unity** (`UnityPlayer.dll`/`.so` no processo): a frente horária é convenção dela, não do Vulkan. `LINUX_RESHADE_AUTO_UPSIDE=0`
  desliga (nas opções de inicialização, vale para sempre naquele jogo), `=1` liga em qualquer jogo, e `lrctl depth policy upside=on|off` muda na hora.
- Medido: ATLYSS, triângulos horários/anti-horários 0/42 no menu, 90/0 na seleção sem anti-aliasing e 0/90 com, 0/988 no jogo; Haste (Vulkan
  nativo), 2/189 no menu. Com a correção a profundidade ficou de pé em todas as medidas; sem ela, só na seleção sem anti-aliasing.
- De pé sem e com a correção, sempre com a cor e a profundidade do mesmo quadro: ATLYSS 2 de 12 e 12 de 12 (três telas, com e sem anti-aliasing);
  Haste 0 de 6 e 6 de 6 (menu); Slime Rancher 2 0 de 4 e 4 de 4 (menu e jogo), e 18 de 18 numa rajada durante o jogo.
- Fora da Unity o sinal engana: no A Hat in Time (Unreal) são 0 horários e 1.614 anti-horários com a imagem de pé.
- O decisor em shadow mode deduz a orientação pelo caminho da **cor** até a tela, e um gerador de quadros muda esse caminho: no Haste com o LSFG-VK
  ele afirma "de pé" com margem 3,0 enquanto a imagem está de cabeça para baixo. A dimensão `upside` dele não deve ser promovida.
- O diagnóstico (`lrctl layers`) diz os votos, a orientação guardada, a que os efeitos esperam e quantas fotos saíram como estavam e espelhadas.
- Falta conferir: um jogo da Unity que use a mesma imagem de profundidade nas duas orientações (a troca leva cerca de 9 quadros).
