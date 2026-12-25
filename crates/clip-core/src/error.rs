use std::fmt;

pub type Result<T> = std::result::Result<T, Error>;

/// Why a module could not do its job. The engine decides what to retry from the variant, not from the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The GPU, encoder or audio device disappeared. Rebuild the module and try again.
    DeviceLost(String),
    /// This PC cannot do it (for example, no AV1 encoder). Trying again does not help.
    Unsupported(String),
    /// There is no complete video to save yet.
    NothingToSave,
    /// Reading or writing a file failed.
    Io(String),
    Other(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::DeviceLost(m) => write!(f, "device lost: {m}"),
            Error::Unsupported(m) => write!(f, "not supported: {m}"),
            Error::NothingToSave => f.write_str("nothing to save yet"),
            Error::Io(m) => write!(f, "file error: {m}"),
            Error::Other(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e.to_string())
    }
}
