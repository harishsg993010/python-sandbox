# Sandbox Python

A cross-platform Python sandbox runtime using WebAssembly (Wasmtime) and WASI.

Execute untrusted Python code safely with configurable resource limits, isolated filesystem, and optional pip package installation.

## Features

- **Cross-platform**: Works identically on Windows, macOS, and Linux
- **Secure isolation**: Uses WASM/WASI for sandboxing with no host filesystem access
- **Resource limits**: Memory, CPU (fuel), and timeout enforcement
- **Pip support**: Install pure-Python packages inside the sandbox
- **Wheel caching**: Persistent cache directory speeds up repeated installs
- **Flexible configuration**: Config file, environment variables, and CLI flags with clear precedence

## Installation

```bash
cargo install --path .
```

Or build from source:

```bash
cargo build --release
```

## Getting python.wasm

You need a WASI-compatible Python interpreter to run the sandbox. Options include:

1. **CPython WASI builds**: Build CPython with WASI target
   ```bash
   # Example using wasienv
   wasienv install-python
   ```

2. **Pre-built binaries**: Check projects like:
   - [pyscript.net](https://pyscript.net/)
   - [pyodide](https://pyodide.org/) (partial WASI support)
   - [nicehero/aspect-ratio-helper](https://github.com/nicehero/aspect-ratio-helper)

3. **Build your own**: Follow CPython's WASM build instructions

Place the `python.wasm` file in:
- Current working directory, OR
- Path specified by `SANDBOX_PYTHON_WASM_PATH` environment variable, OR
- Path specified in config file or CLI

## Quick Start

### Run inline code

```bash
sandbox-python --code "print(1 + 2)"
```

### Run a Python file

```bash
sandbox-python --file script.py
```

### Install packages and run code

```bash
sandbox-python --code "import six; print(six.__version__)" --pip six
```

### Get JSON output

```bash
sandbox-python --code "print('hello')" --json
```

### Show effective configuration

```bash
sandbox-python --show-config
```

## CLI Reference

```
sandbox-python [OPTIONS]

Options:
  --code <CODE>              Python code to execute
  --file <FILE>              Path to Python file to execute
  --pip <PKG>                PyPI package to install (repeatable)
  --python-wasm <PATH>       Path to python.wasm file
  --wheel-cache <PATH>       Path to wheel cache directory
  --max-mem <MiB>            Maximum memory in MiB
  --max-fuel <FUEL>          Maximum fuel (CPU units)
  --timeout-ms <MS>          Timeout in milliseconds
  --allow-network-for-pip    Allow network access for pip
  --allow-network-for-user   Allow network access for user code
  --extra-ro-mount <PATH>    Additional read-only mount (repeatable)
  --extra-rw-mount <PATH>    Additional read-write mount (repeatable)
  --config-file <PATH>       Path to config file
  --json                     Output result as JSON only
  --show-config              Print effective configuration and exit
  -h, --help                 Print help
  -V, --version              Print version
```

## Configuration

Configuration is loaded from multiple sources with this precedence (highest to lowest):

1. **CLI flags**
2. **Environment variables**
3. **Config file**
4. **Built-in defaults**

### Config File Locations

| Platform | Path |
|----------|------|
| Linux | `$XDG_CONFIG_HOME/sandbox-python/config.toml` or `~/.config/sandbox-python/config.toml` |
| macOS | `~/Library/Application Support/sandbox-python/config.toml` |
| Windows | `%APPDATA%\sandbox-python\config.toml` |

### Config File Format (TOML)

```toml
# Path to python.wasm
python_wasm_path = "/path/to/python.wasm"

# Wheel cache directory
wheel_cache_dir = "/path/to/wheels"

# Resource limits
max_memory_mb = 64
max_fuel = 10000000000
timeout_ms = 500

# Network settings
allow_network_for_pip = false
allow_network_for_user_code = false

# Default packages to install
default_pypi_packages = ["six", "attrs"]

# Additional mounts
extra_readonly_mounts = ["/path/to/readonly"]
extra_readwrite_mounts = ["/path/to/readwrite"]
```

### Environment Variables

| Variable | Description |
|----------|-------------|
| `SANDBOX_PYTHON_WASM_PATH` | Path to python.wasm |
| `SANDBOX_WHEEL_CACHE_DIR` | Wheel cache directory |
| `SANDBOX_MAX_MEM_MB` | Maximum memory in MiB |
| `SANDBOX_MAX_FUEL` | Maximum fuel |
| `SANDBOX_TIMEOUT_MS` | Timeout in milliseconds |
| `SANDBOX_ALLOW_NETWORK_FOR_PIP` | `true` or `false` |
| `SANDBOX_ALLOW_NETWORK_FOR_USER` | `true` or `false` |
| `SANDBOX_DEFAULT_PIP_PACKAGES` | Comma-separated package list |
| `SANDBOX_EXTRA_RO_MOUNTS` | Path-separated mount list |
| `SANDBOX_EXTRA_RW_MOUNTS` | Path-separated mount list |

## Security Model

The sandbox provides isolation through WASI's capability-based security:

### What's Restricted

- **Filesystem**: No access to host filesystem except explicitly mounted directories
- **Network**: Disabled by default; can be enabled for pip only
- **System calls**: All syscalls go through WASI's controlled interface
- **Memory**: Hard limit enforced by Wasmtime's ResourceLimiter
- **CPU**: Fuel consumption tracking limits computation
- **Time**: Epoch-based timeout interruption

### What's Exposed

- `/sandbox/main.py` - User's Python script
- `/sandbox/site-packages/` - Installed pip packages
- `/sandbox/tmp/` - Temporary directory
- `/sandbox/cache-wheels/` - Wheel cache (mounted from host)
- Any explicitly configured extra mounts

### Limitations

- Only pure-Python packages can be installed (no native extensions/C modules)
- Package dependencies are NOT automatically resolved - you must specify all needed packages
- WASM sandbox is not equivalent to OS-level virtualization
- **Network access in user code**: The `--allow-network-for-user` flag enables network at the WASI level, but most Python WASM builds (WASI Preview 1) don't support sockets. Network support requires a wasip2-compatible Python build with socket support compiled in.

## Library API

Use as a library in your Rust project:

```rust
use sandbox_python::{run_python_in_sandbox, load_config, SandboxLimits};
use std::path::Path;
use std::time::Duration;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Load configuration
    let config = load_config()?;

    // Define limits
    let limits = SandboxLimits {
        max_memory_bytes: 64 * 1024 * 1024,
        max_fuel: 10_000_000_000,
        timeout: Some(Duration::from_millis(500)),
    };

    // Run Python code
    let result = run_python_in_sandbox(
        "print('Hello from sandbox!')",
        &["six".to_string()],
        limits,
        Path::new("python.wasm"),
        Path::new(".wheels"),
        &config,
    )?;

    println!("Exit code: {}", result.exit_code);
    println!("Output: {}", result.stdout);

    if result.timed_out {
        println!("Execution timed out!");
    }

    Ok(())
}
```

## Package Installation

Since WASI Preview 1 doesn't support network sockets, package installation uses a two-phase approach:

1. **Host-side download**: The sandbox runtime queries PyPI's JSON API and downloads pure-Python wheels to the cache directory
2. **Sandbox-side extraction**: A Python script runs inside the sandbox to extract the cached wheels to `site-packages`

This approach provides:
- **Security**: Network operations happen outside the sandbox, extraction inside
- **Caching**: Downloaded wheels persist between runs for faster installs
- **Pure Python only**: Only packages with `py3-none-any` or `py2.py3-none-any` wheels work (no native extensions)

### Wheel Caching

Downloaded wheels are cached in platform-specific directories:

| Platform | Cache Path |
|----------|-----------|
| Linux | `~/.cache/sandbox-python/wheels` |
| macOS | `~/Library/Caches/sandbox-python/wheels` |
| Windows | `%LOCALAPPDATA%\sandbox-python\wheels` |

The cache is mounted into the sandbox at `/sandbox/cache-wheels`.

## Running Tests

Unit tests (no python.wasm required):

```bash
cargo test
```

Integration tests (require python.wasm):

```bash
PYTHON_WASM_PATH=/path/to/python.wasm cargo test -- --include-ignored
```

## Project Structure

```
sandbox-python/
├── Cargo.toml
├── src/
│   ├── lib.rs           # Public API
│   ├── main.rs          # CLI entry point
│   ├── cli.rs           # CLI parsing
│   ├── config.rs        # Configuration loading
│   ├── sandbox.rs       # Core Wasmtime/WASI execution
│   ├── pip_installer.rs # Pip install helpers
│   ├── types.rs         # SandboxLimits, SandboxResult
│   └── error.rs         # SandboxError
├── tests/
│   └── basic.rs         # Integration tests
└── README.md
```

## License

MIT
