# Eficiência dos efeitos e o que o runtime pode oferecer

Medido na GPU real (RTX 3060), 1920x1080, cadeia do preset "10 RTGI completo com especular", profundidade falsa, 60 quadros,
com `LINUX_RESHADE_CHAIN_PROFILE=1` (teste `a_chain_of_compiled_bundles_runs`, usando os bundles do cache, que têm as imagens).
Soma 34 ms; no jogo a cadeia roda mais leve porque a GPU está em outro estado de clock, mas a proporção é a mesma.

| Efeito | ms | Onde gasta |
|---|---|---|
| RTGI Diffuse | 10,1 | traçado (`TraceWrapCubicCS` 5,1), pirâmide de profundidade própria (`DownsampleDepthCS` 1,8), reprojeção temporal 0,9 |
| DOF | 6,0 | momentos em mipmap (`DownsampleMomentsPS` 2,4), bokeh 0,7, filtros |
| RTGI Specular | 5,9 | pirâmide Hi-Z própria (`SpecularHiZDownsampleCS` 2,3), traçado 0,9, radiância em mip 1,0 |
| Launchpad | 4,6 | escrita de features e profundidade (1,8), normais (1,0), albedo (0,9) |
| Sharpen | 2,3 | um passe só (`MainPS`) |
| ExposureFusion | 1,8 | pirâmide Retinex |
| FilmGrain | 1,7 | `ApplyGrainCS` 1,0 + `ResolvePS` 0,8: grão de química do filme |
| ReGrade | 1,6 | aplicação da LUT |

## Aviso sobre estes números

Os milissegundos acima vêm do teste da cadeia fora do jogo e **só valem como proporção**. Lá, um passe que só devolve a imagem
(`tex2Dfetch` e escrita) custa 1,6 ms a 1080p e um que escreve uma cor constante 0,69 ms; o custo cresce com os pixels (0,39 ms a
540p, 1,6 a 1080p, 6,5 a 2160p), mas é muito maior do que a GPU deveria gastar nisso. O teste mede com a GPU num estado diferente do
do jogo, então a conclusão "o Sharpen e o grão custam muito mais do que um sharpen simples" **não está provada**: um passe trivial
já custa 1,6 ms ali. O custo real por efeito vem do jogo aberto (`lrctl stats on`, que lista a GPU de cada etapa).

## Medido no jogo (Roblox/Sober, 1920x1080, preset 10, `lrctl stats on`)

GPU dos efeitos: **18,05 ms** por quadro: RTGI Diffuse 8,07, RTGI Specular 3,34, Launchpad 2,77, DOF 2,17, e menos de 0,5 cada:
Sharpen 0,39, FilmGrain 0,45, SMAA 0,36, ExposureFusion 0,34, ReGrade 0,14. Então o piso de um passe é cerca de 0,1 a 0,4 ms (o teste
fora do jogo inflava isso de 4 a 10 vezes) e Sharpen/grão **não** são o problema: só os dois RTGI, o Launchpad e o DOF pesam.

Nesta cena o jogo roda a 45 quadros/s com e sem efeitos (21,9 ms sem, 23,2 ms com): ela é limitada pelo processador do jogo e a GPU dos
efeitos se esconde atrás disso. Acelerar os efeitos só aparece em cenas limitadas pela GPU (por exemplo o minigame a 240 quadros/s).

## O que se repete entre efeitos (e o runtime pode dar uma vez só)

- **Pirâmides de profundidade**: Launchpad, RTGI Diffuse e RTGI Specular cada um monta a sua (`DownsampleDepth` 1,8 ms,
  `HiZ` 2,3 ms, features do Launchpad 1,8 ms). Um serviço do runtime que entregasse profundidade linear e a pirâmide
  (mín/máx e média) como textura nomeada, calculada uma vez por quadro, tiraria perto de 4 ms desta cadeia.
- **Normais**: o Launchpad as calcula; qualquer efeito de luz que não use o Launchpad as calcularia de novo.
- **Histórico temporal**: cada efeito temporal (RTGI, Specular) cria e troca (ping-pong) as próprias texturas de quadro anterior.
- **Ruído azul**: texturas de arquivo carregadas e amostradas por cada efeito.

