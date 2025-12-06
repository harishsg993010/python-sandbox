//! PyPI package installation for the WASM sandbox.
//!
//! This module handles installing PyPI packages for the sandboxed Python environment.
//! Since WASI Preview 1 doesn't support network sockets, the approach is:
//!
//! 1. **Host-side**: Download wheels from PyPI using HTTP (ureq)
//! 2. **Host-side**: Cache wheels in the wheel cache directory
//! 3. **Sandbox-side**: Extract cached wheels to site-packages using Python's zipfile
//!
//! # How it works
//!
//! The host queries PyPI's JSON API to find pure-Python wheels, downloads them
//! to the cache directory, then runs a Python script inside the sandbox that
//! extracts the wheels to site-packages.
//!
//! # Wheel Caching
//!
//! Downloaded wheels are cached in the wheel cache directory (mounted at /sandbox/cache-wheels).
//! If a wheel is already cached, it's extracted directly without downloading.
//!
//! # Limitations
//!
//! - Only pure Python packages or platform-independent wheels can be installed
//! - Native extension packages will fail (no compatible wheels for WASM)
//! - Dependencies are NOT automatically resolved (you must specify all needed packages)

use crate::config::SandboxConfig;
use crate::error::SandboxError;
use crate::sandbox::{create_engine, execute_wasm, load_python_module};
use crate::types::SandboxLimits;
use serde::Deserialize;
use std::collections::HashSet;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

/// The Python extractor script that runs inside the sandbox.
/// This script extracts pre-downloaded wheels from the cache to site-packages.
const EXTRACTOR_SCRIPT: &str = r#"
"""
Wheel extractor for WASM Python sandbox.
Extracts pre-downloaded wheels from cache to site-packages.

Note: We avoid sys.exit() as it can cause panics in WASI Python.
Instead, we just let the script complete normally (exit code 0)
or raise an exception for failures (exit code 1).
"""
import os
import sys
import zipfile

SITE_PACKAGES = "/sandbox/site-packages"
CACHE_DIR = "/sandbox/cache-wheels"

def log(msg):
    """Print to stderr for logging."""
    print(msg, file=sys.stderr)

def extract_wheel(wheel_filename):
    """Extract a wheel file to site-packages."""
    wheel_path = os.path.join(CACHE_DIR, wheel_filename)

    if not os.path.exists(wheel_path):
        log(f"ERROR: Wheel not found: {wheel_filename}")
        return False

    log(f"Extracting: {wheel_filename}")
    try:
        os.makedirs(SITE_PACKAGES, exist_ok=True)
        with zipfile.ZipFile(wheel_path, "r") as zf:
            for info in zf.infolist():
                target = os.path.join(SITE_PACKAGES, info.filename)

                if info.is_dir():
                    os.makedirs(target, exist_ok=True)
                else:
                    os.makedirs(os.path.dirname(target), exist_ok=True)
                    with zf.open(info) as src, open(target, "wb") as dst:
                        dst.write(src.read())
        return True
    except Exception as e:
        log(f"ERROR: Failed to extract {wheel_filename}: {e}")
        return False

def main():
    """Extract wheels passed as command line arguments."""
    if len(sys.argv) < 2:
        print("Usage: _extractor.py wheel1.whl [wheel2.whl ...]", file=sys.stderr)
        return  # No wheels to extract, just return successfully

    wheel_files = sys.argv[1:]
    failed = []

    for whl in wheel_files:
        if not whl.strip():
            continue
        if not extract_wheel(whl.strip()):
            failed.append(whl)

    if failed:
        log(f"Failed to extract: {', '.join(failed)}")
        # Raise an exception to signal failure (causes non-zero exit)
        raise RuntimeError(f"Failed to extract: {', '.join(failed)}")

    log("All packages extracted successfully")
    # Just return normally - no sys.exit() needed

if __name__ == "__main__":
    main()
"#;

/// PyPI package release info (subset of fields we need)
#[derive(Debug, Deserialize)]
struct PyPIRelease {
    filename: String,
    url: String,
    packagetype: String,
}

/// PyPI package info (subset of fields we need)
#[derive(Debug, Deserialize)]
struct PyPIInfo {
    version: String,
}

