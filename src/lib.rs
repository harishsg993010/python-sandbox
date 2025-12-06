//! # Sandbox Python
//!
//! A cross-platform Python sandbox runtime using Wasmtime and WASI.
//!
//! This library provides a safe way to execute untrusted Python code with:
//! - Memory limits
//! - CPU/fuel limits
//! - Timeout enforcement
//! - Isolated filesystem
//! - Optional pip package installation
//! - Configurable wheel caching
//!
//! ## Security Model
//!
//! The sandbox uses WebAssembly (WASM) and WASI to provide isolation:
//!
//! - **No host filesystem access**: Only explicitly mounted directories are accessible
//! - **No network access**: Network is disabled by default (can be enabled for pip)
//! - **Memory limits**: Enforced via Wasmtime's ResourceLimiter
//! - **CPU limits**: Enforced via fuel consumption
//! - **Timeout**: Enforced via epoch interruption
//!
//! ## Configuration
//!
//! Configuration is loaded from multiple sources with precedence:
//! 1. CLI flags (highest)
//! 2. Environment variables
//! 3. Config file (TOML)
//! 4. Built-in defaults (lowest)
//!
//! ## Obtaining python.wasm
//!
//! You need a WASI-compatible Python interpreter. Options include:
//! - [CPython WASI builds](https://github.com/nicehero/aspect-ratio-helper)
//! - [PyScript's Python WASM](https://pyscript.net/)
//! - [Pyodide](https://pyodide.org/) (partial WASI support)
//!
//! Place `python.wasm` in the current directory or set `SANDBOX_PYTHON_WASM_PATH`.
//!
//! ## Example
//!
//! ```no_run
//! use sandbox_python::{run_python_in_sandbox, load_config, SandboxLimits};
//! use std::path::Path;
//! use std::time::Duration;
//!
//! // Load configuration
//! let config = load_config().unwrap();
//!
//! // Define limits
//! let limits = SandboxLimits {
//!     max_memory_bytes: 64 * 1024 * 1024, // 64 MiB
//!     max_fuel: 10_000_000_000,
//!     timeout: Some(Duration::from_millis(500)),
//! };
//!
//! // Run Python code
//! let result = run_python_in_sandbox(
//!     "print('Hello, sandbox!')",
//!     &[],
//!     limits,
//!     Path::new("python.wasm"),
//!     Path::new(".wheels"),
//!     &config,
//! ).unwrap();
//!
//! println!("Output: {}", result.stdout);
//! ```

pub mod cli;
pub mod config;
pub mod error;
pub mod pip_installer;
pub mod sandbox;
pub mod types;

// Re-export main types
pub use config::{load_config, load_config_with_path, SandboxConfig};
pub use error::SandboxError;
pub use types::{SandboxLimits, SandboxResult};

use std::path::Path;

/// Execute Python code in a sandboxed WASM environment.
///
/// This is the main entry point for running Python code in the sandbox.
/// It handles:
/// 1. Setting up the virtual filesystem
/// 2. Installing any requested pip packages
/// 3. Executing the Python script
/// 4. Capturing output and enforcing limits
///
/// # Arguments
///
/// * `code` - Python source code to execute
/// * `pypi_packages` - Additional PyPI packages to install (on top of config defaults)
/// * `limits` - Resource limits (memory, fuel, timeout)
/// * `python_wasm_path` - Path to the python.wasm file
/// * `wheel_cache_dir` - Directory for caching pip wheels
/// * `config_overrides` - Fully resolved configuration (from config file, env, CLI)
///
/// # Returns
///
/// Returns `SandboxResult` containing:
/// - Exit code
/// - Captured stdout/stderr
/// - Timeout/fuel/memory exhaustion flags
/// - Any pip installation errors
///
/// # Errors
///
/// Returns `SandboxError` if:
/// - python.wasm cannot be loaded
/// - WASM module fails to instantiate
/// - Filesystem setup fails
///
/// # Example
///
/// ```no_run
/// use sandbox_python::{run_python_in_sandbox, SandboxConfig, SandboxLimits};
/// use std::path::Path;
/// use std::time::Duration;
///
/// let result = run_python_in_sandbox(
///     "import sys; print(sys.version)",
///     &["six".to_string()],
///     SandboxLimits::default(),
///     Path::new("python.wasm"),
///     Path::new(".wheels"),
///     &SandboxConfig::default(),
/// );
/// ```
pub fn run_python_in_sandbox(
    code: &str,
    pypi_packages: &[String],
    limits: SandboxLimits,
    python_wasm_path: &Path,
    wheel_cache_dir: &Path,
    config_overrides: &SandboxConfig,
) -> Result<SandboxResult, SandboxError> {
    // Ensure wheel cache directory exists
    pip_installer::ensure_wheel_cache(wheel_cache_dir)?;

    // Create sandbox directory with user script
    let sandbox_dir = sandbox::create_sandbox_dir(code)?;

    // Get effective package list (config defaults + explicit)
    let effective_packages = pip_installer::get_effective_packages(config_overrides, pypi_packages);

    // Install packages if any
    let pip_errors = if !effective_packages.is_empty() {
        pip_installer::install_packages(
            &effective_packages,
            python_wasm_path,
            sandbox_dir.path(),
            wheel_cache_dir,
            config_overrides,
        )
    } else {
        Vec::new()
    };

    // Create engine and load module
    let engine = sandbox::create_engine()?;
    let module = sandbox::load_python_module(&engine, python_wasm_path)?;

    // Run the user's script
    let args = vec!["python".to_string(), "/sandbox/main.py".to_string()];
    let env_vars: Vec<(&str, &str)> = vec![];

    let (exit_code, stdout, stderr, timed_out, fuel_exhausted, memory_exhausted) =
        sandbox::execute_wasm(
            &engine,
            &module,
            &args,
            &env_vars,
            sandbox_dir.path(),
            Some(wheel_cache_dir),
            config_overrides,
            &limits,
            config_overrides.allow_network_for_user_code,
        )?;

    Ok(SandboxResult {
        exit_code,
        stdout,
        stderr,
        timed_out,
        fuel_exhausted,
        memory_exhausted,
        pip_errors,
    })
}

/// Run Python code with default configuration.
///
/// This is a convenience function that uses default limits and configuration.
/// For more control, use `run_python_in_sandbox` directly.
///
/// # Arguments
///
/// * `code` - Python source code to execute
/// * `python_wasm_path` - Path to python.wasm
///
/// # Example
///
/// ```no_run
/// use sandbox_python::run_python_simple;
/// use std::path::Path;
///
/// let result = run_python_simple("print(2 + 2)", Path::new("python.wasm"));
/// ```
pub fn run_python_simple(code: &str, python_wasm_path: &Path) -> Result<SandboxResult, SandboxError> {
    let config = load_config()?;
    let limits = config.default_limits.clone();
    let wheel_cache_dir = config.effective_wheel_cache_dir()?;

    run_python_in_sandbox(
        code,
        &[],
        limits,
        python_wasm_path,
        &wheel_cache_dir,
        &config,
    )
}
