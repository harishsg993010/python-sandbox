//! Core types for the Python sandbox.

use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Resource limits for sandbox execution.
///
/// These limits are enforced by Wasmtime during execution:
/// - Memory: Via ResourceLimiter
/// - Fuel: Via fuel consumption tracking
/// - Timeout: Via epoch interruption
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxLimits {
    /// Maximum memory in bytes the WASM module can allocate.
    /// Default: 64 MiB
    pub max_memory_bytes: usize,

    /// Maximum fuel (abstract CPU units) the WASM module can consume.
    /// Each WASM instruction consumes some amount of fuel.
    /// Default: 10 billion
    pub max_fuel: u64,

    /// Maximum execution time before the sandbox is interrupted.
    /// None means no timeout (use with caution).
    /// Default: 500ms
    #[serde(
        serialize_with = "serialize_duration_opt",
        deserialize_with = "deserialize_duration_opt",
        default
    )]
    pub timeout: Option<Duration>,
}

impl Default for SandboxLimits {
    fn default() -> Self {
        Self {
            max_memory_bytes: 64 * 1024 * 1024, // 64 MiB
            max_fuel: 10_000_000_000,           // 10 billion
            timeout: Some(Duration::from_millis(500)),
        }
    }
}

/// Result of executing Python code in the sandbox.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxResult {
    /// Exit code from the Python process.
    /// 0 indicates success.
    pub exit_code: i32,

    /// Captured standard output from the Python script.
    pub stdout: String,

    /// Captured standard error from the Python script.
    pub stderr: String,

    /// Whether execution was interrupted due to timeout.
    pub timed_out: bool,

    /// Whether execution was interrupted due to fuel exhaustion.
    pub fuel_exhausted: bool,

    /// Whether execution was interrupted due to memory limit.
    pub memory_exhausted: bool,

    /// Errors encountered during pip package installation.
    /// The sandbox continues to run even if pip install fails.
    pub pip_errors: Vec<String>,
}

impl SandboxResult {
    /// Returns true if the execution was successful (exit code 0, no limit exceeded).
    pub fn is_success(&self) -> bool {
        self.exit_code == 0 && !self.timed_out && !self.fuel_exhausted && !self.memory_exhausted
    }

    /// Returns true if any resource limit was exceeded.
    pub fn limit_exceeded(&self) -> bool {
        self.timed_out || self.fuel_exhausted || self.memory_exhausted
    }

    /// Returns true if there were pip installation errors.
    pub fn has_pip_errors(&self) -> bool {
        !self.pip_errors.is_empty()
    }
}

// Custom serialization for Duration as milliseconds
fn serialize_duration_opt<S>(duration: &Option<Duration>, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    match duration {
        Some(d) => serializer.serialize_some(&d.as_millis()),
        None => serializer.serialize_none(),
    }
}

fn deserialize_duration_opt<'de, D>(deserializer: D) -> Result<Option<Duration>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt: Option<u64> = Option::deserialize(deserializer)?;
    Ok(opt.map(Duration::from_millis))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_limits() {
        let limits = SandboxLimits::default();
        assert_eq!(limits.max_memory_bytes, 64 * 1024 * 1024);
        assert_eq!(limits.max_fuel, 10_000_000_000);
        assert_eq!(limits.timeout, Some(Duration::from_millis(500)));
    }

    #[test]
    fn test_sandbox_result_success() {
        let result = SandboxResult {
            exit_code: 0,
            stdout: "output".to_string(),
            stderr: String::new(),
            timed_out: false,
            fuel_exhausted: false,
            memory_exhausted: false,
            pip_errors: vec![],
        };
        assert!(result.is_success());
        assert!(!result.limit_exceeded());
        assert!(!result.has_pip_errors());
    }

    #[test]
    fn test_sandbox_result_timeout() {
        let result = SandboxResult {
            exit_code: 1,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: true,
            fuel_exhausted: false,
            memory_exhausted: false,
            pip_errors: vec![],
        };
        assert!(!result.is_success());
        assert!(result.limit_exceeded());
    }

    #[test]
    fn test_sandbox_result_pip_errors() {
        let result = SandboxResult {
            exit_code: 0,
            stdout: "ok".to_string(),
            stderr: String::new(),
            timed_out: false,
            fuel_exhausted: false,
            memory_exhausted: false,
            pip_errors: vec!["failed to install foo".to_string()],
        };
        assert!(result.is_success()); // Script still succeeded
        assert!(result.has_pip_errors());
    }
}
