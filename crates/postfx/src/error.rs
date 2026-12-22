use ash::vk;
use std::fmt;

#[derive(Debug)]
pub enum Error {
    /// Uma chamada do Vulkan falhou.
    Vulkan(vk::Result),
    /// O efeito (ou o alvo) usa algo que esta versão não executa; a mensagem diz o quê.
    Unsupported(String),
    /// O efeito amostra a profundidade e o jogo não a oferece (ou o layout é desconhecido).
    /// Tipado, não string: quem tenta de novo com uma profundidade falsa casa no tipo, sem
    /// procurar palavra na mensagem (i18n já quebrou isso duas vezes).
    NeedsDepth { pass: usize, layout_unknown: bool },
    /// O bundle ou os argumentos são inconsistentes.
    Invalid(String),
}

impl From<vk::Result> for Error {
    fn from(r: vk::Result) -> Self {
        Error::Vulkan(r)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Vulkan(r) => write!(f, "Vulkan failure (code {})", r.as_raw()),
            Error::Unsupported(what) => write!(f, "not supported: {what}"),
            Error::NeedsDepth { pass, layout_unknown: false } => write!(f, "not supported: pass {pass}: samples the depth and this game does not offer it (or it has not been found yet)"),
            Error::NeedsDepth { pass, layout_unknown: true } => write!(f, "not supported: pass {pass}: samples the depth, but the image layout is unknown"),
            Error::Invalid(why) => write!(f, "invalid: {why}"),
        }
    }
}

impl Error {
    /// Recusa explícita (a etapa pode ser pulada): `Unsupported` ou falta de profundidade.
    pub fn is_unsupported(&self) -> bool {
        matches!(self, Error::Unsupported(_) | Error::NeedsDepth { .. })
    }

    /// O motivo, como texto para mostrar/logar.
    pub fn reason(&self) -> String {
        match self {
            Error::Unsupported(why) => why.clone(),
            other => other.to_string(),
        }
    }
}

impl std::error::Error for Error {}

pub(crate) fn unsupported(what: impl Into<String>) -> Error {
    Error::Unsupported(what.into())
}
