//! Core sandbox execution using Wasmtime and WASI.
//!
//! This module provides the low-level WASM execution environment with:
//! - Memory limiting via ResourceLimiter
//! - CPU limiting via fuel consumption
//! - Timeout via epoch interruption
//! - Virtual filesystem for sandboxed execution
//!
//! # Security Model
//!
//! The sandbox provides isolation through WASI's capability-based security:
//! - No host filesystem access except explicitly preopened directories
//! - No network access unless explicitly enabled
//! - Memory and CPU limits enforced by Wasmtime
//! - All system calls go through WASI which provides a controlled interface

use crate::config::SandboxConfig;
use crate::error::SandboxError;
use crate::types::SandboxLimits;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use wasmtime::{Config, Engine, Linker, Module, Store, StoreLimits, StoreLimitsBuilder};
use wasmtime_wasi::preview1::{self, WasiP1Ctx};
use wasmtime_wasi::{DirPerms, FilePerms, WasiCtxBuilder};

/// Convert os_pipe::PipeWriter to std::fs::File
#[cfg(windows)]
fn pipe_writer_to_file(pipe: os_pipe::PipeWriter) -> std::fs::File {
    use std::os::windows::io::{FromRawHandle, IntoRawHandle};
    unsafe { std::fs::File::from_raw_handle(pipe.into_raw_handle()) }
}

#[cfg(unix)]
fn pipe_writer_to_file(pipe: os_pipe::PipeWriter) -> std::fs::File {
    use std::os::unix::io::{FromRawFd, IntoRawFd};
    unsafe { std::fs::File::from_raw_fd(pipe.into_raw_fd()) }
}

/// Host state for the WASM store, containing WASI context and resource limits.
pub struct SandboxState {
    pub wasi: WasiP1Ctx,
    pub limits: StoreLimits,
    pub fuel_exhausted: bool,
    pub memory_exhausted: bool,
}

impl SandboxState {
    pub fn new(wasi: WasiP1Ctx, limits: StoreLimits) -> Self {
        Self {
            wasi,
            limits,
            fuel_exhausted: false,
            memory_exhausted: false,
        }
    }
}

/// Create a Wasmtime engine configured for sandboxed execution.
pub fn create_engine() -> Result<Engine, SandboxError> {
    let mut config = Config::new();
    config.consume_fuel(true);
    config.epoch_interruption(true);
    config.wasm_component_model(false);

    Engine::new(&config).map_err(|e| SandboxError::Engine(e.into()))
}

/// Build WASI context with the virtual filesystem.
///
/// # Arguments
/// * `args` - Command line arguments for the WASM module (e.g., ["python", "/sandbox/main.py"])
/// * `env_vars` - Environment variables to set
/// * `sandbox_dir` - Host path to sandbox temp directory (contains main.py, site-packages, etc.)
/// * `wheel_cache_dir` - Optional host path to wheel cache (mounted at /sandbox/cache-wheels)
/// * `config` - Sandbox configuration for extra mounts
/// * `allow_network` - Whether to enable network access for this execution
/// * `stdout_pipe` - Pipe for stdout capture
/// * `stderr_pipe` - Pipe for stderr capture
pub fn build_wasi_ctx(
    args: &[String],
    env_vars: &[(&str, &str)],
    sandbox_dir: &Path,
    wheel_cache_dir: Option<&Path>,
    config: &SandboxConfig,
    allow_network: bool,
    stdout_pipe: os_pipe::PipeWriter,
    stderr_pipe: os_pipe::PipeWriter,
) -> Result<WasiP1Ctx, SandboxError> {
    let mut builder = WasiCtxBuilder::new();

    // Set arguments
    builder.args(args);

    // Set environment variables
    for (key, value) in env_vars {
        builder.env(key, value);
    }

    // Set PYTHONPATH to include site-packages
    builder.env("PYTHONPATH", "/sandbox/site-packages");
    builder.env("HOME", "/sandbox");
    builder.env("TMPDIR", "/sandbox/tmp");

    // Mount the sandbox directory at /sandbox (read-write)
    builder
        .preopened_dir(sandbox_dir, "/sandbox", DirPerms::all(), FilePerms::all())
        .map_err(|e| SandboxError::StartFailure(format!("Failed to mount sandbox dir: {}", e)))?;

    // Mount wheel cache at /sandbox/cache-wheels (read-write for pip to use)
    if let Some(cache_dir) = wheel_cache_dir {
        if cache_dir.exists() {
            builder
                .preopened_dir(
                    cache_dir,
                    "/sandbox/cache-wheels",
                    DirPerms::all(),
                    FilePerms::all(),
                )
                .map_err(|e| {
                    SandboxError::StartFailure(format!("Failed to mount wheel cache: {}", e))
                })?;
        }
    }

    // Mount extra readonly directories
    for (idx, mount_path) in config.extra_readonly_mounts.iter().enumerate() {
        if mount_path.exists() {
            let guest_path = format!("/mnt/ro{}", idx);
            builder
                .preopened_dir(mount_path, &guest_path, DirPerms::READ, FilePerms::READ)
                .map_err(|e| {
                    SandboxError::StartFailure(format!(
                        "Failed to mount readonly dir {:?}: {}",
                        mount_path, e
                    ))
                })?;
        }
    }

    // Mount extra read-write directories
    for (idx, mount_path) in config.extra_readwrite_mounts.iter().enumerate() {
        if mount_path.exists() {
            let guest_path = format!("/mnt/rw{}", idx);
            builder
                .preopened_dir(mount_path, &guest_path, DirPerms::all(), FilePerms::all())
                .map_err(|e| {
                    SandboxError::StartFailure(format!(
                        "Failed to mount read-write dir {:?}: {}",
                        mount_path, e
                    ))
                })?;
        }
    }

    // Enable network access if requested
    if allow_network {
        builder.inherit_network();
    }

    // Set up stdout/stderr pipes
    let stdout_file = pipe_writer_to_file(stdout_pipe);
    let stderr_file = pipe_writer_to_file(stderr_pipe);

    builder.stdout(wasmtime_wasi::OutputFile::new(stdout_file));
    builder.stderr(wasmtime_wasi::OutputFile::new(stderr_file));

    // Build the WASI P1 context
    Ok(builder.build_p1())
}

