//! Observação da profundidade do jogo (etapa D1 do `docs/arquitetura/depth.md`): só olha, não muda nada no que o jogo desenha.
//!
//! A layer acompanha as imagens de profundidade, os passes de renderização que as usam e os desenhos feitos em
//! cada passe, junta o que os command buffers enviados à fila fizeram num quadro (como o ReShade faz em
//! `vkQueueSubmit`) e, no present, publica as candidatas a "profundidade da cena" para o app de controle.
//!
//! Só trabalha quando ligado (`LINUX_RESHADE_DEPTH_OBSERVE=1` nesta etapa; depois, quando o plano tem uma técnica
//! que lê profundidade): desligado, cada gancho é uma leitura atômica e a chamada segue para o próximo elo.
//! A criação de imagens, views, framebuffers e render passes é sempre anotada: é rara e não dá para recuperar depois.

mod change_log;
mod characterization;
mod coverage;
mod hooks;
pub mod observe;
mod resolve;
mod screen;
pub(crate) mod shadow;
mod snapshot;

pub use hooks::{destroy, end_frame, intercept_name};
pub(crate) use snapshot::{PresentCopy, copy_for_present, note_photo_age};

use ash::vk;
use observe::{ClearRecord, ColorAttachment, FrameStats, ImageInfo, LoadOp, PassRecord, StoreOp, TransferRecord, ViewportInfo};
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use vk_layer::guard::{MutexRecover as _, RwLockRecover as _};

/// Hash barato para handles do Vulkan (inteiros de 64 bits): o padrão (SipHash) custa mais que o resto do gancho de desenho.
#[derive(Default, Clone, Copy)]
pub(crate) struct IdHasher(u64);

impl std::hash::Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = (self.0 ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3);
        }
    }

    fn write_u64(&mut self, value: u64) {
        // Os handles têm os bits baixos fixos (alinhamento): a multiplicação espalha o resto.
        self.0 = (value ^ (value >> 15)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}

pub(crate) type FastMap<K, V> = HashMap<K, V, std::hash::BuildHasherDefault<IdHasher>>;

const CMD_SHARDS: usize = 16;

/// O estado de cada command buffer em gravação. Dividido em partes com um `Mutex` cada: o jogo grava command buffers em várias threads,
/// e um `Mutex` só para todos fazia uma esperar a outra a cada desenho.
pub(crate) struct CmdMap {
    shards: [Mutex<FastMap<u64, CmdState>>; CMD_SHARDS],
}

impl CmdMap {
    fn new() -> Self {
        Self { shards: std::array::from_fn(|_| Mutex::new(FastMap::default())) }
    }

    /// A parte onde mora o command buffer `cmd` (o handle bruto).
    pub(crate) fn lock(&self, cmd: u64) -> std::sync::MutexGuard<'_, FastMap<u64, CmdState>> {
        self.shards[((cmd >> 4) ^ (cmd >> 11)) as usize % CMD_SHARDS].lock_recover()
    }

    /// O command buffer foi liberado/resetado: o estado gravado não vale mais (e um handle
    /// reusado não pode herdar passes de outro command buffer).
    pub(crate) fn remove(&self, cmd: u64) {
        self.lock(cmd).remove(&cmd);
    }
}

/// Quais command buffers nasceram de cada pool. Sem isto, `vkDestroyCommandPool` e
/// `vkResetCommandPool` não têm como saber quais estados de gravação apagar — os command
/// buffers somem sem passar por `vkFreeCommandBuffers`.
#[derive(Default)]
pub(crate) struct CommandPools {
    pools: Mutex<HashMap<u64, std::collections::HashSet<u64>>>,
}

impl CommandPools {
    pub(crate) fn track_pool(&self, pool: u64) {
        self.pools.lock_recover().entry(pool).or_default();
    }

    pub(crate) fn track_buffers(&self, pool: u64, buffers: &[u64]) {
        self.pools.lock_recover().entry(pool).or_default().extend(buffers.iter().copied());
    }

    /// Os command buffers do pool (para resetar o estado de todos sem esquecer o pool).
    pub(crate) fn buffers_of(&self, pool: u64) -> Vec<u64> {
        self.pools.lock_recover().get(&pool).map(|b| b.iter().copied().collect()).unwrap_or_default()
    }

    /// Command buffers liberados: saem do pool. Devolve os que estavam anotados (os demais
    /// também têm o estado apagado por quem chama: liberar é liberar).
    pub(crate) fn forget_buffers(&self, pool: u64, buffers: &[u64]) {
        if let Some(known) = self.pools.lock_recover().get_mut(&pool) {
            for buffer in buffers {
                known.remove(buffer);
            }
        }
    }

    /// O pool foi destruído: devolve os command buffers que morriam com ele.
    pub(crate) fn forget_pool(&self, pool: u64) -> Vec<u64> {
        self.pools.lock_recover().remove(&pool).map(|b| b.into_iter().collect()).unwrap_or_default()
    }
}

/// Como os pipelines gráficos comparam a profundidade.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Compare {
    #[default]
    Unknown,
    Less,
    Greater,
    Other,
}

/// O que um render pass faz com a profundidade.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RenderPassInfo {
    /// Índice do anexo de profundidade (nos anexos do framebuffer).
    pub depth_attachment: u32,
    /// Um bit por subpasse que usa profundidade (ver [`subpass_mask`]).
    pub depth_subpasses: u32,
    pub load: LoadOp,
    pub store: StoreOp,
    /// O layout em que o passe deixa o anexo de profundidade (o `finalLayout` do render pass).
    pub final_layout: i32,
    /// Os anexos do render pass (até 8; formato/load/store por índice de anexo).
    pub attachments: [ColorAttachment; 8],
    pub attachment_count: u8,
}

impl RenderPassInfo {
    /// O subpasse `n` usa a profundidade? (Do 32º em diante os subpasses dividem o último bit.)
    pub(crate) fn has_depth_in(&self, n: u32) -> bool {
        self.depth_subpasses >> n.min(31) & 1 == 1
    }
}

/// Um bit por subpasse, ligado nos que `used` diz; do 32º em diante todos dividem o último.
pub(crate) fn subpass_mask(used: impl Iterator<Item = bool>) -> u32 {
    used.enumerate().filter(|(_, used)| *used).fold(0, |mask, (n, _)| mask | 1 << n.min(31))
}

/// O que se sabe de um pipeline gráfico para a observação: comparação de profundidade e viewport
/// fixo (quando não é estado dinâmico).
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct PipelineInfo {
    pub compare: Compare,
    pub viewport: Option<ViewportInfo>,
    pub dynamic_viewport: bool,
    /// `VkFrontFace` e `VkCullModeFlags` fixos no pipeline (`None` = estado dinâmico, ou o pipeline não os declara).
    pub front: Option<i32>,
    pub cull: Option<u32>,
}

/// Um estado de rasterização em vigor num command buffer, e se veio fixo de um pipeline (o que vem de um `vkCmdSet*` continua valendo
/// quando o próximo pipeline o deixa dinâmico; o que veio de outro pipeline, não).
#[derive(Debug, Clone, Copy)]
pub(crate) struct RasterState<T>(Option<(T, bool)>);

impl<T> Default for RasterState<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<T: Copy> RasterState<T> {
    pub(crate) fn set(&mut self, value: T) {
        self.0 = Some((value, false));
    }

    pub(crate) fn bind(&mut self, from_pipeline: Option<T>) {
        match from_pipeline {
            Some(value) => self.0 = Some((value, true)),
            None => self.0 = self.0.filter(|(_, fixed)| !fixed),
        }
    }

