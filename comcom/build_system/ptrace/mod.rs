//! Runs a build under `ptrace` and records the compilations. Linux only: on
//! macOS, System Integrity Protection makes this approach infeasible.

#[cfg(any(target_os = "linux", test))]
pub(crate) mod analyze;
#[cfg(target_os = "linux")]
mod pid;
#[cfg(target_os = "linux")]
pub(crate) mod trace;

/// Runs `cmd` to completion under `ptrace`, as a step showing `message` with
/// its output set up by the step, and returns the compilations it ran, along
/// with warnings about any that may be missing. Errors name it `tool_name`.
#[cfg(target_os = "linux")]
pub(crate) fn snapshot(
  cmd: std::process::Command,
  tool_name: &str,
  message: &str,
) -> miette::Result<(db::Db, crate::warnings::Warnings)> {
  let program = std::path::PathBuf::from(cmd.get_program());
  let step = output::ToolStep::start(
    message,
    &crate::run::tool_name(&program, "build"),
  )?;
  let traced = trace_into(&step, cmd).and_then(|traced| {
    if !traced.status.success() {
      miette::bail!(
        "{tool_name} failed ({})",
        crate::exit::describe(traced.status)
      );
    }
    Ok(traced)
  });
  let traced = step.finish(traced)?;

  let mut warnings = traced.problems;
  for argv in &traced.still_running {
    warnings.push(format!(
      "`{}` was still running when the build finished, so anything it \
       compiles later is not recorded",
      argv.join(" ")
    ));
  }
  let step = output::step(format!(
    "Analyzing {} programs",
    output::with_commas(traced.execs.len())
  ));
  let analysis = analyze::analyze(&traced.execs);
  warnings.extend(analysis.warnings);
  let db = step.finish(db::Db::normalize(analysis.entries))?;
  Ok((db, warnings))
}

/// Runs `cmd` under `ptrace` with its stdout and stderr set up by `step`.
/// `cmd` is dropped on return, before `step` ends, as `ToolStep::attach`
/// asks.
#[cfg(target_os = "linux")]
fn trace_into(
  step: &output::ToolStep,
  mut cmd: std::process::Command,
) -> miette::Result<trace::Traced> {
  step.attach(&mut cmd, output::Streams::Both)?;
  trace::run(cmd)
}
