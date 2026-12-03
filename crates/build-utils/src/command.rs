//! Running an external program and capturing its output.

use std::error::Error;
use std::path::Path;
use std::process::Command;

/// Runs `program args...` in `cwd` and returns its stdout with surrounding whitespace
/// trimmed. A non-zero exit is an error that names the command line and its stderr.
pub(crate) fn run(program: &str, args: &[&str], cwd: &Path) -> Result<String, Box<dyn Error>> {
    let output = Command::new(program).args(args).current_dir(cwd).output()?;

    if !output.status.success() {
        let command_line = [program]
            .iter()
            .chain(args)
            .copied()
            .collect::<Vec<_>>()
            .join(" ");
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = stderr.trim();
        let mut message = format!("`{command_line}` failed with {}", output.status);
        if !stderr.is_empty() {
            message.push_str(&format!(" (stderr: {stderr})"));
        }
        return Err(message.into());
    }

    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

#[cfg(test)]
mod tests;