    pub(crate) fn get(&self) -> Option<T> {
        self.0.map(|(value, _)| value)
    }
}

/// O que se gravou num command buffer.
#[derive(Default)]
pub(crate) struct CmdState {
    pub passes: Vec<PassRecord>,
    pub current: Option<PassRecord>,
    pub compare: Compare,
    /// A face da frente e o descarte por face em vigor (dizem o sentido dos triângulos que aparecem).
    pub front: RasterState<i32>,
    pub cull: RasterState<u32>,
    /// Mudanças de layout de imagens de profundidade, na ordem de gravação (passes e barreiras).
    pub layouts: Vec<(u64, i32)>,
    /// O passe em gravação que desenha na imagem do swapchain, e os que já terminaram.
    pub screen_current: Option<screen::ScreenPass>,
    /// O passe de renderização dinâmica em gravação sobre a imagem de profundidade observada (para poder parti-lo).
    pub rendering: Option<RenderingCopy>,
    /// Consultas, renderização condicional e transform feedback abertos desde que o passe de renderização dinâmica começou: partir o passe
    /// com um deles aberto é inválido (têm de acabar na mesma instância de passe).
    pub open_scopes: u32,
    pub screen_passes: Vec<screen::ScreenPass>,
    /// Limpezas e transferências gravadas, na ordem (contam na submissão, não na gravação).
    pub clears: Vec<ClearRecord>,
    pub transfers: Vec<TransferRecord>,
    /// O viewport dinâmico/fixo em vigor neste command buffer.
    pub viewport: Option<ViewportInfo>,
    /// Cópias para a foto gravadas neste command buffer (contam na submissão).
    pub snapshot_copies: u32,
    /// Sequência de passes/limpezas dentro do command buffer.
    pub seq: u32,
    /// Desenhos gravados neste command buffer (contam na submissão, não na gravação).
    pub draws: u32,
    /// Os desenhos gravados sem um passe de profundidade próprio aberto: num secundário que continua o passe do primário
    /// (`RENDER_PASS_CONTINUE`), são os desse passe, e entram nele no `vkCmdExecuteCommands`.
    pub loose: LooseDraws,
}

/// Desenhos sem passe próprio de um command buffer (ver `CmdState::loose`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct LooseDraws {
    pub draws: u32,
    pub vertices: u64,
    pub indirect: u32,
    pub greater: u32,
    pub less: u32,
    pub clockwise: u32,
    pub counter_clockwise: u32,
}

impl CmdState {
    /// Registra uma limpeza: numera na sequência e calcula os desenhos do segmento dentro deste
    /// command buffer, que são os da imagem até aqui (contando os do passe aberto, para
    /// `vkCmdClearAttachments` no meio dele) menos os que as limpezas anteriores dela já apagaram.
    pub(crate) fn push_clear(&mut self, mut record: ClearRecord) {
        if self.clears.len() >= 256 {
            return;
        }
        self.seq += 1;
        record.seq = self.seq;
        let drawn: u32 = self.passes.iter().chain(&self.current).filter(|p| p.image == record.image).map(|p| p.draws).sum();
        let erased: u32 = self.clears.iter().filter(|c| c.image == record.image).map(|c| c.draws_before).sum();
        record.draws_before = drawn.saturating_sub(erased);
        self.clears.push(record);
    }

    /// Um desenho gravado neste command buffer (`vertices` zero para os indiretos).
    pub(crate) fn count_draw(&mut self, vertices: u64, indirect: bool) {
        self.draws += 1;
        if let Some(s) = self.screen_current.as_mut() {
            s.draws += 1;
        }
        let winding = observe::visible_winding(self.front.get(), self.cull.get());
        let one = LooseDraws {
            draws: 1,
            vertices: if indirect { 0 } else { vertices },
            indirect: u32::from(indirect),
            greater: u32::from(self.compare == Compare::Greater),
            less: u32::from(self.compare == Compare::Less),
            clockwise: u32::from(winding == Some(observe::Winding::Clockwise)),
            counter_clockwise: u32::from(winding == Some(observe::Winding::CounterClockwise)),
        };
        match self.current.as_mut() {
            Some(pass) => one.add_to_pass(pass),
            None => {
                let loose = &mut self.loose;
                loose.draws += one.draws;
                loose.vertices += one.vertices;
                loose.indirect += one.indirect;
                loose.greater += one.greater;
                loose.less += one.less;
                loose.clockwise += one.clockwise;
                loose.counter_clockwise += one.counter_clockwise;
            }
        }
    }

    /// Um secundário sem passe próprio executado aqui: os desenhos dele são do passe aberto. Sem nenhum desenho anotado (gravado antes de a
    /// observação ligar, por exemplo), a execução conta como um desenho indireto, para o passe não parecer vazio.
    pub(crate) fn execute_inherited(&mut self, loose: LooseDraws) {
        self.draws += loose.draws;
        let counted = if loose.draws > 0 { loose } else { LooseDraws { draws: 1, indirect: 1, ..LooseDraws::default() } };
        if let Some(s) = self.screen_current.as_mut() {
            s.draws += counted.draws;
        }
        if let Some(pass) = self.current.as_mut() {
            counted.add_to_pass(pass);
        }
    }
}

impl LooseDraws {
    fn add_to_pass(self, pass: &mut PassRecord) {
        pass.draws += self.draws;
        pass.vertices += self.vertices;
        pass.indirect += self.indirect;
        pass.greater += self.greater;
        pass.less += self.less;
        pass.clockwise += self.clockwise;
        pass.counter_clockwise += self.counter_clockwise;
    }
}

/// O estado da regra de depth, para telemetria (sem decidir nada novo).
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RuleState {
    pub chosen: Option<ipc::DepthSignature>,
    pub automatic: Option<ipc::DepthSignature>,
    pub capture: shadow::Capture,
    pub since_frame: u64,
    pub sticky_challenger: Option<ipc::DepthSignature>,
    pub sticky_frames: u32,
    pub auto_clear: u32,
    pub auto_pass: Option<u32>,
    /// Desenhos da escolhida menos os da segunda colocada utilizável (margem da decisão atual).
    pub margin_draws: i64,
    pub state: &'static str,
}

