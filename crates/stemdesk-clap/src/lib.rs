//! Cross-platform headless CLAP plugin host for StemDesk vNext.
//!
//! Provides plugin discovery (`scanner`), Surge XT `.fxp` + generic CLAP state loading (`preset`),
//! full parameter/port/latency inspection (`inspect`), and strict CLAP-compliant block-based
//! instrument & effect execution (`session`).

pub mod host;
pub mod inspect;
pub mod preset;
pub mod scanner;
pub mod session;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum ClapError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("CLAP error: {0}")]
    Message(String),
}
