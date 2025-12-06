//! Sandbox Python CLI entry point.
//!
//! This is a minimal main function that delegates to the CLI module.
//!
//! # Usage
//!
//! ```bash
//! # Run inline code
//! sandbox-python --code "print(1+2)"
//!
//! # Run a Python file
//! sandbox-python --file script.py
//!
//! # Install packages and run code
//! sandbox-python --code "import six; print(six.__version__)" --pip six
//!
//! # Show effective configuration
//! sandbox-python --show-config
//!
//! # Get JSON output
//! sandbox-python --code "print('hello')" --json
//! ```

use std::process::ExitCode;

fn main() -> ExitCode {
    let exit_code = sandbox_python::cli::run();
    ExitCode::from(exit_code as u8)
}