/// O que se escreve no log quando a decisão da profundidade muda: escolhida, captura, invertida, estado, a automática e a desafiante.
pub(crate) type Decision = (Option<ipc::DepthSignature>, shadow::Capture, Option<bool>, &'static str, Option<ipc::DepthSignature>, Option<ipc::DepthSignature>);

/// O que identifica a escolhida no log: tamanho, formato, como começa e termina, e se é invertida.
pub(crate) type ChosenKey = (u32, u32, i32, LoadOp, StoreOp, Option<bool>);

/// Funções do próximo elo que não estão na tabela 1.0 do `ash` (podem não existir no dispositivo).
#[derive(Default)]
pub(crate) struct NextFns {
    pub create_render_pass2: Option<vk::PFN_vkCreateRenderPass2>,
    pub cmd_begin_render_pass2: Option<vk::PFN_vkCmdBeginRenderPass2>,
    pub cmd_end_render_pass2: Option<vk::PFN_vkCmdEndRenderPass2>,
    pub cmd_begin_rendering: Option<vk::PFN_vkCmdBeginRendering>,
    pub cmd_end_rendering: Option<vk::PFN_vkCmdEndRendering>,
    pub queue_submit2: Option<vk::PFN_vkQueueSubmit2>,
    pub cmd_set_depth_compare_op: Option<vk::PFN_vkCmdSetDepthCompareOp>,
    pub cmd_set_front_face: Option<vk::PFN_vkCmdSetFrontFace>,
    pub cmd_set_cull_mode: Option<vk::PFN_vkCmdSetCullMode>,
    pub cmd_draw_indirect_count: Option<vk::PFN_vkCmdDrawIndirectCount>,
    pub cmd_draw_indexed_indirect_count: Option<vk::PFN_vkCmdDrawIndexedIndirectCount>,
    pub cmd_pipeline_barrier2: Option<vk::PFN_vkCmdPipelineBarrier2>,
    pub cmd_begin_conditional_rendering: Option<vk::PFN_vkCmdBeginConditionalRenderingEXT>,
    pub cmd_end_conditional_rendering: Option<vk::PFN_vkCmdEndConditionalRenderingEXT>,
    pub cmd_begin_transform_feedback: Option<vk::PFN_vkCmdBeginTransformFeedbackEXT>,
    pub cmd_end_transform_feedback: Option<vk::PFN_vkCmdEndTransformFeedbackEXT>,
    pub cmd_begin_query_indexed: Option<vk::PFN_vkCmdBeginQueryIndexedEXT>,
    pub cmd_end_query_indexed: Option<vk::PFN_vkCmdEndQueryIndexedEXT>,
    pub cmd_blit_image2: Option<vk::PFN_vkCmdBlitImage2>,
    pub cmd_copy_image2: Option<vk::PFN_vkCmdCopyImage2>,
    pub cmd_resolve_image2: Option<vk::PFN_vkCmdResolveImage2>,
    pub cmd_set_viewport_with_count: Option<vk::PFN_vkCmdSetViewportWithCount>,
}

/// A profundidade da cena que os efeitos podem usar agora.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chosen {
    pub image: u64,
    pub format: i32,
    /// Layout em que a imagem está depois do último envio à fila.
    pub layout: i32,
    pub width: u32,
    pub height: u32,
    /// O formato aceita filtro linear ao ser amostrado.
    pub linear: bool,
}

/// O que a pessoa pediu para a escolha da profundidade (vem de um arquivo em `/dev/shm`, escrito por `lrctl depth`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Pick {
    /// A candidata pedida por assinatura (estável entre recriações).
    pub signature: Option<ipc::DepthSignature>,
    /// Usa a N-ésima candidata (de 1) da lista publicada em vez da escolhida pela heurística (formato antigo).
    pub candidate: Option<u32>,
    /// Usa o estado da profundidade logo depois do N-ésimo passe (de 1) que a usa: uma cópia é feita nesse ponto.
    pub pass: Option<u32>,
    /// Usa o estado da profundidade logo antes da N-ésima limpeza (de 1) dela no quadro, como o ReShade ("copiar antes de limpar").
    pub clear: Option<u32>,
}

/// As estruturas encadeadas num anexo que a layer sabe repetir: `(sType, valor)` de cada uma, na ordem. Ver `known_structs` em
/// `hooks/clears.rs`.
pub(crate) type AttachmentStructs = [Option<(vk::StructureType, u32)>; 2];

/// Um anexo do passe em gravação, guardado sem o `pNext` do jogo (que só vale durante a chamada dele).
#[derive(Clone, Copy)]
pub(crate) struct AttachmentCopy {
    pub info: vk::RenderingAttachmentInfo<'static>,
    pub structs: AttachmentStructs,
}

/// Por que um passe não pode ser partido (ver `split_blocked` em `hooks/clears.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Blocked {
    /// Estrutura encadeada que a layer não conhece (o `sType` dela): não sabe o que significa nem como repeti-la na reabertura.
    Struct { owner: &'static str, s_type: i32 },
    /// O passe suspende ou retoma outro, ou tem uma flag que a layer não conhece (o valor das que impedem; ver `REPEATABLE_FLAGS`).
    Flags(u32),
    Reason(&'static str),
}

impl std::fmt::Display for Blocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Blocked::Struct { owner, s_type } => write!(f, "{owner} tem estrutura encadeada (pNext, sType {s_type}) que a layer não sabe reconstruir"),
            Blocked::Flags(flags) => write!(f, "o passe suspende/retoma ou tem flag que a layer não conhece (0x{flags:x})"),
            Blocked::Reason(reason) => f.write_str(reason),
        }
    }
}

/// Uma cópia do `VkRenderingInfo` do passe em gravação, para reabri-lo depois de uma cópia no meio dele.
#[derive(Clone)]
pub(crate) struct RenderingCopy {
    pub flags: vk::RenderingFlags,
    pub render_area: vk::Rect2D,
    pub layer_count: u32,
    pub view_mask: u32,
    pub colors: Vec<AttachmentCopy>,
    pub depth: Option<AttachmentCopy>,
    pub stencil: Option<AttachmentCopy>,
    /// A imagem de profundidade do passe.
    pub image: u64,
    /// Por que este passe não pode ser partido (`None` = pode).
    pub blocked: Option<Blocked>,
}

/// A imagem própria da layer onde se guarda a cópia da profundidade de um passe.
pub(crate) struct Snapshot {
    pub image: vk::Image,
    pub memory: vk::DeviceMemory,
    pub format: vk::Format,
    pub width: u32,
    pub height: u32,
    /// Se a foto recebe o resolve de uma profundidade MSAA: a view e os framebuffers por onde ele a grava.
    pub resolve: Option<resolve::ResolveTarget>,
    /// Com MSAA, onde o resolve cai quando a foto tem de sair espelhada (ver `resolve::record`).
    pub before_flip: Option<Box<Snapshot>>,
}

