//! Error types for the Python sandbox.

use thiserror::Error;

/// Errors that can occur during sandbox operations.
#[derive(Debug, Error)]
pub enum SandboxError {
    /// Error from the Wasmtime WASM engine.
    #[error("WASM engine error: {0}")]
    Engine(#[from] anyhow::Error),

    /// Python runtime failed to start.
    /// This typically means python.wasm couldn't be loaded or instantiated.
    #[error("Python runtime failed to start: {0}")]
    StartFailure(String),

    /// Invalid configuration value.
    #[error("Invalid configuration: {0}")]
    Config(String),

    /// Host filesystem I/O error.
    #[error("Host I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Error during pip package installation.
    #[error("Pip install error: {0}")]
    PipInstall(String),

    /// Error loading or parsing the config file.
    #[error("Config file error: {0}")]
    ConfigFile(String),

    /// CLI argument parsing error.
    #[error("CLI error: {0}")]
    Cli(String),
}

impl SandboxError {
    /// Returns true if this is a configuration-related error.
    pub fn is_config_error(&self) -> bool {
        matches!(self, SandboxError::Config(_) | SandboxError::ConfigFile(_))
    }

    /// Returns true if this is an I/O error.
    pub fn is_io_error(&self) -> bool {
        matches!(self, SandboxError::Io(_))
    }

    /// Returns true if this is a WASM engine error.
    pub fn is_engine_error(&self) -> bool {
        matches!(self, SandboxError::Engine(_))
    }
}
