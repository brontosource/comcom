//! Running a build tool.

use std::path::Path;
use std::process::Command;

use miette::bail;
use miette::Context;
use miette::IntoDiagnostic;
use miette::Result;
use output::Streams;
use output::ToolStep;

/// Runs the build tool `cmd` (named `tool` in errors) with its stdout and
/// stderr set up by `step`, so comcom's own stdout stays empty.
///
/// The caller owns `cmd` and should drop it before finishing `step`.
pub(crate) fn run_build(
  step: &ToolStep,
  cmd: &mut Command,
  tool: &str,
) -> Result<()> {
  step.attach(cmd, Streams::Both)?;
  let status = cmd.status().into_diagnostic().with_context(|| {
    format!("Failed to run {}", Path::new(cmd.get_program()).display())
  })?;
  if !status.success() {
    bail!("{tool} build failed ({})", crate::exit::describe(status));
  }
  Ok(())
}

/// The file name of `program`, to be used in a `ToolStep`; `fallback` if it
/// has none.
pub(crate) fn tool_name(program: &Path, fallback: &str) -> String {
  program
    .file_name()
    .and_then(|n| n.to_str())
    .filter(|n| !n.is_empty())
    .unwrap_or(fallback)
    .to_string()
}