pub struct Depth {
    pub enabled: AtomicBool,
    /// Um pânico foi capturado num gancho de profundidade: a observação morre neste device
    /// (os efeitos sem profundidade seguem; os que pedem profundidade ficam sem ela, porque
    /// `chosen`/`snapshot_raw` passam a devolver `None`).
    pub dead: AtomicBool,
    /// Armado (`LINUX_RESHADE_DEPTH=1` ao abrir o jogo): a layer acrescenta `SAMPLED` ao uso das imagens de profundidade
    /// na criação, para os efeitos poderem amostrar a original. Precisa estar armado antes de o jogo criar as imagens.
    pub armed: bool,
    /// Teste (`LINUX_RESHADE_DEPTH_FORCE_STORE=1`): os render passes que descartam a profundidade ao fim passam a guardá-la,
    /// para jogos como o vkcube poderem ser amostrados. Só vale para render passes criados depois de armado.
    pub force_store: bool,
    pub(crate) formats: Mutex<HashMap<i32, u64>>,
    /// Layout atual de cada imagem de profundidade (depois do último envio à fila).
    pub(crate) image_layouts: Mutex<HashMap<u64, i32>>,
    pub(crate) next: NextFns,
    /// Um passe de renderização do dispositivo pode resolver a profundidade (ver `resolve`).
    pub(crate) depth_resolve: bool,
    pub(crate) images: Mutex<HashMap<u64, ImageInfo>>,
    /// view -> imagem (só views de imagens de profundidade).
    pub(crate) views: Mutex<HashMap<u64, u64>>,
    /// view -> (imagem, formato) de qualquer view: o formato dos anexos de cor de um passe dinâmico
    /// só aparece aqui (o `VkRenderingAttachmentInfo` não traz formato).
    pub(crate) all_views: Mutex<HashMap<u64, (u64, i32)>>,
    /// `pre_transform` do último swapchain criado (`VkSurfaceTransformFlagBitsKHR`; 0 = não sei).
    pub(crate) pre_transform: AtomicU32,
    /// Imagens e views transitórias (`TRANSIENT_ATTACHMENT`): o conteúdo não sobrevive ao fim do passe, então um passe
    /// com um anexo desses não pode ser partido (nem adianta forçar `STORE`: a memória pode nem existir fora do tile).
    pub(crate) transient_images: Mutex<std::collections::HashSet<u64>>,
    pub(crate) transient_views: Mutex<std::collections::HashSet<u64>>,
    /// framebuffer -> views dos anexos (só os que têm alguma view de profundidade).
    pub(crate) framebuffers: Mutex<HashMap<u64, Vec<u64>>>,
    pub(crate) render_passes: Mutex<HashMap<u64, RenderPassInfo>>,
    pub(crate) pipelines: std::sync::RwLock<FastMap<u64, PipelineInfo>>,
    pub(crate) screen: screen::Screen,
    pub(crate) cmds: CmdMap,
    pub(crate) command_pools: CommandPools,
    pub(crate) frame: Mutex<FrameStats>,
    /// A última escolhida que foi para o log (para só avisar quando muda).
    pub(crate) chosen_logged: Mutex<Option<ChosenKey>>,
    /// A candidata escolhida que dá para amostrar (com `SAMPLED` e layout conhecido); `None` se não há.
    pub(crate) chosen: Mutex<Option<Chosen>>,
    /// O que a pessoa pediu (candidata ou passe); vazio = heurística.
    pub(crate) pick: Mutex<Pick>,
    /// A imagem da candidata em uso (para o gancho de fim de passe saber qual observar), e o passe de onde copiar (0 = nenhum).
    pub(crate) watched_image: AtomicU64,
    pub(crate) snapshot_pass: AtomicU32,
    /// Quantos passes da imagem observada já terminaram de ser gravados neste quadro.
    pub(crate) pass_counter: AtomicU32,
    pub(crate) snapshot: Mutex<Option<Snapshot>>,
    /// O passe que resolve a profundidade MSAA (criado quando o jogo usa MSAA).
    pub(crate) resolver: Mutex<Option<resolve::Resolver>>,
    /// Fotos substituídas, ainda vivas por um tempo: command buffers já gravados (e ainda não executados) podem referenciá-las.
    pub(crate) retired: Mutex<Vec<(Snapshot, u32)>>,
    /// A foto já foi gravada ao menos uma vez (antes disso a imagem está sem layout e não pode ser lida).
    pub(crate) snapshot_written: AtomicBool,
    /// Quadros desde a última leitura do arquivo do pedido.
    pub(crate) frames: AtomicU32,
    /// Quantos pipelines (maior, menor, outro) já foram registrados no log.
    pub(crate) pipelines_logged: Mutex<(usize, usize, usize)>,
    /// Quando o resumo dos passes sai no log (no jogo longo, no máximo um a cada 3600 quadros).
    pub(crate) passes_logged: Mutex<change_log::ChangeLog<String, 3600>>,
    /// Diagnóstico (aparece em `lrctl layers`): quantas vezes a imagem de profundidade escolhida trocou e quantas vezes a
    /// cadeia de efeitos foi reconstruída por causa disso.
    pub(crate) image_changes: AtomicU32,
    pub(crate) chain_rebuilds: AtomicU32,
    /// Presents com e sem o efeito aplicado (um efeito que some em alguns quadros aparece como oscilação).
    pub(crate) fx_presents: [AtomicU32; 2],
    pub(crate) last_image: AtomicU64,
    /// Diagnóstico por quadro: desenhos vistos, os que caíram num passe com profundidade, e limpezas de profundidade fora de
    /// passes (`vkCmdClearAttachments` e `vkCmdClearDepthStencilImage`).
    /// A regra automática do passe da cena, com histerese: `(imagem, passe, quadros seguidos sem passe)`. Trocar entre a foto e a
    /// imagem original a cada poucos quadros reconstruía a cadeia sem parar.
    /// Limpezas de profundidade da imagem observada: o número pedido (0 = nenhum), a contagem do quadro, os desenhos desde a
    /// última e a lista do quadro; e a escolha automática com histerese `(imagem, escolhida, candidata, quadros seguidos)`.
    /// A candidata em uso com histerese: `(imagem em uso, desafiante, quadros seguidos em que o desafiante vence)`. Alguns jogos
    /// (o Roblox) têm várias imagens de profundidade de contagens parecidas e a vencedora trocava de um quadro para outro.
    pub(crate) sticky: Mutex<(Option<ipc::DepthSignature>, Option<ipc::DepthSignature>, u32)>,
    /// A candidata que a pessoa escolheu pelo número, resolvida para a imagem no momento do pedido: `(número pedido, imagem)`. A
    /// lista de candidatas muda de ordem entre quadros (e entre cenas), então o número sozinho trocava de imagem.
    /// A imagem de um pedido recusado por não servir (só para registrar uma vez no log).
    pub(crate) refused_pick: AtomicU64,
    pub(crate) picked_image: Mutex<(u32, Option<ipc::DepthSignature>)>,
    pub(crate) snapshot_clear: AtomicU32,
    pub(crate) clear_counter: AtomicU32,
    /// A cópia antes da limpeza escolhida não deu neste quadro, e a profundidade da cena ainda está na imagem: a próxima que der serve.
    pub(crate) clear_owed: AtomicBool,
    pub(crate) auto_clear: Mutex<observe::AutoClear>,
    pub(crate) auto_scene: Mutex<observe::AutoPass>,
    /// A segunda cena do quadro, quando há uma: quanto da tela ela cobre, e o buffer por onde se mede (ver `coverage`).
    pub(crate) coverage: Mutex<coverage::Watch>,
    pub(crate) probe: Mutex<Option<coverage::Probe>>,
    pub(crate) diag: Mutex<String>,
    /// A última mudança da profundidade que reconstruiu a cadeia (diagnóstico).
    pub(crate) last_key_change: Mutex<String>,
    pub(crate) diag_frames: AtomicU32,
    pub(crate) frame_draws: AtomicU32,
    pub(crate) frame_depth_draws: AtomicU32,
    pub(crate) frame_clear_attachments: AtomicU32,
    pub(crate) frame_clear_images: AtomicU32,
    /// Como o ReShade: os efeitos leem sempre uma CÓPIA da profundidade (a foto), nunca a imagem do jogo. A cópia é feita no ponto da
    /// limpeza ou do passe quando há regra para isso e, senão, na hora dos efeitos, com o layout de agora. `LINUX_RESHADE_DEPTH_DIRECT=1`
    /// volta a amostrar a imagem original (para comparar).
    pub(crate) copy_mode: bool,
    /// Ajustes que a pessoa muda com o jogo aberto (`lrctl depth policy`); `None` = o padrão acima.
    pub(crate) policy: Mutex<Policy>,
    /// O último present foi com os efeitos no modo "ressinalizar" (para o diagnóstico de presents com efeito).
    pub(crate) resignal_applied: AtomicBool,
    resignal_default: bool,
    /// Partir um passe de renderização numa limpeza dentro dele (`vkCmdClearAttachments`) para copiar antes. O ReShade não copia ali (é
    /// inválido copiar dentro de um passe ativo); nós partimos o passe, mas só quando é válido: sem consulta, renderização condicional ou
    /// transform feedback abertos no passe, e guardando a profundidade ao fim da primeira metade. `LINUX_RESHADE_DEPTH_NO_SPLIT=1` desliga.
    pub(crate) split_enabled: bool,
    /// Diagnóstico: partições feitas e puladas (por escopo aberto) desde o início.
    pub(crate) splits_done: AtomicU32,
    pub(crate) splits_skipped: AtomicU32,
    /// Diagnóstico: quadros em que os efeitos leram a profundidade de um quadro anterior.
    pub(crate) stale_photos: AtomicU32,
    /// Resolves de profundidade MSAA gravados desde o início (diagnóstico: o certo é ~1 por quadro).
    pub(crate) msaa_resolves: AtomicU64,
    /// Já houve uma cópia da profundidade neste quadro (no ponto de uma limpeza ou passe): a da hora dos efeitos fica desnecessária.
    pub(crate) copied_frame: AtomicBool,
    /// A imagem do jogo que a cópia da hora dos efeitos lê.
    pub(crate) live: Mutex<Option<Live>>,
    /// Command buffers próprios da cópia da hora dos efeitos.
    pub(crate) frame_copier: Mutex<Option<snapshot::FrameCopier>>,
    /// Quadros completados (carimbo da foto e idade saem daqui).
    pub(crate) frame_seq: AtomicU64,
    /// Quadro de origem da foto atual (`u64::MAX` = nenhuma foto ainda).
    pub(crate) snapshot_stamp: AtomicU64,
    /// Idade da foto no último present, em quadros (`u32::MAX` = sem foto).
    pub(crate) snapshot_age: AtomicU32,
    /// Submissões observadas (atribuição por execução).
    pub(crate) submits: AtomicU64,
    pub(crate) rule_state: Mutex<RuleState>,
    /// As decisões já registradas no log (log de decisões, não de quadros).
    pub(crate) decision_log: Mutex<change_log::ChangeLog<Decision>>,
    /// A layer endireita sozinha a profundidade que o jogo guarda de cabeça para baixo? Só nos jogos da Unity, onde o sentido dos triângulos
    /// diz a orientação (ver `observe::unity_vote`). `LINUX_RESHADE_AUTO_UPSIDE=0` desliga; `=1` liga em qualquer jogo (teste).
    pub(crate) auto_upside: bool,
    /// Como cada imagem de profundidade está guardada.
    pub(crate) orientations: Mutex<observe::Orientations>,
    /// Fotos gravadas como a imagem está e espelhadas (diagnóstico).
    pub(crate) photos: [AtomicU64; 2],
    /// A orientação já escrita no log.
    pub(crate) orientation_log: Mutex<change_log::ChangeLog<(ipc::DepthSignature, bool)>>,
    /// Como a cadeia em uso espera a profundidade (0 = não sei, 1 = de pé, 2 = de cabeça para baixo).
    pub(crate) effects_upside: std::sync::atomic::AtomicU8,
    /// Decisor novo em shadow mode (fase 5): só loga/publica divergência, não decide nada
    /// que os efeitos vejam. Ver `shadow.rs`.
    pub(crate) shadow: Mutex<shadow::ShadowDecider>,
}

