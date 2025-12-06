//! Configuration system for the Python sandbox.
//!
//! Configuration is loaded from multiple sources with the following precedence (highest to lowest):
//! 1. CLI flags
//! 2. Environment variables
//! 3. Config file (TOML format)
//! 4. Built-in defaults
//!
//! # Platform-specific paths
//!
//! Config file locations:
//! - Linux: `$XDG_CONFIG_HOME/sandbox-python/config.toml` or `~/.config/sandbox-python/config.toml`
//! - macOS: `~/Library/Application Support/sandbox-python/config.toml`
//! - Windows: `%APPDATA%\sandbox-python\config.toml`
//!
//! Default wheel cache locations:
//! - Linux: `$XDG_CACHE_HOME/sandbox-python/wheels` or `~/.cache/sandbox-python/wheels`
//! - macOS: `~/Library/Caches/sandbox-python/wheels`
//! - Windows: `%LOCALAPPDATA%\sandbox-python\wheels`

use crate::error::SandboxError;
use crate::types::SandboxLimits;
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::env;
use std::path::PathBuf;
use std::time::Duration;

/// Main configuration struct for the sandbox.
///
/// This struct holds all configurable options for the sandbox runtime.
/// Configuration values can come from config files, environment variables,
/// or CLI flags, with CLI flags taking highest precedence.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxConfig {
    /// Path to the python.wasm file. If None, will look for ./python.wasm
    pub python_wasm_path: Option<PathBuf>,

    /// Directory for caching pip wheels. Platform-specific default if None.
    pub wheel_cache_dir: Option<PathBuf>,

    /// Default resource limits for sandbox execution
    #[serde(default = "default_limits")]
    pub default_limits: SandboxLimits,

    /// PyPI packages to install by default for every sandbox run
    #[serde(default)]
    pub default_pypi_packages: Vec<String>,

    /// Whether to allow network access for pip operations
    #[serde(default)]
    pub allow_network_for_pip: bool,

    /// Whether to allow network access for user code
    #[serde(default)]
    pub allow_network_for_user_code: bool,

    /// Additional host paths to mount read-only inside WASI
    #[serde(default)]
    pub extra_readonly_mounts: Vec<PathBuf>,

    /// Additional host paths to mount read-write inside WASI
    #[serde(default)]
    pub extra_readwrite_mounts: Vec<PathBuf>,
}

fn default_limits() -> SandboxLimits {
    SandboxLimits::default()
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            python_wasm_path: None,
            wheel_cache_dir: None,
            default_limits: SandboxLimits::default(),
            default_pypi_packages: Vec::new(),
            allow_network_for_pip: false,
            allow_network_for_user_code: false,
            extra_readonly_mounts: Vec::new(),
            extra_readwrite_mounts: Vec::new(),
        }
    }
}

/// TOML config file structure (allows optional fields)
#[derive(Debug, Clone, Deserialize, Default)]
struct ConfigFile {
    python_wasm_path: Option<PathBuf>,
    wheel_cache_dir: Option<PathBuf>,
    max_memory_mb: Option<usize>,
    max_fuel: Option<u64>,
    timeout_ms: Option<u64>,
    default_pypi_packages: Option<Vec<String>>,
    allow_network_for_pip: Option<bool>,
    allow_network_for_user_code: Option<bool>,
    extra_readonly_mounts: Option<Vec<PathBuf>>,
    extra_readwrite_mounts: Option<Vec<PathBuf>>,
}

impl SandboxConfig {
    /// Get the platform-specific default config file path
    pub fn default_config_path() -> Option<PathBuf> {
        ProjectDirs::from("", "", "sandbox-python")
            .map(|dirs| dirs.config_dir().join("config.toml"))
    }

    /// Get the platform-specific default wheel cache directory
    pub fn default_wheel_cache_dir() -> Option<PathBuf> {
        ProjectDirs::from("", "", "sandbox-python")
            .map(|dirs| dirs.cache_dir().join("wheels"))
    }

