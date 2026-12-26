# Caminhos combinados (a retomar)

Revisado em 2026-12-22: itens feitos marcados; a ordem abaixo é a combinada em novembro, não uma fila rígida.

Ordem combinada em 08/11/2026:
1. ~~Teste no A Hat in Time com `GE-Proton11-7-dxvk-exp`~~ **feito (08/11): não travou**; o DXVK do Experimental não é a causa, sobra o resto do Proton Experimental (ver `docs/arquitetura/depth.md`).
2. **Atualizar a máquina para o Fedora 45** (a versão nova que outras pessoas devem começar a usar) e conferir instalação, layer, atalhos e AppImage nela.
3. **Testar o contador de desempenho e os efeitos básicos em jogo** (ver `docs/usuario/efeitos-embutidos.md`).
4. Facilitar o uso e preservar FPS (ver abaixo).

## Antes do resto: arrumar a casa (pedido de 08/11/2026; o usuário vai atualizar a máquina para o Fedora 45 antes de seguir)
1. ~~**Troca de idioma que não aplica direito:**~~ **feito (22/11)**: a janela de Configurações não era do programa (`application()` vazio), então o pedido de troca nunca chegava à principal, e depois, ao associá-la, sobrava uma Configurações antiga; o modelo também guardava textos já traduzidos. Corrigido e coberto por `lrpanel --switch-language` no `ui-smoke`. Descrição original: a janela de Configurações atualiza, mas a janela principal não (a troca cria uma instância nova na configuração em vez de
   atualizar a principal). Validar com calma o fluxo inteiro (catálogo, `LR_LANG`, `ui.ini`, janela principal, páginas em pilha, diálogos abertos) e cobrir com teste.
2. **Reorganização do projeto**, para ficar mais intuitivo e fácil de manter: estrutura de pastas e módulos, menos código repetido, legibilidade, fronteiras claras entre
   crates (layer, postfx, painel, gui, control, ipc...). O usuário acha este projeto o mais diferente e menos intuitivo entre os que conhece.
   **Antes de mexer, fazer uma pesquisa** de como projetos maiores parecidos organizam isso (layers Vulkan, workspaces Rust grandes, apps GTK) e propor o desenho;
   só então migrar, em passos pequenos e com os testes passando a cada um.

## Facilitar o uso
- ~~Botão que copia `LINUX_RESHADE=1 %command%` para as opções de inicialização da Steam.~~ **feito** (painel).
- ~~Lembrar a profundidade escolhida por jogo por assinatura~~ **feito (fase 4, 22/12)**: assinatura versionada `sig1:`, escolha completa no `game.ini` (candidata + captura + reversed/upside-down), migração do `candidate:N` antigo.
- ~~Lista de passes sem corte~~ **feito (fase 4, 22/12)**: passes/limpezas estruturados no status e diagnóstico completo em arquivo separado (`lrctl depth diag`, botão no painel); o texto de 700 caracteres virou fallback.
- `lrctl doctor` e exportar diagnóstico: **parte barata feita (fase 7, 22/12)** — checks nomeados ok/aviso/falha com o que fazer (arquitetura, sessão, loader/ICD Vulkan, layer instalada, pasta de dados, compilador/efeitos, daemon, jogos abertos com estado/shadow de depth, Proton Experimental, Xid recentes se legíveis), saída humana e `--json`, e `lrctl doctor export [arquivo] [--yes]` com prévia e redação (caminho de casa, usuário, pid e ids longos fora; só grava com `--yes`). Falta do "completo": distribuição/driver detalhados, spirv-opt, portal e log da layer. Estado por técnica preciso também entrou: arquivo que não existe ≠ recusa conhecida da análise ≠ não compilado ≠ aguardando depth.
- ~~Aviso no painel para o Proton Experimental~~ **feito**: detecção por `/proc` com confiança declarada, aviso não-bloqueante, modo seguro por jogo (automático no Experimental detectado, manual manda) adiando troca que recriaria a cadeia para a próxima abertura, e `lrctl proton`. Xid 69 **corrigido em 25/12**: a layer reenviava comandos gravados uma vez, e a falha também aparecia num jogo nativo (ver `docs/arquitetura/depth.md`). Falta decidir quando o modo seguro deixa de ligar sozinho. Detecção de Xid nova continua fora.
- Presets prontos por faixa (Leve, Médio, Pesado); importar/exportar presets do ReShade.

## Preservar FPS (ideias, da que mais ajuda à que menos)
1. ~~Mostrar o custo de GPU de cada efeito no painel.~~ **feito** (aba Desempenho e, na fase 6, na linha do efeito com a medição ligada; a cópia de profundidade do present entrou na medição e `lrctl stats export` exporta a série).
2. Guarda de FPS: se o tempo de quadro passar de um limite, reduzir a qualidade (macro) ou desligar o efeito mais caro, e voltar quando sobrar folga.
3. Pular trabalho que não aparece (menus sem cena 3D; só copiar profundidade se algum efeito a usa).
4. Texturas temporárias de efeitos diferentes dividindo a mesma memória.
5. Ping-pong A/B no lugar da cópia do frame por etapa (9/27 cópias por quadro numa cadeia de 9 etapas virariam 1–2): desenho e gate em `docs/arquitetura/eficiencia.md`; só implementar se o baseline na GPU real passar do critério definido lá.

## Adiados
- Ubuntu (visto em um teste: atalhos não funcionaram e as mudanças de efeito só valiam na abertura do jogo): depois do Fedora 45; ver `docs/usuario/instalacao.md`.
- Seleção automática de profundidade por pontuação e estabilidade: coleta/assinatura/telemetria prontas (fase 4) e decisor novo em **shadow mode** (fase 5, passo 1: só loga/publica divergência e abstenção, a cascata continua mandando); ele só passa a decidir depois de paridade em shadow com dados de vários jogos.

## Pendente do overlay
- O ícone de "processando" no jogo existe (marcador `busy-*` na pasta de estado enquanto o vigia compila, e a cadeia sendo montada); falta ver em jogo se aparece nos momentos certos.