/// Ajustes da profundidade que valem na hora (`lrctl depth policy`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Policy {
    pub split: Option<bool>,
    pub copy: Option<bool>,
    pub snapshot: Option<bool>,
    /// O envio dos efeitos ressinaliza os semáforos do jogo em vez de o present esperar o nosso.
    pub resignal: Option<bool>,
    /// Endireitar sozinha a profundidade guardada de cabeça para baixo.
    pub upside: Option<bool>,
}

/// A imagem de profundidade do jogo que a cópia da hora dos efeitos lê.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Live {
    pub image: u64,
    pub format: i32,
    pub samples: u32,
    pub width: u32,
    pub height: u32,
}

/// O processo é um jogo da Unity? O motor é uma biblioteca com nome fixo (`UnityPlayer.dll` sob o Proton, `UnityPlayer.so` nos nativos),
/// carregada antes de o jogo criar o dispositivo gráfico.
fn unity_game() -> bool {
    std::fs::read("/proc/self/maps").is_ok_and(|maps| maps.windows(b"/UnityPlayer.".len()).any(|w| w == b"/UnityPlayer."))
}

/// Carrega do próximo elo a primeira das funções que existir (nome do núcleo e da extensão).
unsafe fn load<T: Copy>(gdpa: vk::PFN_vkGetDeviceProcAddr, device: vk::Device, names: &[&std::ffi::CStr]) -> Option<T> {
    assert_eq!(size_of::<T>(), size_of::<unsafe extern "system" fn()>());
    for name in names {
        if let Some(f) = unsafe { gdpa(device, name.as_ptr()) } {
            // SAFETY: `T` é o tipo de ponteiro de função do comando nomeado (conferido pelo tamanho e pelo uso).
            return Some(unsafe { std::mem::transmute_copy::<unsafe extern "system" fn(), T>(&f) });
        }
    }
    None
}

