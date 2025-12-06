//! Command-line interface for the Python sandbox.
//!
//! The CLI supports:
//! - Inline code execution (`--code "print(1+2)"`)
//! - File execution (`--file script.py`)
//! - Pip package installation (`--pip six --pip attrs`)
//! - Resource limits (`--max-mem`, `--max-fuel`, `--timeout-ms`)
//! - Configuration overrides (`--config-file`, `--python-wasm`, `--wheel-cache`)
//! - JSON output mode (`--json`)
//! - Show effective configuration (`--show-config`)
//!
//! # Precedence
//!
//! CLI flags override environment variables, which override config file values,
//! which override built-in defaults.

use crate::config::{load_config_with_path, SandboxConfig};
use crate::error::SandboxError;
use crate::{run_python_in_sandbox, SandboxResult};
use clap::Parser;
use std::path::PathBuf;
use std::time::Duration;

/// Cross-platform Python sandbox runtime using WebAssembly
#[derive(Parser, Debug)]
#[command(name = "sandbox-python")]
#[command(author, version, about, long_about = None)]
pub struct Cli {
    /// Python code to execute (mutually exclusive with --file)
    #[arg(long, conflicts_with = "file")]
    pub code: Option<String>,

    /// Path to Python file to execute (mutually exclusive with --code)
    #[arg(long, conflicts_with = "code")]
    pub file: Option<PathBuf>,

    /// PyPI package to install (can be specified multiple times)
    #[arg(long = "pip", action = clap::ArgAction::Append)]
    pub pip_packages: Vec<String>,

    /// Path to python.wasm file
    #[arg(long = "python-wasm")]
    pub python_wasm: Option<PathBuf>,

    /// Path to wheel cache directory
    #[arg(long = "wheel-cache")]
    pub wheel_cache: Option<PathBuf>,

    /// Maximum memory in MiB
    #[arg(long = "max-mem")]
    pub max_mem: Option<usize>,

    /// Maximum fuel (CPU units)
    #[arg(long = "max-fuel")]
    pub max_fuel: Option<u64>,

    /// Timeout in milliseconds
    #[arg(long = "timeout-ms")]
    pub timeout_ms: Option<u64>,

    /// Allow network access for pip operations
    #[arg(long = "allow-network-for-pip")]
    pub allow_network_for_pip: bool,

    /// Allow network access for user code
    #[arg(long = "allow-network-for-user")]
    pub allow_network_for_user: bool,

    /// Additional read-only mount (can be specified multiple times)
    #[arg(long = "extra-ro-mount", action = clap::ArgAction::Append)]
    pub extra_ro_mounts: Vec<PathBuf>,

    /// Additional read-write mount (can be specified multiple times)
    #[arg(long = "extra-rw-mount", action = clap::ArgAction::Append)]
    pub extra_rw_mounts: Vec<PathBuf>,

    /// Path to config file (overrides default location)
    #[arg(long = "config-file")]
    pub config_file: Option<PathBuf>,

    /// Output result as JSON only
    #[arg(long)]
    pub json: bool,

    /// Print effective configuration and exit
    #[arg(long = "show-config")]
    pub show_config: bool,
}

impl Cli {
    /// Apply CLI overrides to a configuration.
    pub fn apply_to_config(&self, config: &mut SandboxConfig) {
        // Override paths
        if let Some(ref path) = self.python_wasm {
            config.python_wasm_path = Some(path.clone());
        }
        if let Some(ref path) = self.wheel_cache {
            config.wheel_cache_dir = Some(path.clone());
        }

        // Override limits
        if let Some(mb) = self.max_mem {
            config.default_limits.max_memory_bytes = mb * 1024 * 1024;
        }
        if let Some(fuel) = self.max_fuel {
            config.default_limits.max_fuel = fuel;
        }
        if let Some(ms) = self.timeout_ms {
            config.default_limits.timeout = Some(Duration::from_millis(ms));
        }

        // Override network settings (flags are additive, not replacements)
        if self.allow_network_for_pip {
            config.allow_network_for_pip = true;
        }
        if self.allow_network_for_user {
            config.allow_network_for_user_code = true;
        }

        // Add extra mounts (append to config)
        for mount in &self.extra_ro_mounts {
            if !config.extra_readonly_mounts.contains(mount) {
                config.extra_readonly_mounts.push(mount.clone());
            }
        }
        for mount in &self.extra_rw_mounts {
            if !config.extra_readwrite_mounts.contains(mount) {
                config.extra_readwrite_mounts.push(mount.clone());
            }
        }
    }

    /// Get the Python code to execute.
    pub fn get_code(&self) -> Result<String, SandboxError> {
        match (&self.code, &self.file) {
            (Some(code), None) => Ok(code.clone()),
            (None, Some(file)) => {
                std::fs::read_to_string(file).map_err(|e| {
                    SandboxError::Io(std::io::Error::new(
                        e.kind(),
                        format!("Failed to read file {:?}: {}", file, e),
                    ))
                })
            }
            (None, None) => Err(SandboxError::Cli(
                "Either --code or --file must be specified".to_string(),
            )),
            (Some(_), Some(_)) => Err(SandboxError::Cli(
                "Cannot specify both --code and --file".to_string(),
            )),
        }
    }
}

/// Run the CLI application.
///
/// This is the main entry point called from main.rs.
/// Returns the exit code to use.
pub fn run() -> i32 {
    let cli = Cli::parse();

    match run_cli(cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("Error: {}", e);
            1
        }
    }
}

