use std::process::Command;
use std::process::Stdio;

use miette::Report;

use crate::progress::Renderer;
use crate::progress::Step;

/// Which of a tool's output streams the step sets up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Streams {
  /// stdout and stderr, interleaved in the order written.
  Both,
  /// stderr only; the caller sets up stdout itself (e.g. to capture it).
  StderrOnly,
}

/// A step that runs build tools, with their output going to comcom's stderr.
/// Call `done`, `fail`, or `finish`; dropping it without doing so marks the
/// step failed.
pub struct ToolStep {
  step: Step,
}

impl ToolStep {
  /// Starts a step showing `message` for running `tool`.
  pub fn start(message: impl Into<String>, tool: &str) -> miette::Result<Self> {
    let renderer = &**crate::progress::global();
    Self::start_with(renderer, message, tool)
  }

  fn start_with(
    renderer: &dyn Renderer,
    message: impl Into<String>,
    _tool: &str,
  ) -> miette::Result<Self> {
    Ok(ToolStep {
      step: Step::start(renderer, message.into()),
    })
  }

  /// Sets up `cmd`'s output, and makes its stdin null. stderr is inherited,
  /// and for `Streams::Both` stdout goes to comcom's stderr, so that comcom's
  /// own stdout stays empty.
  ///
  /// Drop `cmd` before `done`/`fail`, so that the step ends after the tool's
  /// output does.
  pub fn attach(
    &self,
    cmd: &mut Command,
    streams: Streams,
  ) -> miette::Result<()> {
    cmd.stdin(Stdio::null());
    cmd.stderr(Stdio::inherit());
    if streams == Streams::Both {
      cmd.stdout(std::io::stderr());
    }
    Ok(())
  }

  /// Ends the step as done.
  pub fn done(self) {
    self.step.done();
  }

  /// Ends the step as failed and returns `error`.
  pub fn fail(self, error: Report) -> Report {
    // Dropping the step marks it failed.
    drop(self.step);
    error
  }

  /// Ends the step as done if `r` is `Ok` and as failed otherwise.
  pub fn finish<T>(self, r: miette::Result<T>) -> miette::Result<T> {
    match r {
      Ok(v) => {
        self.done();
        Ok(v)
      }
      Err(e) => Err(self.fail(e)),
    }
  }
}

#[cfg(test)]
mod tests {
  use miette::miette;

  use super::*;
  use crate::progress::quiet::QuietRenderer;

  fn quiet() -> QuietRenderer {
    QuietRenderer::new(Box::new(std::io::sink()))
  }

  fn start(message: &str, tool: &str) -> ToolStep {
    ToolStep::start_with(&quiet(), message, tool).unwrap()
  }

  fn sh(script: &str) -> Command {
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg(script);
    cmd
  }

  #[test]
  fn pass_through_sends_stdout_to_stderr_and_leaves_stderr() {
    let step = start("Building", "make");
    // `output` pipes only the streams not already set. stdout is set to
    // comcom's stderr and stderr is inherited, so neither is captured. stdin
    // is null, so `read` fails.
    let mut cmd = sh("read line && exit 2; echo out; echo err >&2");
    step.attach(&mut cmd, Streams::Both).unwrap();
    let out = cmd.output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(out.stdout, b"");
    assert_eq!(out.stderr, b"");
    step.done();
  }

  #[test]
  fn pass_through_stderr_only_leaves_stdout_to_the_caller() {
    let step = start("Querying", "bazel");
    let mut cmd = sh("echo data; echo note >&2");
    step.attach(&mut cmd, Streams::StderrOnly).unwrap();
    let out = cmd.output().unwrap();
    assert_eq!(out.stdout, b"data\n");
    assert_eq!(out.stderr, b"");
    step.done();
  }

  #[test]
  fn pass_through_failure_is_the_error_unchanged() {
    let step = start("Building", "make");
    let r = step.fail(miette!("Make build failed (Exit 2)"));
    assert_eq!(
      format!("{r:?}"),
      format!("{:?}", miette!("Make build failed (Exit 2)"))
    );
    let step = start("Building", "make");
    let r: miette::Result<()> = step.finish(Err(miette!(help = "h", "e")));
    assert_eq!(
      format!("{:?}", r.unwrap_err()),
      format!("{:?}", miette!(help = "h", "e"))
    );
  }

  #[test]
  fn tool_step_is_send() {
    fn is_send<T: Send>() {}
    is_send::<ToolStep>();
  }
}