impl Depth {
    pub fn new(gdpa: vk::PFN_vkGetDeviceProcAddr, device: vk::Device, depth_resolve: bool) -> Self {
        let flag = |name: &str| std::env::var_os(name).is_some_and(|v| v != "0");
        // Armado pela variável de ambiente ou pelo marcador que o app de controle deixa para jogos cujo preset usa profundidade.
        let armed = flag("LINUX_RESHADE_DEPTH") || ipc::depth_arm_wanted(&crate::status::game_id());
        let force_store = armed && flag("LINUX_RESHADE_DEPTH_FORCE_STORE");
        let on = armed || flag("LINUX_RESHADE_DEPTH_OBSERVE");
        let next = unsafe {
            NextFns {
                create_render_pass2: load(gdpa, device, &[c"vkCreateRenderPass2", c"vkCreateRenderPass2KHR"]),
                cmd_begin_render_pass2: load(gdpa, device, &[c"vkCmdBeginRenderPass2", c"vkCmdBeginRenderPass2KHR"]),
                cmd_end_render_pass2: load(gdpa, device, &[c"vkCmdEndRenderPass2", c"vkCmdEndRenderPass2KHR"]),
                cmd_begin_rendering: load(gdpa, device, &[c"vkCmdBeginRendering", c"vkCmdBeginRenderingKHR"]),
                cmd_end_rendering: load(gdpa, device, &[c"vkCmdEndRendering", c"vkCmdEndRenderingKHR"]),
                queue_submit2: load(gdpa, device, &[c"vkQueueSubmit2", c"vkQueueSubmit2KHR"]),
                cmd_set_depth_compare_op: load(gdpa, device, &[c"vkCmdSetDepthCompareOp", c"vkCmdSetDepthCompareOpEXT"]),
                cmd_set_front_face: load(gdpa, device, &[c"vkCmdSetFrontFace", c"vkCmdSetFrontFaceEXT"]),
                cmd_set_cull_mode: load(gdpa, device, &[c"vkCmdSetCullMode", c"vkCmdSetCullModeEXT"]),
                cmd_draw_indirect_count: load(gdpa, device, &[c"vkCmdDrawIndirectCount", c"vkCmdDrawIndirectCountKHR"]),
                cmd_draw_indexed_indirect_count: load(gdpa, device, &[c"vkCmdDrawIndexedIndirectCount", c"vkCmdDrawIndexedIndirectCountKHR"]),
                cmd_pipeline_barrier2: load(gdpa, device, &[c"vkCmdPipelineBarrier2", c"vkCmdPipelineBarrier2KHR"]),
                cmd_begin_conditional_rendering: load(gdpa, device, &[c"vkCmdBeginConditionalRenderingEXT"]),
                cmd_end_conditional_rendering: load(gdpa, device, &[c"vkCmdEndConditionalRenderingEXT"]),
                cmd_begin_transform_feedback: load(gdpa, device, &[c"vkCmdBeginTransformFeedbackEXT"]),
                cmd_end_transform_feedback: load(gdpa, device, &[c"vkCmdEndTransformFeedbackEXT"]),
                cmd_begin_query_indexed: load(gdpa, device, &[c"vkCmdBeginQueryIndexedEXT"]),
                cmd_end_query_indexed: load(gdpa, device, &[c"vkCmdEndQueryIndexedEXT"]),
                cmd_blit_image2: load(gdpa, device, &[c"vkCmdBlitImage2", c"vkCmdBlitImage2KHR"]),
                cmd_copy_image2: load(gdpa, device, &[c"vkCmdCopyImage2", c"vkCmdCopyImage2KHR"]),
                cmd_resolve_image2: load(gdpa, device, &[c"vkCmdResolveImage2", c"vkCmdResolveImage2KHR"]),
                cmd_set_viewport_with_count: load(gdpa, device, &[c"vkCmdSetViewportWithCount", c"vkCmdSetViewportWithCountEXT"]),
            }
        };
        Self {
            enabled: AtomicBool::new(on),
            dead: AtomicBool::new(false),
            armed,
            force_store,
            formats: Mutex::new(HashMap::new()),
            image_layouts: Mutex::new(HashMap::new()),
            next,
            depth_resolve: depth_resolve && !flag("LINUX_RESHADE_TEST_MSAA_DRAW"),
            images: Mutex::new(HashMap::new()),
            views: Mutex::new(HashMap::new()),
            all_views: Mutex::new(HashMap::new()),
            pre_transform: AtomicU32::new(0),
            transient_images: Mutex::new(std::collections::HashSet::new()),
            transient_views: Mutex::new(std::collections::HashSet::new()),
            framebuffers: Mutex::new(HashMap::new()),
            render_passes: Mutex::new(HashMap::new()),
            pipelines: std::sync::RwLock::new(FastMap::default()),
            screen: screen::Screen::default(),
            cmds: CmdMap::new(),
            command_pools: CommandPools::default(),
            frame: Mutex::new(FrameStats::default()),
            chosen_logged: Mutex::new(None),
            chosen: Mutex::new(None),
            pick: Mutex::new(Pick::default()),
            watched_image: AtomicU64::new(0),
            snapshot_pass: AtomicU32::new(0),
            pass_counter: AtomicU32::new(0),
            snapshot: Mutex::new(None),
            resolver: Mutex::new(None),
            retired: Mutex::new(Vec::new()),
            snapshot_written: AtomicBool::new(false),
            frames: AtomicU32::new(0),
            pipelines_logged: Mutex::new((usize::MAX, 0, 0)),
            passes_logged: Mutex::default(),
            image_changes: AtomicU32::new(0),
            chain_rebuilds: AtomicU32::new(0),
            fx_presents: [AtomicU32::new(0), AtomicU32::new(0)],
            last_image: AtomicU64::new(0),
            sticky: Mutex::new((None, None, 0)),
            refused_pick: AtomicU64::new(0),
            picked_image: Mutex::new((0, None)),
            snapshot_clear: AtomicU32::new(0),
            clear_counter: AtomicU32::new(0),
            clear_owed: AtomicBool::new(false),
            auto_clear: Mutex::new(observe::AutoClear::default()),
            auto_scene: Mutex::new(observe::AutoPass::default()),
            coverage: Mutex::new(coverage::Watch::default()),
            probe: Mutex::new(None),
            diag: Mutex::new(String::new()),
            last_key_change: Mutex::new(String::new()),
            diag_frames: AtomicU32::new(0),
            frame_draws: AtomicU32::new(0),
            frame_depth_draws: AtomicU32::new(0),
            frame_clear_attachments: AtomicU32::new(0),
            frame_clear_images: AtomicU32::new(0),
            copy_mode: !flag("LINUX_RESHADE_DEPTH_DIRECT"),
            policy: Mutex::new(Policy::default()),
            resignal_applied: AtomicBool::new(false),
            // Padrão: ligado (`LINUX_RESHADE_RESIGNAL=0` ou `lrctl depth policy resignal=off` voltam a trocar os semáforos do present).
            resignal_default: std::env::var("LINUX_RESHADE_RESIGNAL").map_or(true, |v| v != "0"),
            split_enabled: !flag("LINUX_RESHADE_DEPTH_NO_SPLIT"),
            splits_done: AtomicU32::new(0),
            splits_skipped: AtomicU32::new(0),
            stale_photos: AtomicU32::new(0),
            msaa_resolves: AtomicU64::new(0),
            copied_frame: AtomicBool::new(false),
            live: Mutex::new(None),
            frame_copier: Mutex::new(None),
            frame_seq: AtomicU64::new(0),
            snapshot_stamp: AtomicU64::new(u64::MAX),
            snapshot_age: AtomicU32::new(u32::MAX),
            submits: AtomicU64::new(0),
            rule_state: Mutex::new(RuleState::default()),
            decision_log: Mutex::default(),
            auto_upside: std::env::var("LINUX_RESHADE_AUTO_UPSIDE").map_or_else(|_| unity_game(), |v| v != "0"),
            orientations: Mutex::default(),
            photos: Default::default(),
            orientation_log: Mutex::default(),
            effects_upside: std::sync::atomic::AtomicU8::new(0),
            shadow: Mutex::new(shadow::ShadowDecider::default()),
        }
    }

    pub fn is_on(&self) -> bool {
        self.enabled.load(Ordering::Relaxed) && !self.dead.load(Ordering::Relaxed)
    }

    pub fn is_dead(&self) -> bool {
        self.dead.load(Ordering::Relaxed)
    }

    /// Marca a observação como morta (uma vez só no log) depois de um pânico capturado em `hook`.
    pub fn mark_dead(&self, hook: &str) {
        if !self.dead.swap(true, Ordering::Relaxed) {
            crate::log::log!("pânico capturado em {hook}: a observação de profundidade desliga neste dispositivo");
        }
    }

    /// Liga a observação (um efeito do plano precisa de profundidade). Barato e idempotente.
    pub fn need(&self) {
        self.enabled.store(true, Ordering::Relaxed);
    }

    /// Parte o passe numa limpeza dentro dele?
    pub fn split_on(&self) -> bool {
        self.policy.lock_recover().split.unwrap_or(self.split_enabled)
    }

    /// O envio dos efeitos ressinaliza os semáforos do jogo (o present não muda de semáforo)?
    pub fn resignal_on(&self) -> bool {
        self.policy.lock_recover().resignal.unwrap_or(self.resignal_default)
    }

    /// Os efeitos leem a cópia (e não a imagem do jogo)?
    pub fn copy_on(&self) -> bool {
        self.policy.lock_recover().copy.unwrap_or(self.copy_mode)
    }

    /// Alguma foto é feita? (`false` = os efeitos leem a imagem do jogo, como no diagnóstico `LINUX_RESHADE_DEPTH_NO_SNAPSHOT`.)
    pub fn snapshot_on(&self) -> bool {
        self.policy.lock_recover().snapshot.unwrap_or_else(|| !std::env::var_os("LINUX_RESHADE_DEPTH_NO_SNAPSHOT").is_some_and(|v| v != "0"))
    }

    /// A layer endireita a profundidade neste jogo?
    pub fn auto_upside_on(&self) -> bool {
        self.policy.lock_recover().upside.unwrap_or(self.auto_upside)
    }

    /// A cadeia em uso foi compilada para esta orientação da profundidade (`None` = não usa profundidade, ou as etapas divergem).
    pub fn effects_expect(&self, upside_down: Option<bool>) {
        self.effects_upside.store(upside_down.map_or(0, |u| 1 + u8::from(u)), Ordering::Relaxed);
    }

