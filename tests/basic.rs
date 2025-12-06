//! Basic integration tests for the Python sandbox.
//!
//! These tests require a valid python.wasm file to run.
//! Set the PYTHON_WASM_PATH environment variable to the path of your python.wasm,
//! or place it in the project root directory.
//!
//! Tests are marked `#[ignore]` by default if python.wasm is not available.
//!
//! To run all tests including ignored ones:
//! ```bash
//! PYTHON_WASM_PATH=/path/to/python.wasm cargo test -- --include-ignored
//! ```

use sandbox_python::{load_config, run_python_in_sandbox, SandboxConfig, SandboxLimits};
use std::env;
use std::path::PathBuf;
use std::time::Duration;

/// Helper to get the python.wasm path, or skip the test if not available.
fn get_python_wasm_path() -> Option<PathBuf> {
    // Check environment variable first
    if let Ok(path) = env::var("PYTHON_WASM_PATH") {
        let p = PathBuf::from(path);
        if p.exists() {
            return Some(p);
        }
    }

    // Check current directory
    let local = PathBuf::from("python.wasm");
    if local.exists() {
        return Some(local);
    }

    // Check project root
    let project_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("python.wasm");
    if project_root.exists() {
        return Some(project_root);
    }

    None
}

/// Helper to create a temporary wheel cache directory.
fn create_temp_wheel_cache() -> tempfile::TempDir {
    tempfile::tempdir().expect("Failed to create temp dir")
}

// ============================================================================
// Test 1: Basic script execution
// ============================================================================

#[test]
#[ignore = "Requires python.wasm"]
fn test_basic_script() {
    let python_wasm = get_python_wasm_path().expect("python.wasm not found");
    let wheel_cache = create_temp_wheel_cache();
    let config = SandboxConfig::default();

    let limits = SandboxLimits {
        max_memory_bytes: 64 * 1024 * 1024,
        max_fuel: 10_000_000_000,
        timeout: Some(Duration::from_secs(5)),
    };

    let result = run_python_in_sandbox(
        "print(1+2)",
        &[],
        limits,
        &python_wasm,
        wheel_cache.path(),
        &config,
    )
    .expect("Sandbox execution failed");

    assert_eq!(result.exit_code, 0, "Exit code should be 0");
    assert!(
        result.stdout.contains("3"),
        "stdout should contain '3', got: {}",
        result.stdout
    );
    assert!(!result.timed_out, "Should not time out");
    assert!(!result.fuel_exhausted, "Should not exhaust fuel");
    assert!(!result.memory_exhausted, "Should not exhaust memory");
}

// ============================================================================
// Test 2: Configuration layering
// ============================================================================

#[test]
fn test_config_layering() {
    use std::io::Write;

    // Create a temp config file
    let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
    let config_path = temp_dir.path().join("config.toml");

    let config_content = r#"
python_wasm_path = "/from/config/file/python.wasm"
max_memory_mb = 128
max_fuel = 5000000000
timeout_ms = 1000
allow_network_for_pip = true
default_pypi_packages = ["six"]
"#;

    std::fs::File::create(&config_path)
        .expect("Failed to create config file")
        .write_all(config_content.as_bytes())
        .expect("Failed to write config");

    // Load config from file
    let config = sandbox_python::load_config_with_path(Some(&config_path))
        .expect("Failed to load config");

    // Verify file values were applied
    assert_eq!(
        config.python_wasm_path,
        Some(PathBuf::from("/from/config/file/python.wasm"))
    );
    assert_eq!(config.default_limits.max_memory_bytes, 128 * 1024 * 1024);
    assert_eq!(config.default_limits.max_fuel, 5_000_000_000);
    assert_eq!(
        config.default_limits.timeout,
        Some(Duration::from_millis(1000))
    );
    assert!(config.allow_network_for_pip);
    assert!(config.default_pypi_packages.contains(&"six".to_string()));

    // Test environment variable override (would need to set env var before loading)
    // This is tested implicitly through the CLI tests
}