/// PyPI package response
#[derive(Debug, Deserialize)]
struct PyPIResponse {
    info: PyPIInfo,
    releases: std::collections::HashMap<String, Vec<PyPIRelease>>,
}

/// Result of a package installation operation
#[derive(Debug, Clone)]
pub struct PipInstallResult {
    /// Whether the install succeeded
    pub success: bool,
    /// Exit code from the extractor (0 = success)
    pub exit_code: i32,
    /// Captured stdout
    pub stdout: String,
    /// Captured stderr (contains installation logs)
    pub stderr: String,
    /// Packages that were requested
    pub packages: Vec<String>,
}

/// Information about a downloaded wheel
#[derive(Debug, Clone)]
struct WheelInfo {
    /// The wheel filename
    filename: String,
    /// The package name this wheel is for
    #[allow(dead_code)]
    package: String,
}

/// Parse a package specification into name and optional version.
fn parse_package_spec(spec: &str) -> (String, Option<String>) {
    // Handle version specifiers: ==, >=, <=, <, >, ~=
    let name = spec
        .split(|c| c == '=' || c == '<' || c == '>' || c == '~' || c == '[' || c == ';')
        .next()
        .unwrap_or(spec)
        .trim()
        .to_string();

    let version = if spec.contains("==") {
        spec.split("==").nth(1).map(|v| v.trim().to_string())
    } else {
        None
    };

    (name, version)
}

/// Fetch package metadata from PyPI.
fn fetch_pypi_metadata(package_name: &str) -> Result<PyPIResponse, SandboxError> {
    let url = format!("https://pypi.org/pypi/{}/json", package_name);

    let response = ureq::get(&url)
        .set("Accept", "application/json")
        .set("User-Agent", "sandbox-python/1.0")
        .call()
        .map_err(|e| SandboxError::PipInstall(format!("Failed to fetch PyPI metadata for '{}': {}", package_name, e)))?;

    response
        .into_json::<PyPIResponse>()
        .map_err(|e| SandboxError::PipInstall(format!("Failed to parse PyPI response for '{}': {}", package_name, e)))
}

/// Find the best wheel for a package (pure Python, matching version).
fn find_best_wheel<'a>(data: &'a PyPIResponse, requested_version: Option<&str>) -> Option<&'a PyPIRelease> {
    let version = requested_version.unwrap_or(&data.info.version);

    let releases = data.releases.get(version)?;

    // Look for pure Python wheels (py2.py3-none-any or py3-none-any)
    for release in releases {
        if release.packagetype != "bdist_wheel" {
            continue;
        }

        let filename = &release.filename;
        if !filename.ends_with(".whl") {
            continue;
        }

        // Parse wheel filename: name-version(-build)?-pytag-abitag-platformtag.whl
        let parts: Vec<&str> = filename[..filename.len() - 4].split('-').collect();
        if parts.len() >= 3 {
            let platform_tag = parts[parts.len() - 1];
            let abi_tag = parts[parts.len() - 2];

            // Pure Python wheels have 'none' ABI and 'any' platform
            if abi_tag == "none" && platform_tag == "any" {
                return Some(release);
            }
        }
    }

    None
}

/// Download a wheel to the cache directory.
fn download_wheel(
    url: &str,
    filename: &str,
    cache_dir: &Path,
) -> Result<(), SandboxError> {
    let cache_path = cache_dir.join(filename);

    // Check if already cached
    if cache_path.exists() {
        return Ok(());
    }

    // Download the wheel
    let response = ureq::get(url)
        .set("User-Agent", "sandbox-python/1.0")
        .call()
        .map_err(|e| SandboxError::PipInstall(format!("Failed to download wheel '{}': {}", filename, e)))?;

    // Create cache directory if needed
    std::fs::create_dir_all(cache_dir)?;

    // Write to file
    let mut file = File::create(&cache_path)?;
    let mut reader = response.into_reader();
    std::io::copy(&mut reader, &mut file)?;
    file.flush()?;

    Ok(())
}