    /// Como a cadeia em uso espera a profundidade.
    pub(crate) fn effects_expect_upside(&self) -> Option<bool> {
        match self.effects_upside.load(Ordering::Relaxed) {
            1 => Some(false),
            2 => Some(true),
            _ => None,
        }
    }

    /// Como o jogo guarda esta imagem (`true` = de cabeça para baixo; `None` = ainda não se sabe).
    pub(crate) fn stored_upside_down(&self, image: u64) -> Option<bool> {
        self.orientations.lock_recover().of(image)
    }

    /// A cópia de `image` para a foto sai espelhada na vertical?
    pub(crate) fn flip_for(&self, image: u64) -> bool {
        self.auto_upside_on() && observe::flip_needed(self.stored_upside_down(image), self.effects_expect_upside())
    }

    /// A imagem (bruta) da foto atual, se há.
    pub fn snapshot_raw(&self) -> Option<u64> {
        if self.is_dead() {
            return None;
        }
        self.snapshot.lock_recover().as_ref().map(|s| ash::vk::Handle::as_raw(s.image))
    }

    /// A profundidade que os efeitos podem amostrar neste momento.
    pub fn chosen(&self) -> Option<Chosen> {
        if self.is_dead() {
            return None;
        }
        *self.chosen.lock_recover()
    }

    // --- Destruições: nenhum mapa pode guardar registro de objeto morto. Handle reusado pelo
    // driver é comum (resize, recompilação de shader, troca de cena) e herdaria o registro
    // velho: view associada à imagem errada, pipeline ao `compare` errado, e assim por diante.

    /// `vkDestroyImageView`: sai dos mapas de profundidade e de tela, com os framebuffers que a citavam.
    pub(crate) fn forget_view(&self, view: u64) {
        self.views.lock_recover().remove(&view);
        self.all_views.lock_recover().remove(&view);
        self.transient_views.lock_recover().remove(&view);
        self.framebuffers.lock_recover().retain(|_, views| !views.contains(&view));
        self.screen.forget_view(view);
    }

    /// `vkDestroyFramebuffer`.
    pub(crate) fn forget_framebuffer(&self, framebuffer: u64) {
        self.framebuffers.lock_recover().remove(&framebuffer);
        self.screen.forget_framebuffer(framebuffer);
    }

    /// `vkDestroyRenderPass`.
    pub(crate) fn forget_render_pass(&self, render_pass: u64) {
        self.render_passes.lock_recover().remove(&render_pass);
        self.screen.forget_render_pass(render_pass);
    }

    /// `vkDestroyPipeline`.
    pub(crate) fn forget_pipeline(&self, pipeline: u64) {
        self.pipelines.write_recover().remove(&pipeline);
    }

    /// `vkResetCommandBuffer`: a gravação anterior não vale mais.
    pub(crate) fn forget_command_buffer(&self, cmd: u64) {
        self.cmds.remove(cmd);
    }

    /// `vkFreeCommandBuffers`.
    pub(crate) fn forget_command_buffers(&self, pool: u64, buffers: &[u64]) {
        self.command_pools.forget_buffers(pool, buffers);
        for &cmd in buffers {
            self.cmds.remove(cmd);
        }
    }

    /// `vkResetCommandPool`: todos os command buffers do pool voltam ao estado inicial, mas
    /// continuam existindo (o pool continua anotado).
    pub(crate) fn reset_command_pool(&self, pool: u64) {
        for cmd in self.command_pools.buffers_of(pool) {
            self.cmds.remove(cmd);
        }
    }

    /// `vkDestroyCommandPool`: os command buffers do pool morrem com ele.
    pub(crate) fn forget_command_pool(&self, pool: u64) {
        for cmd in self.command_pools.forget_pool(pool) {
            self.cmds.remove(cmd);
        }
    }

    /// `vkDestroyImage` de uma imagem qualquer: limpa o que a citava. Devolve `true` se era uma
    /// imagem de profundidade anotada (quem chama ainda precisa avisar os efeitos).
    pub(crate) fn forget_image(&self, image: u64) -> bool {
        let tracked = self.images.lock_recover().remove(&image).is_some();
        self.image_layouts.lock_recover().remove(&image);
        self.orientations.lock_recover().forget(image);
        self.transient_images.lock_recover().remove(&image);
        self.all_views.lock_recover().retain(|_, (owner, _)| *owner != image);
        {
            let mut views = self.views.lock_recover();
            let mut transient_views = self.transient_views.lock_recover();
            views.retain(|view, owner| {
                if *owner == image {
                    transient_views.remove(view);
                    false
                } else {
                    true
                }
            });
        }
        self.screen.forget_image(image);
        // A cópia da hora dos efeitos não pode ler de uma imagem destruída (nem de um handle
        // reusado por outra imagem): `live`, a escolhida e a observada saem junto.
        {
            let mut live = self.live.lock_recover();
            if live.is_some_and(|l| l.image == image) {
                *live = None;
            }
        }
        {
            let mut chosen = self.chosen.lock_recover();
            if chosen.is_some_and(|c| c.image == image) {
                *chosen = None;
            }
        }
        if self.watched_image.load(Ordering::Relaxed) == image {
            self.watched_image.store(0, Ordering::Relaxed);
        }
        tracked
    }
}

/// `VkFormat` de profundidade (com ou sem estêncil)?
pub(crate) fn is_depth_format(format: vk::Format) -> bool {
    matches!(
        format,
        vk::Format::D16_UNORM
            | vk::Format::X8_D24_UNORM_PACK32
            | vk::Format::D32_SFLOAT
            | vk::Format::D16_UNORM_S8_UINT
            | vk::Format::D24_UNORM_S8_UINT
            | vk::Format::D32_SFLOAT_S8_UINT
    )
}

pub(crate) fn load_op(op: vk::AttachmentLoadOp) -> LoadOp {
    match op {
        vk::AttachmentLoadOp::LOAD => LoadOp::Load,
        vk::AttachmentLoadOp::CLEAR => LoadOp::Clear,
        vk::AttachmentLoadOp::DONT_CARE => LoadOp::DontCare,
        _ => LoadOp::None,
    }
}

pub(crate) fn store_op(op: vk::AttachmentStoreOp) -> StoreOp {
    match op {
        vk::AttachmentStoreOp::STORE => StoreOp::Store,
        vk::AttachmentStoreOp::DONT_CARE => StoreOp::DontCare,
        _ => StoreOp::None,
    }
}

