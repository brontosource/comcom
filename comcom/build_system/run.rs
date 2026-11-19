//! Running a build tool.

use std::path::Path;
use std::process::Command;
use std::process::Stdio;

use miette::bail;
use miette::Context;
use miette::IntoDiagnostic;
use miette::Result;

/// Runs the build tool `cmd` (named `tool` in errors) with its stdout sent to
/// comcom's stderr, so comcom's own stdout stays empty.
pub(crate) fn run_build(cmd: &mut Command, tool: &str) -> Result<()> {
  let status = cmd
    .stdin(Stdio::null())
    .stdout(std::io::stderr())
    .status()
    .into_diagnostic()
    .with_context(|| {
      format!("Failed to run {}", Path::new(cmd.get_program()).display())
    })?;
  if !status.success() {
    bail!("{tool} build failed ({})", crate::exit::describe(status));
  }
  Ok(())
}
