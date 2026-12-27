//! Recursos de GPU que um efeito possui além das imagens: buffers de uniforms e samplers.

use super::convert;
use crate::memory::find_memory_type;
use ash::vk;
use fx_bundle::manifest::Sampler;

/// Buffer de uniforms visível ao host, mapeado de forma permanente.
pub struct UniformBuffer {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    ptr: *mut u8,
    size: usize,
}

impl Default for UniformBuffer {
    fn default() -> Self {
        Self { buffer: vk::Buffer::null(), memory: vk::DeviceMemory::null(), ptr: std::ptr::null_mut(), size: 0 }
    }
}

impl UniformBuffer {
    /// Cria um buffer de `initial.len()` bytes (no mínimo 16) já preenchido com `initial`.
    ///
    /// # Safety
    /// `device` válido e `memory` do mesmo dispositivo físico.
    pub unsafe fn new(
        device: &ash::Device,
        memory: &vk::PhysicalDeviceMemoryProperties,
        initial: &[u8],
    ) -> Result<Self, vk::Result> {
        unsafe { Self::with_usage(device, memory, initial, vk::BufferUsageFlags::UNIFORM_BUFFER) }
    }

    /// Um buffer de origem de cópias (`TRANSFER_SRC`) com `bytes`, para enviar pixels à GPU.
    ///
    /// # Safety
    /// As mesmas de [`new`](Self::new).
    pub unsafe fn staging(device: &ash::Device, memory: &vk::PhysicalDeviceMemoryProperties, bytes: &[u8]) -> Result<Self, vk::Result> {
        unsafe { Self::with_usage(device, memory, bytes, vk::BufferUsageFlags::TRANSFER_SRC) }
    }

    unsafe fn with_usage(
        device: &ash::Device,
        memory: &vk::PhysicalDeviceMemoryProperties,
        initial: &[u8],
        usage: vk::BufferUsageFlags,
    ) -> Result<Self, vk::Result> {
        let mut ub = Self::default();
        if let Err(e) = unsafe { ub.build(device, memory, initial, usage) } {
            unsafe { ub.destroy(device) };
            return Err(e);
        }
        Ok(ub)
    }

    unsafe fn build(
        &mut self,
        device: &ash::Device,
        memory: &vk::PhysicalDeviceMemoryProperties,
        initial: &[u8],
        usage: vk::BufferUsageFlags,
    ) -> Result<(), vk::Result> {
        self.size = initial.len().max(16);
        unsafe {
            let info = vk::BufferCreateInfo::default()
                .size(self.size as u64)
                .usage(usage)
                .sharing_mode(vk::SharingMode::EXCLUSIVE);
            self.buffer = device.create_buffer(&info, None)?;
            let req = device.get_buffer_memory_requirements(self.buffer);
            let wanted = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
            let type_index = find_memory_type(memory, req.memory_type_bits, wanted).ok_or(vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
            self.memory = device
                .allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(type_index), None)?;
            device.bind_buffer_memory(self.buffer, self.memory, 0)?;
            self.ptr = device.map_memory(self.memory, 0, self.size as u64, vk::MemoryMapFlags::empty())? as *mut u8;
            std::ptr::write_bytes(self.ptr, 0, self.size);
            std::ptr::copy_nonoverlapping(initial.as_ptr(), self.ptr, initial.len());
        }
        Ok(())
    }

    pub fn buffer(&self) -> vk::Buffer {
        self.buffer
    }

    pub fn size(&self) -> usize {
        self.size
    }

    /// Escreve `bytes` em `offset`. Os bytes que passariam do fim do buffer são ignorados.
    ///
    /// # Safety
    /// A GPU não deve estar lendo o buffer neste momento (o chamador espera a fence da imagem).
    pub unsafe fn write(&self, offset: usize, bytes: &[u8]) {
        if self.ptr.is_null() || offset >= self.size {
            return;
        }
        let n = bytes.len().min(self.size - offset);
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.ptr.add(offset), n) };
    }

    /// Libera tudo. Pode ser chamado mais de uma vez.
    ///
    /// # Safety
    /// A GPU não pode estar usando o buffer.
    pub unsafe fn destroy(&mut self, device: &ash::Device) {
        unsafe {
            if !self.ptr.is_null() && self.memory != vk::DeviceMemory::null() {
                device.unmap_memory(self.memory);
                self.ptr = std::ptr::null_mut();
            }
            // O buffer sai antes da memória: liberar memória ainda ligada a um buffer é inválido.
            if self.buffer != vk::Buffer::null() {
                device.destroy_buffer(std::mem::take(&mut self.buffer), None);
            }
            if self.memory != vk::DeviceMemory::null() {
                device.free_memory(std::mem::take(&mut self.memory), None);
            }
        }
    }
}