pub(crate) fn compare_of(op: vk::CompareOp) -> Compare {
    match op {
        vk::CompareOp::GREATER | vk::CompareOp::GREATER_OR_EQUAL => Compare::Greater,
        vk::CompareOp::LESS | vk::CompareOp::LESS_OR_EQUAL => Compare::Less,
        _ => Compare::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn depth() -> Depth {
        unsafe extern "system" fn no_next(_: vk::Device, _: *const std::ffi::c_char) -> vk::PFN_vkVoidFunction {
            None
        }
        Depth::new(no_next, vk::Device::null(), true)
    }

    #[test]
    fn each_clear_counts_only_the_draws_since_the_previous_one() {
        let mut state = CmdState { current: Some(PassRecord { image: 7, ..PassRecord::default() }), ..CmdState::default() };
        let clear = ClearRecord { image: 7, ..ClearRecord::default() };
        let draw = |state: &mut CmdState, count: u32| (0..count).for_each(|_| state.count_draw(3, false));
        // Duas limpezas no mesmo passe, que termina depois delas; uma terceira no passe seguinte.
        draw(&mut state, 40);
        state.push_clear(clear);
        draw(&mut state, 3);
        state.push_clear(clear);
        draw(&mut state, 1);
        let ended = state.current.take().expect("o passe está aberto");
        state.passes.push(ended);
        state.current = Some(PassRecord { image: 7, ..PassRecord::default() });
        draw(&mut state, 5);
        state.push_clear(ClearRecord { image: 8, ..clear });
        state.push_clear(clear);
        assert_eq!(state.clears.iter().map(|c| (c.image, c.draws_before)).collect::<Vec<_>>(), [(7, 40), (7, 3), (8, 0), (7, 6)]);
    }

    #[test]
    fn dynamic_raster_state_survives_a_pipeline_that_leaves_it_open_but_a_fixed_one_does_not() {
        let mut state = RasterState::default();
        state.set(1);
        state.bind(None);
        assert_eq!(state.get(), Some(1), "o `vkCmdSet*` continua valendo");
        state.bind(Some(0));
        assert_eq!(state.get(), Some(0), "o pipeline o fixa");
        state.bind(None);
        assert_eq!(state.get(), None, "o valor fixo era do outro pipeline");
    }

    #[test]
    fn each_draw_votes_for_the_winding_that_shows() {
        let (ccw_front, cw_front) = (vk::FrontFace::COUNTER_CLOCKWISE.as_raw(), vk::FrontFace::CLOCKWISE.as_raw());
        let mut cmd = CmdState { current: Some(PassRecord { image: 7, ..PassRecord::default() }), ..CmdState::default() };
        cmd.count_draw(3, false); // nada declarado ainda: sem voto
        cmd.front.set(cw_front);
        cmd.cull.set(vk::CullModeFlags::BACK.as_raw());
        cmd.count_draw(3, false);
        cmd.count_draw(0, true);
        cmd.front.set(ccw_front);
        cmd.count_draw(3, false);
        cmd.cull.set(vk::CullModeFlags::NONE.as_raw());
        cmd.count_draw(3, false); // interface: sem descarte, sem voto
        let pass = cmd.current.expect("o passe continua aberto");
        assert_eq!((pass.draws, pass.clockwise, pass.counter_clockwise), (5, 2, 1));
    }

    /// A Unity em Vulkan nativo (Haste) grava os desenhos em secundários que continuam o passe do primário: eles são do passe aberto.
    /// Quando só somavam no total do quadro, toda candidata ficava com 0 desenhos e nenhum efeito de profundidade rodava.
    #[test]
    fn draws_of_an_inherited_secondary_belong_to_the_open_pass() {
        let mut secondary = CmdState { compare: Compare::Greater, ..CmdState::default() };
        secondary.count_draw(300, false);
        secondary.count_draw(60, false);
        secondary.count_draw(0, true);
        let mut primary = CmdState { current: Some(PassRecord { image: 7, ..PassRecord::default() }), ..CmdState::default() };
        primary.count_draw(3, false);
        primary.execute_inherited(secondary.loose);
        let pass = primary.current.expect("o passe continua aberto");
        assert_eq!((pass.draws, pass.vertices, pass.indirect, pass.greater, pass.less), (4, 363, 1, 3, 0));
        assert_eq!(primary.draws, 4, "o total do quadro conta cada desenho uma vez");
        assert_eq!(primary.loose, LooseDraws::default(), "nada solto no primário");
        // Um secundário de conteúdo desconhecido ainda conta como um desenho indireto.
        primary.execute_inherited(LooseDraws::default());
        assert_eq!(primary.current.map(|p| (p.draws, p.indirect)), Some((5, 2)));
        assert_eq!(primary.draws, 4, "sem desenho anotado, o total não inventa um");
    }

    /// Criar, destruir e reusar o mesmo handle: o objeto novo não herda registro nenhum do velho.
    #[test]
    fn destroyed_objects_do_not_leave_registrations_for_a_reused_handle() {
        let depth = depth();
        // Uma imagem de profundidade com view, framebuffer, render pass e pipeline anotados.
        depth.images.lock_recover().insert(100, ImageInfo { width: 8, height: 4, format: 0, samples: 1, sampled: true, usage: 32, mip_levels: 1, array_layers: 1 });
        depth.views.lock_recover().insert(101, 100);
        depth.framebuffers.lock_recover().insert(102, vec![101]);
        depth.render_passes.lock_recover().insert(103, RenderPassInfo { depth_attachment: 0, depth_subpasses: 1, load: LoadOp::Clear, store: StoreOp::Store, final_layout: 0, attachments: [ColorAttachment::default(); 8], attachment_count: 0 });
        depth.pipelines.write_recover().insert(104, PipelineInfo { compare: Compare::Greater, ..PipelineInfo::default() });
        depth.screen.add_view(101);
        depth.screen.add_framebuffer(102, &[101]);
        depth.screen.add_render_pass(103, vec![LoadOp::Clear]);
        assert!(depth.screen.is_image(100, || true));
        *depth.live.lock_recover() = Some(Live { image: 100, format: 0, samples: 1, width: 8, height: 4 });
        *depth.chosen.lock_recover() = Some(Chosen { image: 100, format: 0, layout: 1, width: 8, height: 4, linear: false });
        depth.watched_image.store(100, Ordering::Relaxed);

        depth.forget_view(101);
        assert!(depth.views.lock_recover().is_empty());
        assert!(depth.framebuffers.lock_recover().is_empty(), "framebuffer que citava a view sai junto");
        assert!(!depth.screen.is_view(101));

        depth.forget_framebuffer(102);
        depth.forget_render_pass(103);
        depth.forget_pipeline(104);
        assert!(depth.render_passes.lock_recover().is_empty());
        assert!(depth.pipelines.read_recover().is_empty());

        assert!(depth.forget_image(100), "era imagem de profundidade anotada");
        assert!(depth.images.lock_recover().is_empty());
        assert!(depth.live.lock_recover().is_none(), "a cópia do present não lê imagem destruída");
        assert!(depth.chosen().is_none());
        assert_eq!(depth.watched_image.load(Ordering::Relaxed), 0);
        assert!(!depth.screen.is_image(100, || false), "handle reusado pergunta de novo");
        assert!(!depth.forget_image(100), "segunda vez não é mais anotada");
    }

    #[test]
    fn command_pool_lifecycle_clears_recording_state() {
        let depth = depth();
        depth.command_pools.track_pool(200);
        depth.command_pools.track_buffers(200, &[201, 202, 203]);
        for cmd in [201, 202, 203] {
            depth.cmds.lock(cmd).insert(cmd, CmdState::default());
        }
        // Reset de um command buffer: só ele perde o estado.
        depth.forget_command_buffer(201);
        assert!(!depth.cmds.lock(201).contains_key(&201));
        assert!(depth.cmds.lock(202).contains_key(&202));
        // Reset do pool: todos perdem o estado, mas o pool continua conhecido.
        depth.cmds.lock(201).insert(201, CmdState::default());
        depth.reset_command_pool(200);
        for cmd in [201, 202, 203] {
            assert!(!depth.cmds.lock(cmd).contains_key(&cmd));
        }
        assert_eq!(depth.command_pools.buffers_of(200).len(), 3);
        // Liberar um e destruir o pool: o resto morre com o pool.
        depth.cmds.lock(202).insert(202, CmdState::default());
        depth.cmds.lock(203).insert(203, CmdState::default());
        depth.forget_command_buffers(200, &[202]);
        assert!(!depth.cmds.lock(202).contains_key(&202));
        depth.forget_command_pool(200);
        assert!(!depth.cmds.lock(203).contains_key(&203), "command buffer do pool destruído não deixa estado");
        assert!(depth.command_pools.buffers_of(200).is_empty());
    }
}
