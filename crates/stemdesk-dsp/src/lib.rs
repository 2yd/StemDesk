pub mod dsp_core;
pub mod fx;
pub mod inst;
pub mod io;
pub mod midi;
pub mod param;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum DspError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("DSP error: {0}")]
    Message(String),
}

#[cfg(test)]
mod tests;