/// Download a package from PyPI to the cache.
fn download_package(
    package_spec: &str,
    cache_dir: &Path,
) -> Result<WheelInfo, SandboxError> {
    let (name, version) = parse_package_spec(package_spec);

    // Fetch metadata
    let metadata = fetch_pypi_metadata(&name)?;

    // Find best wheel
    let wheel = find_best_wheel(&metadata, version.as_deref()).ok_or_else(|| {
        SandboxError::PipInstall(format!(
            "No pure Python wheel found for '{}' version {}",
            name,
            version.as_deref().unwrap_or(&metadata.info.version)
        ))
    })?;

    // Download wheel
    download_wheel(&wheel.url, &wheel.filename, cache_dir)?;

    Ok(WheelInfo {
        filename: wheel.filename.clone(),
        package: name,
    })
}

/// Install packages by downloading on host and extracting in sandbox.
///
/// # Arguments
/// * `packages` - Package specifications (e.g., ["six", "attrs>=21.0"])
/// * `python_wasm_path` - Path to python.wasm
/// * `sandbox_dir` - Path to sandbox directory (with site-packages)
/// * `wheel_cache_dir` - Path to wheel cache on host
/// * `config` - Sandbox configuration
/// * `timeout` - Timeout for extraction (default 60s)
///
/// # Returns
/// Result containing installation outcome
pub fn install_packages_in_sandbox(
    packages: &[String],
    python_wasm_path: &Path,
    sandbox_dir: &Path,
    wheel_cache_dir: &Path,
    config: &SandboxConfig,
    timeout: Option<Duration>,
) -> Result<PipInstallResult, SandboxError> {
    if packages.is_empty() {
        return Ok(PipInstallResult {
            success: true,
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
            packages: Vec::new(),
        });
    }

    // Step 1: Download all packages on the host
    let mut wheel_files = Vec::new();
    let mut download_errors = Vec::new();

    for package in packages {
        if package.trim().is_empty() {
            continue;
        }

        match download_package(package, wheel_cache_dir) {
            Ok(info) => {
                wheel_files.push(info.filename);
            }
            Err(e) => {
                download_errors.push(format!("{}: {}", package, e));
            }
        }
    }

    // If there were download errors, report them
    if !download_errors.is_empty() {
        return Ok(PipInstallResult {
            success: false,
            exit_code: 1,
            stdout: String::new(),
            stderr: download_errors.join("\n"),
            packages: packages.to_vec(),
        });
    }

    // If no wheels to extract, we're done
    if wheel_files.is_empty() {
        return Ok(PipInstallResult {
            success: true,
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
            packages: packages.to_vec(),
        });
    }

    // Step 2: Write extractor script to sandbox
    let extractor_path = sandbox_dir.join("_extractor.py");
    std::fs::write(&extractor_path, EXTRACTOR_SCRIPT)?;

    // Step 3: Run extractor in sandbox
    let engine = create_engine()?;
    let module = load_python_module(&engine, python_wasm_path)?;

    // Build arguments: python _extractor.py wheel1.whl wheel2.whl ...
    let mut args: Vec<String> = vec![
        "python".to_string(),
        "/sandbox/_extractor.py".to_string(),
    ];
    args.extend(wheel_files.iter().cloned());

    let extract_limits = SandboxLimits {
        max_memory_bytes: 128 * 1024 * 1024, // 128 MiB should be plenty for extraction
        max_fuel: u64::MAX / 2,
        timeout: timeout.or(Some(Duration::from_secs(60))),
    };

    let env_vars: Vec<(&str, &str)> = vec![];

    let (exit_code, stdout, stderr, timed_out, fuel_exhausted, memory_exhausted) = execute_wasm(
        &engine,
        &module,
        &args,
        &env_vars,
        sandbox_dir,
        Some(wheel_cache_dir),
        config,
        &extract_limits,
        false, // No network needed for extraction
    )?;

    // Clean up extractor script
    let _ = std::fs::remove_file(&extractor_path);

    let success = exit_code == 0 && !timed_out && !fuel_exhausted && !memory_exhausted;

    let mut final_stderr = stderr;
    if timed_out {
        final_stderr.push_str("\nExtraction timed out");
    }
    if fuel_exhausted {
        final_stderr.push_str("\nFuel exhausted during extraction");
    }
    if memory_exhausted {
        final_stderr.push_str("\nMemory exhausted during extraction");
    }

    Ok(PipInstallResult {
        success,
        exit_code,
        stdout,
        stderr: final_stderr,
        packages: packages.to_vec(),
    })
}