## Recursos do runtime que servem a qualquer efeito (sem ser feitos para um efeito só)

1. **Cache de pipelines em disco** (feito). Montar a cadeia do preset 10 levou 320 ms com o cache frio do driver e 116 ms com o
   nosso cache quente; na primeira sessão sem cache do driver (Flatpak) chegou a 4,7 s. Vale para todos os efeitos e atenua o
   congelamento ao trocar de preset.
2. **Serviços de profundidade**: semânticas novas (`LINEARDEPTH`, `DEPTHMIPS`, `NORMALS`) que o runtime preenche uma vez por quadro,
   em meia resolução quando o efeito aceitar. É o recurso de maior retorno medido.
3. **Escala de qualidade global**: uma constante (especialização) que reduz as texturas internas de todos os efeitos (1x, 1/2, 1/4)
   e um modo "orçamento de GPU" que ajusta a escala sozinho com a medição de tempo por passe que a layer já faz.
4. **Histórico gerenciado**: anotação `history = N` numa textura, e o runtime cuida da troca e do reinício quando a resolução muda.
5. **Execução alternada**: anotação para um passe rodar a cada N quadros (ou em tabuleiro) e reaproveitar o resultado, útil para
   GI, bloom, adaptação de exposição.
6. **Formato dos alvos intermediários**: trocar RGBA16F por R11G11B10F nos intermediários cujo alfa nunca é lido (menos banda).
7. **Subgrupos (wave ops)** nos passes de compute quando a GPU tem, para reduções e pirâmides.

## Candidatos a versão nova (do mais caro, melhor do grupo)

1. **GI difusa** (RTGI Diffuse): usar o serviço de profundidade, traçar em meia resolução com reconstrução, histórico gerenciado.
2. **DOF**: momentos em passe único de compute com subgrupos, bokeh em meia resolução.
3. **Sharpen** e **grão**: a medição fora do jogo não mostra que sejam caros (ver o aviso); decidir depois de medir no jogo.

Ordem sugerida: serviços de profundidade (2), escala de qualidade (3), depois a GI.

## Medição e contagens por quadro (fase 6, 2026-12-22)

A medição (`lrctl stats on`) agora cobre também a cópia de profundidade feita na hora dos efeitos, com carimbo próprio: o total da
cadeia é a soma dela com as etapas (antes a cópia entrava antes do primeiro carimbo e não aparecia). O custo de cada técnica aparece
na linha do efeito no painel, só com a medição ligada, e `lrctl stats export [--csv|--json] [--seconds N]` exporta a série publicada
(uma amostra por segundo, médias de 1 s da layer — não é medição por quadro). Limites declarados: a granularidade é por etapa
(técnica), não por passe dentro dela; e se a foto da profundidade sai no ponto de captura (limpeza/passe), a cópia roda no command
buffer do jogo e o intervalo "depth copy (at present)" fica perto de zero — esse custo não está na série.

Contagens gravadas por quadro numa cadeia sintética de 9 etapas que amostram `COLOR` e escrevem no frame (teste
`crates/postfx/tests/counts.rs`, alvo em repouso `TRANSFER_SRC`; no swapchain real o repouso é `PRESENT_SRC_KHR` e a transição de
volta fica, então lá são 6 chamadas de barreira por etapa UNORM; em sRGB, 5 por etapa mais 5 na cadeia inteira):

| Cadeia | Cópias | Chamadas de barreira | Barreiras globais (ALL/ALL) | Imagens de quadro alocadas |
|---|---|---|---|---|
| 9 etapas UNORM, antes | 9 | 54 | 9 | 9 |
| 9 etapas UNORM, depois | 9 | 45 | 0 | 9 |
| 9 etapas sRGB, antes | 27 | 99 | 9 | 18 |
| 9 etapas sRGB, depois da fase 6 | 27 | 81 | 0 | 18 |
| 9 etapas sRGB, com a imagem de trabalho da cadeia | 11 | 49 | 0 | 10 |