#[test]
fn test_config_cli_override() {
    use sandbox_python::cli::Cli;

    let cli = Cli {
        code: Some("print(1)".to_string()),
        file: None,
        pip_packages: vec![],
        python_wasm: Some(PathBuf::from("/cli/override/python.wasm")),
        wheel_cache: Some(PathBuf::from("/cli/override/wheels")),
        max_mem: Some(256),
        max_fuel: Some(999),
        timeout_ms: Some(2000),
        allow_network_for_pip: true,
        allow_network_for_user: true,
        extra_ro_mounts: vec![PathBuf::from("/extra/readonly")],
        extra_rw_mounts: vec![PathBuf::from("/extra/readwrite")],
        config_file: None,
        json: false,
        show_config: false,
    };

    // Start with config that has different values
    let mut config = SandboxConfig {
        python_wasm_path: Some(PathBuf::from("/original/python.wasm")),
        wheel_cache_dir: Some(PathBuf::from("/original/wheels")),
        default_limits: SandboxLimits {
            max_memory_bytes: 64 * 1024 * 1024,
            max_fuel: 1000,
            timeout: Some(Duration::from_millis(500)),
        },
        default_pypi_packages: vec!["original-pkg".to_string()],
        allow_network_for_pip: false,
        allow_network_for_user_code: false,
        extra_readonly_mounts: vec![],
        extra_readwrite_mounts: vec![],
    };

    // Apply CLI overrides
    cli.apply_to_config(&mut config);

    // Verify CLI values override config values
    assert_eq!(
        config.python_wasm_path,
        Some(PathBuf::from("/cli/override/python.wasm"))
    );
    assert_eq!(
        config.wheel_cache_dir,
        Some(PathBuf::from("/cli/override/wheels"))
    );
    assert_eq!(config.default_limits.max_memory_bytes, 256 * 1024 * 1024);
    assert_eq!(config.default_limits.max_fuel, 999);
    assert_eq!(
        config.default_limits.timeout,
        Some(Duration::from_millis(2000))
    );
    assert!(config.allow_network_for_pip);
    assert!(config.allow_network_for_user_code);
    assert!(config
        .extra_readonly_mounts
        .contains(&PathBuf::from("/extra/readonly")));
    assert!(config
        .extra_readwrite_mounts
        .contains(&PathBuf::from("/extra/readwrite")));

    // default_pypi_packages should NOT be overridden by empty CLI packages
    assert!(config
        .default_pypi_packages
        .contains(&"original-pkg".to_string()));
}

// ============================================================================
// Test 3: Pure-python package with cache
// ============================================================================

#[test]
#[ignore = "Requires python.wasm and network access"]
fn test_pip_install_with_cache() {
    let python_wasm = get_python_wasm_path().expect("python.wasm not found");
    let wheel_cache = create_temp_wheel_cache();

    let mut config = SandboxConfig::default();
    config.allow_network_for_pip = true; // Enable network for pip

    let limits = SandboxLimits {
        max_memory_bytes: 128 * 1024 * 1024,
        max_fuel: u64::MAX / 2,
        timeout: Some(Duration::from_secs(120)),
    };

    // First run: install package (populates cache)
    // Using 'six' as it's a small, pure-Python package
    let result1 = run_python_in_sandbox(
        "import six; print(six.__version__)",
        &["six".to_string()],
        limits.clone(),
        &python_wasm,
        wheel_cache.path(),
        &config,
    )
    .expect("First sandbox run failed");

    assert!(
        result1.pip_errors.is_empty(),
        "Pip should succeed on first run: {:?}",
        result1.pip_errors
    );
    assert_eq!(result1.exit_code, 0, "Script should succeed");
    assert!(
        !result1.stdout.is_empty(),
        "Should print version: {}",
        result1.stdout
    );

    // Check that cache directory has some content
    let cache_contents: Vec<_> = std::fs::read_dir(wheel_cache.path())
        .expect("Failed to read cache dir")
        .collect();
    assert!(
        !cache_contents.is_empty(),
        "Cache should have been populated"
    );

    // Second run: should use cached wheel (can work offline)
    config.allow_network_for_pip = false; // Disable network to prove cache works

    let result2 = run_python_in_sandbox(
        "import six; print('cached:', six.__version__)",
        &["six".to_string()],
        limits,
        &python_wasm,
        wheel_cache.path(),
        &config,
    )
    .expect("Second sandbox run failed");

    // Note: This might fail if pip requires network even with cache
    // In that case, the test documents expected behavior
    assert_eq!(result2.exit_code, 0, "Cached run should succeed");
}

