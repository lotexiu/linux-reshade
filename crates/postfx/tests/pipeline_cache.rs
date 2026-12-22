//! O cache de pipelines não pode vazar para quem usa o postfx sem chamar `release`:
//! a última guarda grava e destrói o `VkPipelineCache` (a validação acusava 26 vezes
//! `vkDestroyDevice` com o cache vivo na suíte inteira).

mod common;

use ash::vk::Handle;
use common::Gpu;
use postfx::pipeline_cache;

#[test]
fn the_last_guard_destroys_the_cache_and_a_stale_guard_does_not_touch_the_next_one() {
    let Some(gpu) = Gpu::software() else {
        eprintln!("sem dispositivo Vulkan; teste ignorado");
        return;
    };
    unsafe {
        let first = pipeline_cache::acquire(&gpu.device);
        let second = pipeline_cache::acquire(&gpu.device);
        assert!(!first.handle().is_null(), "o cache deveria existir com guardas vivas");
        assert_eq!(first.handle(), second.handle(), "um cache só por dispositivo");
        drop(first);
        assert!(!second.handle().is_null(), "ainda há uma guarda: o cache continua");

        // Liberação forçada com guarda viva: a guarda velha vira inofensiva e não pode
        // destruir o cache novo (o dispositivo pode até reusar o mesmo handle).
        pipeline_cache::release(&gpu.device);
        assert!(second.handle().is_null(), "depois do release forçado a guarda não manda mais");
        let third = pipeline_cache::acquire(&gpu.device);
        assert!(!third.handle().is_null());
        drop(second);
        assert!(!third.handle().is_null(), "a guarda velha não destruiu o cache novo");
        drop(third);
        // Sem guardas, salvar não inventa cache nenhum (nem regrava o arquivo à toa).
        pipeline_cache::save(&gpu.device);
    }
    // O `Drop` do `Gpu` destrói o dispositivo: com a validação ligada, um cache vazado
    // apareceria aqui como VUID-vkDestroyDevice-device-05137.
}