O que mudou: só a variante de `COLOR` que o passe lê é copiada/alocada (antes a UNORM sempre, e a sRGB se qualquer sampler fosse
sRGB); transições para o layout em que a imagem já está saem; barreiras consecutivas com os mesmos estágios viram uma chamada; os
estágios/máscaras foram estreitados um a um (profundidade, cópia da foto, resolve MSAA, mipmaps, compute, barreira inicial) com a
validation layer limpa a cada passo; mipmaps só são gerados se algum consumidor amostra nível acima do 0; o resolve MSAA sai uma vez
por quadro (último passe conhecido, reserva no present) em vez de depois de cada passe. Nenhum ganho em ms é afirmado aqui: tempo de
GPU real só se mede na máquina do jogo, com o roteiro de baseline do relatório da fase. As cópias em si continuam: 9 por quadro
UNORM e 11 sRGB nesta cadeia são, a 1080p, 74,6 MB e 91,2 MB escritos por quadro (o dobro de tráfego contando a leitura); a
1440p, 132,7 MB e 162,2 MB; a 4K, 298,6 MB e 365,0 MB. Eram 27 cópias em sRGB (223,9 MB a 1080p) até 2026-12-26.

### Alvo sRGB: uma imagem de trabalho para a cadeia inteira (2026-12-26)

Alguns jogos entregam o swapchain em sRGB (dos testados, o Haste; os outros usam UNORM). Os efeitos esperam os bytes já
codificados, como num UNORM, então trabalham numa imagem UNORM e os bytes entram e saem por cópia. Cada etapa tinha a sua e fazia as
duas cópias, o que dava 2N cópias de tela cheia a mais que a mesma cadeia em UNORM. Agora a imagem é da cadeia (`Shared::work`): só a
primeira etapa traz o quadro e só a última o devolve (`effect::Place`), e são 2 a mais, seja qual for o N. Entre as etapas ela repousa
em `TRANSFER_SRC_OPTIMAL`, e a barreira global do começo de cada etapa torna visível o que a anterior escreveu.

Quem é a primeira e a última muda quando uma etapa é pulada (sem suporte), entra ou sai. A cadeia acerta isso ao ficar pronta
(`Chain::settle_places`) e só regrava os comandos de quem mudou de papel; se uma gravação falhar, `ensure_recorded` tenta de novo antes
do envio. A medição por etapa continua valendo: a entrada conta na primeira etapa e a saída na última.

Medido na RTX 3060 sem jogo (tempo de GPU da cadeia, mediana de 5 rodadas intercaladas, alvo sRGB): preset leve (SMAA, LumaSharpen,
Vibrance) de 1077 para 947 µs a 1080p e de 1840 para 1620 µs a 1440p, 12% a menos; preset pesado (8 efeitos) de 15,25 para 14,83 ms e de
26,83 para 26,04 ms, 3% a menos. Em UNORM não há diferença. As cópias e barreiras do leve caíram de 394 para 263 µs a 1080p.

CPU do present (peças do postfx, 9 etapas, benchmark manual em `counts.rs`, release, máquina de desenvolvimento): ~1,09 µs/quadro
antes, ~0,36–0,38 µs depois de reaproveitar as listas do envio e os buffers das fontes do runtime; os uniforms do plano e os
publicados só são reescritos quando mudam (por imagem do swapchain).

### Ping-pong (não implementado; gate)

A maior economia restante seria não copiar o frame a cada etapa: duas imagens de trabalho A/B e cada etapa lendo de uma e
escrevendo na outra, com 1–2 cópias por quadro no total (entrar e sair) em vez de 9/27. Nem toda etapa encaixa: quem lê e escreve o
mesmo pixel com blend/`preserves_frame`, `discard` (SMAA), escrita sRGB espelhada, compute/storage sobre o frame, temporal/histórico
que lê o próprio resultado, passes que escrevem em texturas próprias ou viewport parcial caem no caminho atual (cópia), e a cadeia
vira uma sequência de trechos ping-pong separados por etapas de cópia. Só vale implementar se o baseline na GPU real mostrar que
cópias+barreiras são uma fatia relevante do tempo da cadeia: critério definido antes — com a medição ligada, numa cena fixa e
preset fixo, a soma das etapas que só copiam/amostram (ou a diferença entre a cadeia sRGB e a mesma em UNORM) passar de ~10% do
tempo de GPU da cadeia a 1080p e a 1440p, com capturas antes/depois dos casos que não encaixam conferindo o mesmo resultado. Abaixo
disso, o risco de sincronização e de divergência visual não se paga.