    /// Get the effective wheel cache directory, creating it if necessary
    pub fn effective_wheel_cache_dir(&self) -> Result<PathBuf, SandboxError> {
        let cache_dir = self
            .wheel_cache_dir
            .clone()
            .or_else(Self::default_wheel_cache_dir)
            .ok_or_else(|| {
                SandboxError::Config("Could not determine wheel cache directory".to_string())
            })?;

        if !cache_dir.exists() {
            std::fs::create_dir_all(&cache_dir)?;
        }

        Ok(cache_dir)
    }

    /// Get the effective python.wasm path
    pub fn effective_python_wasm_path(&self) -> PathBuf {
        self.python_wasm_path
            .clone()
            .unwrap_or_else(|| PathBuf::from("python.wasm"))
    }
}

/// Load configuration from all sources with proper precedence.
///
/// This function:
/// 1. Starts with built-in defaults
/// 2. Loads and merges config file (if it exists)
/// 3. Applies environment variable overrides
///
/// CLI flags should be applied separately after calling this function.
pub fn load_config() -> Result<SandboxConfig, SandboxError> {
    load_config_with_path(None)
}

/// Load configuration with an optional custom config file path.
pub fn load_config_with_path(config_path: Option<&PathBuf>) -> Result<SandboxConfig, SandboxError> {
    // Start with defaults
    let mut config = SandboxConfig::default();

    // Try to load config file
    let config_file_path = config_path
        .cloned()
        .or_else(SandboxConfig::default_config_path);

    if let Some(path) = config_file_path {
        if path.exists() {
            let contents = std::fs::read_to_string(&path).map_err(|e| {
                SandboxError::ConfigFile(format!("Failed to read config file {:?}: {}", path, e))
            })?;

            let file_config: ConfigFile = toml::from_str(&contents).map_err(|e| {
                SandboxError::ConfigFile(format!("Failed to parse config file {:?}: {}", path, e))
            })?;

            // Merge file config into defaults
            merge_file_config(&mut config, file_config);
        }
    }

    // Apply environment variable overrides
    apply_env_overrides(&mut config)?;

    Ok(config)
}

/// Merge config file values into existing config
fn merge_file_config(config: &mut SandboxConfig, file: ConfigFile) {
    if file.python_wasm_path.is_some() {
        config.python_wasm_path = file.python_wasm_path;
    }
    if file.wheel_cache_dir.is_some() {
        config.wheel_cache_dir = file.wheel_cache_dir;
    }
    if let Some(mb) = file.max_memory_mb {
        config.default_limits.max_memory_bytes = mb * 1024 * 1024;
    }
    if let Some(fuel) = file.max_fuel {
        config.default_limits.max_fuel = fuel;
    }
    if let Some(ms) = file.timeout_ms {
        config.default_limits.timeout = Some(Duration::from_millis(ms));
    }
    if let Some(packages) = file.default_pypi_packages {
        config.default_pypi_packages = packages;
    }
    if let Some(allow) = file.allow_network_for_pip {
        config.allow_network_for_pip = allow;
    }
    if let Some(allow) = file.allow_network_for_user_code {
        config.allow_network_for_user_code = allow;
    }
    if let Some(mounts) = file.extra_readonly_mounts {
        config.extra_readonly_mounts = mounts;
    }
    if let Some(mounts) = file.extra_readwrite_mounts {
        config.extra_readwrite_mounts = mounts;
    }
}