/// Execute the CLI with the given arguments.
fn run_cli(cli: Cli) -> Result<i32, SandboxError> {
    // Load configuration (with optional custom config file)
    let mut config = load_config_with_path(cli.config_file.as_ref())?;

    // Apply CLI overrides
    cli.apply_to_config(&mut config);

    // Handle --show-config
    if cli.show_config {
        let json = serde_json::to_string_pretty(&config)
            .map_err(|e| SandboxError::Config(format!("Failed to serialize config: {}", e)))?;
        println!("{}", json);
        return Ok(0);
    }

    // Get code to execute
    let code = cli.get_code()?;

    // Get paths
    let python_wasm_path = config.effective_python_wasm_path();
    let wheel_cache_dir = config.effective_wheel_cache_dir()?;

    // Get limits
    let limits = config.default_limits.clone();

    // Run the sandbox
    let result = run_python_in_sandbox(
        &code,
        &cli.pip_packages,
        limits,
        &python_wasm_path,
        &wheel_cache_dir,
        &config,
    )?;

    // Output result
    if cli.json {
        output_json(&result)?;
    } else {
        output_text(&result);
    }

    // Determine exit code
    Ok(determine_exit_code(&result))
}

/// Output result as JSON.
fn output_json(result: &SandboxResult) -> Result<(), SandboxError> {
    let json = serde_json::to_string_pretty(result)
        .map_err(|e| SandboxError::Config(format!("Failed to serialize result: {}", e)))?;
    println!("{}", json);
    Ok(())
}

/// Output result as human-readable text.
fn output_text(result: &SandboxResult) {
    // Print stdout to stdout
    if !result.stdout.is_empty() {
        print!("{}", result.stdout);
    }

    // Print pip errors to stderr
    for error in &result.pip_errors {
        eprintln!("Pip error: {}", error);
    }

    // Print stderr to stderr
    if !result.stderr.is_empty() {
        eprint!("{}", result.stderr);
    }

    // Print limit exceeded messages
    if result.timed_out {
        eprintln!("Execution timed out");
    }
    if result.fuel_exhausted {
        eprintln!("Fuel exhausted (CPU limit exceeded)");
    }
    if result.memory_exhausted {
        eprintln!("Memory limit exceeded");
    }
}

/// Determine the exit code based on result.
fn determine_exit_code(result: &SandboxResult) -> i32 {
    if result.limit_exceeded() {
        124 // Common convention for timeout-like failures
    } else if result.exit_code != 0 {
        result.exit_code
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cli_apply_overrides() {
        let cli = Cli {
            code: Some("print(1)".to_string()),
            file: None,
            pip_packages: vec![],
            python_wasm: Some(PathBuf::from("/custom/python.wasm")),
            wheel_cache: Some(PathBuf::from("/custom/wheels")),
            max_mem: Some(128),
            max_fuel: Some(5000),
            timeout_ms: Some(1000),
            allow_network_for_pip: true,
            allow_network_for_user: false,
            extra_ro_mounts: vec![PathBuf::from("/readonly")],
            extra_rw_mounts: vec![],
            config_file: None,
            json: false,
            show_config: false,
        };

        let mut config = SandboxConfig::default();
        cli.apply_to_config(&mut config);

        assert_eq!(
            config.python_wasm_path,
            Some(PathBuf::from("/custom/python.wasm"))
        );
        assert_eq!(
            config.wheel_cache_dir,
            Some(PathBuf::from("/custom/wheels"))
        );
        assert_eq!(config.default_limits.max_memory_bytes, 128 * 1024 * 1024);
        assert_eq!(config.default_limits.max_fuel, 5000);
        assert_eq!(
            config.default_limits.timeout,
            Some(Duration::from_millis(1000))
        );
        assert!(config.allow_network_for_pip);
        assert!(!config.allow_network_for_user_code);
        assert!(config.extra_readonly_mounts.contains(&PathBuf::from("/readonly")));
    }

    #[test]
    fn test_cli_get_code_inline() {
        let cli = Cli {
            code: Some("print('hello')".to_string()),
            file: None,
            pip_packages: vec![],
            python_wasm: None,
            wheel_cache: None,
            max_mem: None,
            max_fuel: None,
            timeout_ms: None,
            allow_network_for_pip: false,
            allow_network_for_user: false,
            extra_ro_mounts: vec![],
            extra_rw_mounts: vec![],
            config_file: None,
            json: false,
            show_config: false,
        };

        assert_eq!(cli.get_code().unwrap(), "print('hello')");
    }

    #[test]
    fn test_cli_get_code_missing() {
        let cli = Cli {
            code: None,
            file: None,
            pip_packages: vec![],
            python_wasm: None,
            wheel_cache: None,
            max_mem: None,
            max_fuel: None,
            timeout_ms: None,
            allow_network_for_pip: false,
            allow_network_for_user: false,
            extra_ro_mounts: vec![],
            extra_rw_mounts: vec![],
            config_file: None,
            json: false,
            show_config: false,
        };

        assert!(cli.get_code().is_err());
    }

    #[test]
    fn test_determine_exit_code() {
        // Success
        let result = SandboxResult {
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: false,
            fuel_exhausted: false,
            memory_exhausted: false,
            pip_errors: vec![],
        };
        assert_eq!(determine_exit_code(&result), 0);

        // Timeout
        let result = SandboxResult {
            exit_code: 1,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: true,
            fuel_exhausted: false,
            memory_exhausted: false,
            pip_errors: vec![],
        };
        assert_eq!(determine_exit_code(&result), 124);

        // Non-zero exit
        let result = SandboxResult {
            exit_code: 42,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: false,
            fuel_exhausted: false,
            memory_exhausted: false,
            pip_errors: vec![],
        };
        assert_eq!(determine_exit_code(&result), 42);
    }
}