// ============================================================================
// Test 4: Invalid package
// ============================================================================

#[test]
#[ignore = "Requires python.wasm"]
fn test_invalid_package() {
    let python_wasm = get_python_wasm_path().expect("python.wasm not found");
    let wheel_cache = create_temp_wheel_cache();

    let mut config = SandboxConfig::default();
    config.allow_network_for_pip = true;

    let limits = SandboxLimits {
        max_memory_bytes: 128 * 1024 * 1024,
        max_fuel: u64::MAX / 2,
        timeout: Some(Duration::from_secs(60)),
    };

    // Try to install a package that doesn't exist
    let result = run_python_in_sandbox(
        "print('ok')", // Script should still run
        &["this-package-definitely-does-not-exist-xyz-12345".to_string()],
        limits,
        &python_wasm,
        wheel_cache.path(),
        &config,
    )
    .expect("Sandbox execution failed");

    // Pip should fail to install the invalid package
    assert!(
        !result.pip_errors.is_empty(),
        "Should have pip errors for invalid package"
    );

    // But the user script should still run
    assert!(
        result.stdout.contains("ok"),
        "User script should still execute: {}",
        result.stdout
    );
}

// ============================================================================
// Test 5: Infinite loop (timeout)
// ============================================================================

#[test]
#[ignore = "Requires python.wasm"]
fn test_infinite_loop_timeout() {
    let python_wasm = get_python_wasm_path().expect("python.wasm not found");
    let wheel_cache = create_temp_wheel_cache();
    let config = SandboxConfig::default();

    // Use very short timeout
    let limits = SandboxLimits {
        max_memory_bytes: 64 * 1024 * 1024,
        max_fuel: u64::MAX, // High fuel so timeout triggers first
        timeout: Some(Duration::from_millis(100)),
    };

    let result = run_python_in_sandbox(
        "while True: pass",
        &[],
        limits,
        &python_wasm,
        wheel_cache.path(),
        &config,
    )
    .expect("Sandbox execution failed");

    // Should be interrupted by timeout
    assert!(
        result.timed_out || result.fuel_exhausted,
        "Should timeout or exhaust fuel: timed_out={}, fuel_exhausted={}",
        result.timed_out,
        result.fuel_exhausted
    );
    assert_ne!(result.exit_code, 0, "Exit code should be non-zero");
}

// ============================================================================
// Test 5b: Infinite loop (fuel exhaustion)
// ============================================================================

#[test]
#[ignore = "Requires python.wasm"]
fn test_infinite_loop_fuel() {
    let python_wasm = get_python_wasm_path().expect("python.wasm not found");
    let wheel_cache = create_temp_wheel_cache();
    let config = SandboxConfig::default();

    // Use very low fuel
    let limits = SandboxLimits {
        max_memory_bytes: 64 * 1024 * 1024,
        max_fuel: 1_000_000, // Very low fuel
        timeout: None,       // No timeout, rely on fuel
    };

    let result = run_python_in_sandbox(
        "while True: pass",
        &[],
        limits,
        &python_wasm,
        wheel_cache.path(),
        &config,
    )
    .expect("Sandbox execution failed");

    // Should be interrupted by fuel exhaustion
    assert!(
        result.fuel_exhausted,
        "Should exhaust fuel: fuel_exhausted={}",
        result.fuel_exhausted
    );
    assert_ne!(result.exit_code, 0, "Exit code should be non-zero");
}

// ============================================================================
// Test 6: Memory abuse
// ============================================================================

