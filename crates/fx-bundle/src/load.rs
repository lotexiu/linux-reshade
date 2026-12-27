//! Leitura do bundle em disco.

use crate::{Error, Manifest};
use std::collections::HashMap;
use std::sync::Arc;
use std::fs;
use std::path::{Path, PathBuf};
use i18n::{fmt, tr};

/// Limites para um bundle corrompido ou malicioso não consumir memória à toa.
const MAX_MANIFEST_BYTES: u64 = 4 << 20;
const MAX_SPIRV_BYTES: u64 = 8 << 20;
/// Teto do SPIR-V somado (arquivos distintos): bundles reais ficam abaixo de 1 MiB.
const MAX_TOTAL_SPIRV_BYTES: u64 = 32 << 20;
const SPIRV_MAGIC: u32 = 0x0723_0203;

/// Um bundle carregado e validado: manifesto e o SPIR-V (em palavras de 32 bits) de cada entry point.
#[derive(Debug)]
pub struct Bundle {
    pub manifest: Manifest,
    /// Identifica este bundle entre processos (a layer e o app de controle): hash do `manifest.json` e
    /// de todo o SPIR-V. Muda quando o efeito é recompilado com qualquer diferença, inclusive só no
    /// corpo de um shader (que deixa o manifesto idêntico).
    pub id: u64,
    shaders: HashMap<String, Arc<Vec<u32>>>,
    /// Pixels das texturas que vêm de arquivo, pela posição da textura no manifesto.
    images: HashMap<usize, crate::images::TextureImage>,
}

fn io(path: &Path, source: std::io::Error) -> Error {
    Error::Io { path: path.to_path_buf(), source }
}

fn read_limited(path: &Path, max: u64) -> Result<Vec<u8>, Error> {
    use std::io::Read;
    // O limite vale para a leitura, não só para o metadata: um symlink para /dev/zero (len 0)
    // ou um arquivo que cresce entre o metadata e a leitura não pode estourar a memória.
    let file = fs::File::open(path).map_err(|e| io(path, e))?;
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes).map_err(|e| io(path, e))?;
    if bytes.len() as u64 > max {
        return Err(Error::Invalid(fmt("{} has {} bytes (maximum {})", &[&path.display(), &bytes.len(), &max])));
    }
    Ok(bytes)
}

const FNV_OFFSET: u64 = 0xCBF2_9CE4_8422_2325;

/// Continua um FNV-1a de 64 bits sobre `bytes`: simples, estável entre versões e sem dependências.
/// Não é criptográfico; só precisa distinguir bundles diferentes.
fn fnv1a64_extend(hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(hash, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01B3))
}

pub fn fnv1a64(bytes: &[u8]) -> u64 {
    fnv1a64_extend(FNV_OFFSET, bytes)
}

/// Converte bytes de um `.spv` (little endian) em palavras, conferindo o tamanho e o magic number.
pub fn spirv_words(bytes: &[u8]) -> Result<Vec<u32>, Error> {
    if bytes.len() < 20 || bytes.len() % 4 != 0 {
        return Err(Error::Invalid(fmt("SPIR-V with {} bytes", &[&bytes.len()])));
    }
    let words: Vec<u32> = bytes.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
    if words[0] != SPIRV_MAGIC {
        return Err(Error::Invalid(tr("SPIR-V without the magic number").into()));
    }
    Ok(words)
}

impl Bundle {
    /// Carrega e valida o bundle em `dir`.
    pub fn load(dir: &Path) -> Result<Self, Error> {
        let manifest_path: PathBuf = dir.join("manifest.json");
        let bytes = read_limited(&manifest_path, MAX_MANIFEST_BYTES)?;
        let mut id = fnv1a64(&bytes);
        let text = String::from_utf8(bytes).map_err(|_| Error::Parse(tr("not UTF-8").into()))?;
        let manifest = Manifest::parse(&text)?;
        manifest.validate()?;

        // Um arquivo por entry point no formato atual, mas nada impede vários entry points
        // apontarem para o mesmo .spv: lê, guarda e hasheia cada arquivo distinto uma vez só.
        let mut shaders = HashMap::new();
        let mut by_file: HashMap<&str, Arc<Vec<u32>>> = HashMap::new();
        let mut total_spirv: u64 = 0;
        for entry in &manifest.entry_points {
            if let Some(words) = by_file.get(entry.file.as_str()) {
                shaders.insert(entry.name.clone(), words.clone());
                continue;
            }
            // `validate` já garantiu que `file` é um nome simples, sem diretórios.
            let path = dir.join(&entry.file);
            let bytes = read_limited(&path, MAX_SPIRV_BYTES)?;
            total_spirv += bytes.len() as u64;
            if total_spirv > MAX_TOTAL_SPIRV_BYTES {
                return Err(Error::Invalid(fmt("SPIR-V total of {} bytes (maximum {})", &[&total_spirv, &MAX_TOTAL_SPIRV_BYTES])));
            }
            let words = Arc::new(spirv_words(&bytes).map_err(|e| Error::Invalid(format!("{}: {e}", entry.file)))?);
            // O SPIR-V entra no id na ordem em que os arquivos aparecem no manifesto (determinístico).
            for word in words.iter() {
                id = fnv1a64_extend(id, &word.to_le_bytes());
            }
            by_file.insert(entry.file.as_str(), words.clone());
            shaders.insert(entry.name.clone(), words);
        }
        // As imagens também identificam o bundle: trocar o PNG de uma textura tem de reconstruir o efeito.
        let mut images = HashMap::new();
        for (index, image) in crate::images::load_all(dir, &manifest)? {
            id = fnv1a64_extend(id, &(index as u32).to_le_bytes());
            id = fnv1a64_extend(id, &image.width.to_le_bytes());
            id = fnv1a64_extend(id, &image.height.to_le_bytes());
            id = fnv1a64_extend(id, &image.rgba);
            images.insert(index, image);
        }
        Ok(Self { manifest, id, shaders, images })
    }

    /// Identidade dos parâmetros deste efeito, igual em todas as resoluções (ver `uniforms::params_id`).
    pub fn params_id(&self) -> u64 {
        crate::uniforms::params_id(&self.manifest)
    }

    /// A imagem da textura `index` do manifesto, se ela vem de arquivo e o bundle a tem.
    pub fn image(&self, index: usize) -> Option<&crate::images::TextureImage> {
        self.images.get(&index)
    }

    /// SPIR-V do entry point `name` (um nome presente em `manifest.entry_points`).
    pub fn shader(&self, name: &str) -> Option<&[u32]> {
        self.shaders.get(name).map(|w| w.as_slice())
    }
}

#[cfg(test)]
mod tests {
    use super::fnv1a64;

    #[test]
    fn fnv1a_matches_the_reference_vectors() {
        // Vetores de teste publicados do FNV-1a de 64 bits.
        assert_eq!(fnv1a64(b""), 0xCBF2_9CE4_8422_2325);
        assert_eq!(fnv1a64(b"a"), 0xAF63_DC4C_8601_EC8C);
        assert_eq!(fnv1a64(b"foobar"), 0x8594_4171_F739_67E8);
    }
}
