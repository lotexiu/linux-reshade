# Anti-cheat e segurança: o que a layer faz e o que não faz

Resumo honesto, sem promessa: **nenhum anti-cheat aprovou este programa** e não há
whitelist. Se um jogo online com anti-cheat é importante para você, a recomendação é
não usar — ou usar só offline. O autor testa Rocket League apenas em modo offline.

## O que a layer faz dentro do processo do jogo

- É uma **layer Vulkan implícita** pelo mecanismo oficial do loader (manifesto JSON em
  `~/.local/share/vulkan/implicit_layer.d`), não um hook binário nem `LD_PRELOAD`.
  Só carrega quando o jogo abre com `LINUX_RESHADE=1` (e `LINUX_RESHADE_DISABLE=1`
  desliga mesmo instalada). Sem a variável, ela não entra no processo.
- No `vkQueuePresentKHR`, executa a cadeia de efeitos de pós-processamento sobre o
  quadro já renderizado, antes de apresentar. Os efeitos são bundles SPIR-V compilados
  **fora** do jogo pelo `fx2spv`; nenhum compilador e nenhum código de terceiro roda
  dentro do jogo.
- Quando o jogo é **armado para profundidade** (`LINUX_RESHADE_DEPTH=1` ou o marcador
  que o controle cria porque o preset usa depth), observa imagens de profundidade,
  escolhe uma candidata e a copia/amostra para os efeitos que leem `DEPTH`.
  Sem armar, não observa profundidade.
- Lê escolha, parâmetros e plano de uma memória compartilhada em `/dev/shm` escrita
  pelo painel/`lrctl`, e publica um status (resolução, formato, estado das técnicas).
- Captura o quadro (com e sem efeitos) quando você pede pelo atalho ou `lrctl screenshot`.

## O que ela não faz

- **Não lê input**: teclado/mouse e atalhos ficam no app de controle, fora do jogo.
  Fontes de mouse/teclado dos efeitos ficam no valor padrão.
- Não intercepta desenhos para esconder HUD, não substitui texturas, não altera
  memória, rede nem arquivos do jogo, e não grava nada na pasta do jogo.
- Não tem add-ons/plugins: nenhum código de terceiro é carregado no processo.
- Não se esconde: o manifesto, a biblioteca em `~/.local/share/linux-reshade/lib` e o
  daemon são arquivos comuns do seu usuário, removíveis (ver
  [instalação e desinstalação](instalacao.md)).

## Por que isso não é uma garantia

Um anti-cheat pode, em princípio, tratar qualquer código extra no processo — inclusive
uma layer Vulkan legítima — como violação, e as políticas mudam sem aviso. Depth, em
particular, é a feature sensível (permite efeitos que "enxergam" através de paredes),
por isso é opt-in por jogo e desligada por padrão. Comparação útil: o ReShade do
Windows tem uma build assinada com add-ons limitados justamente por causa de
anti-cheat; aqui não existe equivalente assinado.

Política do projeto: testes só em jogos offline; nada de contornar anti-cheat; se um
jogo passar a bloquear layers, o caminho é documentar e desligar naquele jogo
(`LINUX_RESHADE_DISABLE=1`), não disfarçar.