/// Execute a WASM module with the given configuration.
///
/// # Arguments
/// * `engine` - The Wasmtime engine
/// * `module` - The compiled WASM module
/// * `args` - Command line arguments
/// * `env_vars` - Environment variables
/// * `sandbox_dir` - Path to sandbox directory
/// * `wheel_cache_dir` - Optional path to wheel cache
/// * `config` - Sandbox configuration
/// * `limits` - Resource limits
/// * `allow_network` - Whether to enable network access
///
/// # Returns
/// Tuple of (exit_code, stdout, stderr, timed_out, fuel_exhausted, memory_exhausted)
pub fn execute_wasm(
    engine: &Engine,
    module: &Module,
    args: &[String],
    env_vars: &[(&str, &str)],
    sandbox_dir: &Path,
    wheel_cache_dir: Option<&Path>,
    config: &SandboxConfig,
    limits: &SandboxLimits,
    allow_network: bool,
) -> Result<(i32, String, String, bool, bool, bool), SandboxError> {
    // Create pipes for stdout/stderr capture
    let (stdout_read, stdout_write) = os_pipe::pipe().map_err(SandboxError::Io)?;
    let (stderr_read, stderr_write) = os_pipe::pipe().map_err(SandboxError::Io)?;

    // Build WASI context
    let wasi = build_wasi_ctx(
        args,
        env_vars,
        sandbox_dir,
        wheel_cache_dir,
        config,
        allow_network,
        stdout_write,
        stderr_write,
    )?;

    // Build store limits
    let store_limits = StoreLimitsBuilder::new()
        .memory_size(limits.max_memory_bytes)
        .build();

    let state = SandboxState::new(wasi, store_limits);
    let mut store = Store::new(engine, state);

    // Set up resource limiting
    store.limiter(|state| &mut state.limits);

    // Add fuel
    store
        .set_fuel(limits.max_fuel)
        .map_err(|e| SandboxError::Engine(e.into()))?;

    // Set epoch deadline
    store.epoch_deadline_trap();
    store.set_epoch_deadline(1);

    // Create linker and add WASI
    let mut linker: Linker<SandboxState> = Linker::new(engine);
    preview1::add_to_linker_sync(&mut linker, |state| &mut state.wasi)
        .map_err(|e| SandboxError::Engine(e.into()))?;

    // Instantiate module
    let instance = linker.instantiate(&mut store, module).map_err(|e| {
        SandboxError::StartFailure(format!("Failed to instantiate module: {}", e))
    })?;

    // Get the _start function
    let start = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .map_err(|e| {
            SandboxError::StartFailure(format!("Failed to get _start function: {}", e))
        })?;

    // Set up timeout if configured
    let timed_out = Arc::new(AtomicBool::new(false));
    let engine_clone = engine.clone();
    let timed_out_clone = timed_out.clone();

    let timeout_handle = if let Some(timeout) = limits.timeout {
        let handle = std::thread::spawn(move || {
            std::thread::sleep(timeout);
            timed_out_clone.store(true, Ordering::SeqCst);
            engine_clone.increment_epoch();
        });
        Some(handle)
    } else {
        None
    };

    // Execute
    let result = start.call(&mut store, ());

    // Drop store to close write ends of pipes
    drop(store);

    // Read captured output
    let mut stdout_content = String::new();
    let mut stderr_content = String::new();

    let mut stdout_reader = std::io::BufReader::new(stdout_read);
    let mut stderr_reader = std::io::BufReader::new(stderr_read);
    let _ = stdout_reader.read_to_string(&mut stdout_content);
    let _ = stderr_reader.read_to_string(&mut stderr_content);

    // Check results
    let was_timed_out = timed_out.load(Ordering::SeqCst);

    // Ensure timeout thread finishes (it will complete after sleep or engine increment)
    if let Some(handle) = timeout_handle {
        // Use a short timeout for joining to avoid blocking indefinitely
        // The thread should complete quickly after we've finished execution
        let _ = handle.join();
    }

    match result {
        Ok(()) => Ok((0, stdout_content, stderr_content, false, false, false)),
        Err(trap) => {
            let trap_str = trap.to_string();

            // Check for various trap conditions
            let is_fuel_exhausted = trap_str.contains("fuel") || trap_str.contains("out of fuel");
            let is_memory_exhausted = trap_str.contains("memory") && trap_str.contains("limit");
            let is_epoch_interrupt = trap_str.contains("epoch") || trap_str.contains("interrupt");

            if was_timed_out || is_epoch_interrupt {
                Ok((1, stdout_content, stderr_content, true, false, false))
            } else if is_fuel_exhausted {
                Ok((1, stdout_content, stderr_content, false, true, false))
            } else if is_memory_exhausted {
                Ok((1, stdout_content, stderr_content, false, false, true))
            } else {
                // Regular exit with non-zero code or other trap
                // Try to extract exit code from WASI exit
                if trap_str.contains("exit") {
                    // Parse exit code from trap message if possible
                    let exit_code = extract_exit_code(&trap_str).unwrap_or(1);
                    Ok((
                        exit_code,
                        stdout_content,
                        stderr_content,
                        false,
                        false,
                        false,
                    ))
                } else {
                    Err(SandboxError::Engine(trap.into()))
                }
            }
        }
    }
}