#[test]
#[ignore = "Requires python.wasm"]
fn test_memory_abuse() {
    let python_wasm = get_python_wasm_path().expect("python.wasm not found");
    let wheel_cache = create_temp_wheel_cache();
    let config = SandboxConfig::default();

    // Use modest memory limit
    let limits = SandboxLimits {
        max_memory_bytes: 16 * 1024 * 1024, // 16 MiB
        max_fuel: u64::MAX,
        timeout: Some(Duration::from_secs(30)),
    };

    // Try to allocate a huge string (1GB)
    let result = run_python_in_sandbox(
        "a = 'X' * (10**9)",
        &[],
        limits,
        &python_wasm,
        wheel_cache.path(),
        &config,
    )
    .expect("Sandbox execution failed");

    // Should be interrupted by memory limit
    // Note: Depending on Python's memory management, this might trigger
    // a Python MemoryError instead of a WASM trap
    assert!(
        result.memory_exhausted || result.exit_code != 0,
        "Should exhaust memory or exit non-zero: memory_exhausted={}, exit_code={}",
        result.memory_exhausted,
        result.exit_code
    );
}

// ============================================================================
// Additional unit tests (don't require python.wasm)
// ============================================================================

#[test]
fn test_sandbox_limits_default() {
    let limits = SandboxLimits::default();
    assert_eq!(limits.max_memory_bytes, 64 * 1024 * 1024);
    assert_eq!(limits.max_fuel, 10_000_000_000);
    assert_eq!(limits.timeout, Some(Duration::from_millis(500)));
}

#[test]
fn test_config_default() {
    let config = SandboxConfig::default();
    assert!(config.python_wasm_path.is_none());
    assert!(config.wheel_cache_dir.is_none());
    assert!(!config.allow_network_for_pip);
    assert!(!config.allow_network_for_user_code);
    assert!(config.default_pypi_packages.is_empty());
}

#[test]
fn test_load_config_no_file() {
    // Should succeed even without a config file (uses defaults)
    let config = load_config().expect("load_config should succeed with defaults");
    assert!(!config.allow_network_for_pip);
}

#[test]
fn test_sandbox_result_methods() {
    use sandbox_python::SandboxResult;

    let success = SandboxResult {
        exit_code: 0,
        stdout: "hello".to_string(),
        stderr: String::new(),
        timed_out: false,
        fuel_exhausted: false,
        memory_exhausted: false,
        pip_errors: vec![],
    };
    assert!(success.is_success());
    assert!(!success.limit_exceeded());
    assert!(!success.has_pip_errors());

    let timed_out = SandboxResult {
        exit_code: 1,
        stdout: String::new(),
        stderr: String::new(),
        timed_out: true,
        fuel_exhausted: false,
        memory_exhausted: false,
        pip_errors: vec![],
    };
    assert!(!timed_out.is_success());
    assert!(timed_out.limit_exceeded());

    let with_pip_errors = SandboxResult {
        exit_code: 0,
        stdout: "ok".to_string(),
        stderr: String::new(),
        timed_out: false,
        fuel_exhausted: false,
        memory_exhausted: false,
        pip_errors: vec!["failed to install foo".to_string()],
    };
    assert!(with_pip_errors.is_success()); // Script succeeded
    assert!(with_pip_errors.has_pip_errors());
}

#[test]
fn test_effective_packages() {
    use sandbox_python::pip_installer::get_effective_packages;

    let mut config = SandboxConfig::default();
    config.default_pypi_packages = vec!["six".to_string(), "attrs".to_string()];

    // Explicit packages are added, duplicates removed
    let explicit = vec!["requests".to_string(), "six==1.16.0".to_string()];
    let result = get_effective_packages(&config, &explicit);

    assert_eq!(result.len(), 3);
    assert!(result.contains(&"six".to_string()));
    assert!(result.contains(&"attrs".to_string()));
    assert!(result.contains(&"requests".to_string()));
    // six==1.16.0 is treated as duplicate of six and not added
}