/// Apply environment variable overrides to config
fn apply_env_overrides(config: &mut SandboxConfig) -> Result<(), SandboxError> {
    // SANDBOX_PYTHON_WASM_PATH
    if let Ok(path) = env::var("SANDBOX_PYTHON_WASM_PATH") {
        config.python_wasm_path = Some(PathBuf::from(path));
    }

    // SANDBOX_WHEEL_CACHE_DIR
    if let Ok(path) = env::var("SANDBOX_WHEEL_CACHE_DIR") {
        config.wheel_cache_dir = Some(PathBuf::from(path));
    }

    // SANDBOX_MAX_MEM_MB
    if let Ok(mb_str) = env::var("SANDBOX_MAX_MEM_MB") {
        let mb: usize = mb_str.parse().map_err(|_| {
            SandboxError::Config(format!("Invalid SANDBOX_MAX_MEM_MB value: {}", mb_str))
        })?;
        config.default_limits.max_memory_bytes = mb * 1024 * 1024;
    }

    // SANDBOX_MAX_FUEL
    if let Ok(fuel_str) = env::var("SANDBOX_MAX_FUEL") {
        let fuel: u64 = fuel_str.parse().map_err(|_| {
            SandboxError::Config(format!("Invalid SANDBOX_MAX_FUEL value: {}", fuel_str))
        })?;
        config.default_limits.max_fuel = fuel;
    }

    // SANDBOX_TIMEOUT_MS
    if let Ok(ms_str) = env::var("SANDBOX_TIMEOUT_MS") {
        let ms: u64 = ms_str.parse().map_err(|_| {
            SandboxError::Config(format!("Invalid SANDBOX_TIMEOUT_MS value: {}", ms_str))
        })?;
        config.default_limits.timeout = Some(Duration::from_millis(ms));
    }

    // SANDBOX_ALLOW_NETWORK_FOR_PIP
    if let Ok(val) = env::var("SANDBOX_ALLOW_NETWORK_FOR_PIP") {
        config.allow_network_for_pip = parse_bool_env(&val, "SANDBOX_ALLOW_NETWORK_FOR_PIP")?;
    }

    // SANDBOX_ALLOW_NETWORK_FOR_USER
    if let Ok(val) = env::var("SANDBOX_ALLOW_NETWORK_FOR_USER") {
        config.allow_network_for_user_code = parse_bool_env(&val, "SANDBOX_ALLOW_NETWORK_FOR_USER")?;
    }

    // SANDBOX_DEFAULT_PIP_PACKAGES (comma-separated)
    if let Ok(packages) = env::var("SANDBOX_DEFAULT_PIP_PACKAGES") {
        config.default_pypi_packages = packages
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
    }

    // SANDBOX_EXTRA_RO_MOUNTS (platform path separator)
    if let Ok(mounts) = env::var("SANDBOX_EXTRA_RO_MOUNTS") {
        config.extra_readonly_mounts = parse_path_list(&mounts);
    }

    // SANDBOX_EXTRA_RW_MOUNTS (platform path separator)
    if let Ok(mounts) = env::var("SANDBOX_EXTRA_RW_MOUNTS") {
        config.extra_readwrite_mounts = parse_path_list(&mounts);
    }

    Ok(())
}

/// Parse a boolean environment variable value
fn parse_bool_env(val: &str, var_name: &str) -> Result<bool, SandboxError> {
    match val.to_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        _ => Err(SandboxError::Config(format!(
            "Invalid boolean value for {}: {}",
            var_name, val
        ))),
    }
}

/// Parse a path list using the platform-specific separator
fn parse_path_list(paths: &str) -> Vec<PathBuf> {
    // Use ; on Windows, : on Unix
    let separator = if cfg!(windows) { ';' } else { ':' };
    paths
        .split(separator)
        .map(|s| PathBuf::from(s.trim()))
        .filter(|p| !p.as_os_str().is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config() {
        let config = SandboxConfig::default();
        assert!(config.python_wasm_path.is_none());
        assert!(!config.allow_network_for_pip);
        assert!(!config.allow_network_for_user_code);
        assert!(config.default_pypi_packages.is_empty());
    }

    #[test]
    fn test_parse_bool_env() {
        assert!(parse_bool_env("true", "TEST").unwrap());
        assert!(parse_bool_env("1", "TEST").unwrap());
        assert!(parse_bool_env("yes", "TEST").unwrap());
        assert!(!parse_bool_env("false", "TEST").unwrap());
        assert!(!parse_bool_env("0", "TEST").unwrap());
        assert!(parse_bool_env("invalid", "TEST").is_err());
    }

    #[test]
    fn test_parse_path_list() {
        #[cfg(windows)]
        {
            let paths = parse_path_list("C:\\foo;D:\\bar");
            assert_eq!(paths.len(), 2);
        }
        #[cfg(not(windows))]
        {
            let paths = parse_path_list("/foo:/bar");
            assert_eq!(paths.len(), 2);
        }
    }
}