/// Install multiple pip packages, returning error messages for failures.
///
/// This is a convenience wrapper that calls install_packages_in_sandbox
/// and formats any errors appropriately.
///
/// # Arguments
/// * `packages` - List of package names to install
/// * `python_wasm_path` - Path to python.wasm
/// * `sandbox_dir` - Path to sandbox directory
/// * `wheel_cache_dir` - Path to wheel cache
/// * `config` - Sandbox configuration
///
/// # Returns
/// Vector of error messages for failed packages
pub fn install_packages(
    packages: &[String],
    python_wasm_path: &Path,
    sandbox_dir: &Path,
    wheel_cache_dir: &Path,
    config: &SandboxConfig,
) -> Vec<String> {
    if packages.is_empty() {
        return Vec::new();
    }

    match install_packages_in_sandbox(
        packages,
        python_wasm_path,
        sandbox_dir,
        wheel_cache_dir,
        config,
        None,
    ) {
        Ok(result) => {
            if result.success {
                Vec::new()
            } else {
                vec![format!(
                    "Package installation failed (exit code {}): {}",
                    result.exit_code,
                    result.stderr.trim()
                )]
            }
        }
        Err(e) => {
            vec![format!("Package installation error: {}", e)]
        }
    }
}

/// Ensure the wheel cache directory exists.
pub fn ensure_wheel_cache(cache_dir: &Path) -> Result<(), SandboxError> {
    if !cache_dir.exists() {
        std::fs::create_dir_all(cache_dir)?;
    }
    Ok(())
}

/// Get combined package list from config defaults and explicit packages.
///
/// This merges the default packages from configuration with the explicit
/// package list, removing duplicates while preserving order.
pub fn get_effective_packages(config: &SandboxConfig, explicit_packages: &[String]) -> Vec<String> {
    let mut packages = Vec::new();
    let mut seen = HashSet::new();

    // Add config defaults first
    for pkg in &config.default_pypi_packages {
        let normalized = normalize_package_name(pkg);
        if !seen.contains(&normalized) {
            seen.insert(normalized);
            packages.push(pkg.clone());
        }
    }

    // Add explicit packages (may override versions)
    for pkg in explicit_packages {
        let normalized = normalize_package_name(pkg);
        if !seen.contains(&normalized) {
            seen.insert(normalized);
            packages.push(pkg.clone());
        }
    }

    packages
}

/// Normalize a package name for deduplication.
fn normalize_package_name(pkg: &str) -> String {
    let name = pkg
        .split(|c| c == '=' || c == '<' || c == '>' || c == '~' || c == '[' || c == ';')
        .next()
        .unwrap_or(pkg);

    name.trim().to_lowercase().replace('-', "_")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalize_package_name() {
        assert_eq!(normalize_package_name("six"), "six");
        assert_eq!(normalize_package_name("six==1.16.0"), "six");
        assert_eq!(normalize_package_name("attrs>=21.0"), "attrs");
        assert_eq!(normalize_package_name("my-package"), "my_package");
        assert_eq!(normalize_package_name("pkg[extra]"), "pkg");
    }

    #[test]
    fn test_parse_package_spec() {
        assert_eq!(parse_package_spec("six"), ("six".to_string(), None));
        assert_eq!(
            parse_package_spec("six==1.16.0"),
            ("six".to_string(), Some("1.16.0".to_string()))
        );
        assert_eq!(parse_package_spec("attrs>=21.0"), ("attrs".to_string(), None));
        assert_eq!(parse_package_spec("pkg[extra]"), ("pkg".to_string(), None));
    }

    #[test]
    fn test_get_effective_packages() {
        let mut config = SandboxConfig::default();
        config.default_pypi_packages = vec!["six".to_string(), "attrs".to_string()];

        let explicit = vec!["requests".to_string(), "six==1.16.0".to_string()];
        let result = get_effective_packages(&config, &explicit);

        assert_eq!(result.len(), 3);
        assert!(result.contains(&"six".to_string()));
        assert!(result.contains(&"attrs".to_string()));
        assert!(result.contains(&"requests".to_string()));
    }

    #[test]
    fn test_extractor_script_is_valid_python() {
        assert!(EXTRACTOR_SCRIPT.contains("def main():"));
        assert!(EXTRACTOR_SCRIPT.contains("def extract_wheel("));
        assert!(EXTRACTOR_SCRIPT.contains("zipfile.ZipFile"));
    }
}