/// Try to extract exit code from trap message
fn extract_exit_code(trap_str: &str) -> Option<i32> {
    // Common patterns: "exit with code 1", "exited with code: 1"
    for pattern in &["code ", "code: "] {
        if let Some(pos) = trap_str.find(pattern) {
            let after = &trap_str[pos + pattern.len()..];
            let code_str: String = after
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '-')
                .collect();
            if let Ok(code) = code_str.parse() {
                return Some(code);
            }
        }
    }
    None
}

/// Create the sandbox temporary directory structure.
///
/// Creates:
/// - /sandbox/main.py (the user's script)
/// - /sandbox/site-packages/ (for pip installs)
/// - /sandbox/tmp/ (temporary directory)
pub fn create_sandbox_dir(code: &str) -> Result<tempfile::TempDir, SandboxError> {
    let temp_dir = tempfile::tempdir()?;
    let sandbox_path = temp_dir.path();

    // Create subdirectories
    std::fs::create_dir_all(sandbox_path.join("site-packages"))?;
    std::fs::create_dir_all(sandbox_path.join("tmp"))?;

    // Write the user's script
    std::fs::write(sandbox_path.join("main.py"), code)?;

    Ok(temp_dir)
}

/// Load and compile the Python WASM module.
pub fn load_python_module(
    engine: &Engine,
    python_wasm_path: &Path,
) -> Result<Module, SandboxError> {
    if !python_wasm_path.exists() {
        return Err(SandboxError::StartFailure(format!(
            "Python WASM file not found at {:?}. Please download python.wasm and place it at this path, \
            or set SANDBOX_PYTHON_WASM_PATH environment variable.",
            python_wasm_path
        )));
    }

    Module::from_file(engine, python_wasm_path)
        .map_err(|e| SandboxError::StartFailure(format!("Failed to load Python WASM: {}", e)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_exit_code() {
        assert_eq!(extract_exit_code("exit with code 42"), Some(42));
        assert_eq!(extract_exit_code("exited with code: 1"), Some(1));
        assert_eq!(extract_exit_code("no code here"), None);
    }

    #[test]
    fn test_create_sandbox_dir() {
        let dir = create_sandbox_dir("print('hello')").unwrap();
        assert!(dir.path().join("main.py").exists());
        assert!(dir.path().join("site-packages").is_dir());
        assert!(dir.path().join("tmp").is_dir());
    }
}