/// Cria o `VkSampler` correspondente ao sampler do manifesto.
///
/// # Safety
/// `device` válido.
/// Como se filtra a textura de um sampler quando ela é a profundidade do jogo.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DepthFilter {
    NotDepth,
    Nearest,
    Linear,
}

/// `(min_lod, max_lod, lod_bias)` saneados para o Vulkan. A validação do bundle já recusa
/// NaN/inf, mas o manifesto é público e pode ser mutado depois do load: nada não finito vai ao
/// driver, e o bias fica numa faixa que qualquer GPU aceita.
fn lod_values(s: &Sampler) -> (f32, f32, f32) {
    // O ReShade usa ±FLT_MAX como "sem limite"; o Vulkan quer 0..LOD_CLAMP_NONE.
    let min_lod = if s.min_lod.is_nan() || s.min_lod == f32::INFINITY { 0.0 } else { s.min_lod.max(0.0) };
    let max_lod = if s.max_lod.is_nan() || s.max_lod >= 1.0e30 { vk::LOD_CLAMP_NONE } else { s.max_lod.max(min_lod) };
    let lod_bias = if s.lod_bias.is_finite() { s.lod_bias.clamp(-16.0, 16.0) } else { 0.0 };
    (min_lod, max_lod, lod_bias)
}

pub unsafe fn create_sampler(device: &ash::Device, s: &Sampler, depth: DepthFilter) -> Result<vk::Sampler, vk::Result> {
    let (min_lod, max_lod, lod_bias) = lod_values(s);
    // Profundidade: vizinho mais próximo (filtrar profundidade não é garantido em todo formato e não faz sentido).
    let (mag, min, mip) = match depth {
        DepthFilter::Nearest => (vk::Filter::NEAREST, vk::Filter::NEAREST, vk::SamplerMipmapMode::NEAREST),
        DepthFilter::Linear => (vk::Filter::LINEAR, vk::Filter::LINEAR, vk::SamplerMipmapMode::NEAREST),
        DepthFilter::NotDepth => (convert::filter(s.mag_filter), convert::filter(s.min_filter), convert::mipmap_mode(s.mip_filter)),
    };
    let info = vk::SamplerCreateInfo::default()
        .mag_filter(mag)
        .min_filter(min)
        .mipmap_mode(mip)
        .address_mode_u(convert::address(s.address_u))
        .address_mode_v(convert::address(s.address_v))
        .address_mode_w(convert::address(s.address_w))
        .mip_lod_bias(lod_bias)
        .min_lod(min_lod)
        .max_lod(max_lod)
        .border_color(vk::BorderColor::FLOAT_TRANSPARENT_BLACK);
    unsafe { device.create_sampler(&info, None) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fx_bundle::manifest::{Address, Filter};

    fn sampler(min_lod: f32, max_lod: f32, lod_bias: f32) -> Sampler {
        Sampler {
            name: "S".into(),
            unique_name: "S".into(),
            texture: "T".into(),
            min_filter: Filter::Linear,
            mag_filter: Filter::Linear,
            mip_filter: Filter::Linear,
            anisotropic: false,
            address_u: Address::Clamp,
            address_v: Address::Clamp,
            address_w: Address::Clamp,
            min_lod,
            max_lod,
            lod_bias,
            srgb: false,
        }
    }

    #[test]
    fn lod_values_are_sanitized() {
        assert_eq!(lod_values(&sampler(-f32::MAX, f32::MAX, -0.5)), (0.0, vk::LOD_CLAMP_NONE, -0.5), "o caso real do ReShade");
        assert_eq!(lod_values(&sampler(f32::NAN, f32::NAN, f32::NAN)), (0.0, vk::LOD_CLAMP_NONE, 0.0));
        assert_eq!(lod_values(&sampler(f32::INFINITY, f32::INFINITY, f32::INFINITY)), (0.0, vk::LOD_CLAMP_NONE, 0.0));
        assert_eq!(lod_values(&sampler(2.0, 1.0, 100.0)), (2.0, 2.0, 16.0), "max abaixo do min e bias absurdo são grampeados");
    }
}
