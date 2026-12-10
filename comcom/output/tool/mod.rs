use std::path::Path;
use std::process::Command;
use std::process::Stdio;

use miette::Report;

use crate::progress::Renderer;
use crate::progress::Step;

mod capture;
mod frame;
mod lines;

use capture::Capture;

/// Which of a tool's output streams the step sets up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Streams {
  /// stdout and stderr, interleaved in the order written.
  Both,
  /// stderr only; the caller sets up stdout itself (e.g. to capture it).
  StderrOnly,
}

/// A step that runs build tools. Call `done`, `fail`, or `finish`. Dropping it
/// without doing so marks the step failed.
pub struct ToolStep {
  /// If present, captures output from the build tool for both logging and
  /// terminal display.
  capture: Option<Capture>,
  step: Step,
}

impl ToolStep {
  /// Starts a step showing `message` for running `tool`. Where its output is
  /// captured, it is logged to a new `comcom-<tool>-XXXXXX.log` in the system
  /// temp dir.
  pub fn start(message: impl Into<String>, tool: &str) -> miette::Result<Self> {
    let renderer = &**crate::progress::global();
    Self::start_with(renderer, &std::env::temp_dir(), message, tool)
  }

  fn start_with(
    renderer: &dyn Renderer,
    dir: &Path,
    message: impl Into<String>,
    tool: &str,
  ) -> miette::Result<Self> {
    let message = message.into();
    if renderer.captures_tool_output() {
      let (step, capture) = Capture::start(renderer, dir, message, tool)?;
      return Ok(ToolStep { capture: Some(capture), step });
    }
    Ok(ToolStep {
      capture: None,
      step: Step::start(renderer, message, None),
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
    match &self.capture {
      Some(capture) => capture.attach(cmd, streams)?,
      None => {
        cmd.stderr(Stdio::inherit());
        if streams == Streams::Both {
          cmd.stdout(std::io::stderr());
        }
      }
    }
    Ok(())
  }

  /// Ends the step as done.
  pub fn done(self) {
    if let Some(capture) = self.capture {
      capture.done();
    }
    self.step.done();
  }

  /// Ends the step as failed and returns `error`.
  pub fn fail(self, error: Report) -> Report {
    let error = match self.capture {
      Some(capture) => capture.fail(error),
      None => error,
    };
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

/// Starts a tool step on `renderer` with any log in `dir`.
#[cfg(test)]
pub(crate) fn start_in(
  renderer: &dyn Renderer,
  dir: &Path,
  message: impl Into<String>,
  tool: &str,
) -> miette::Result<ToolStep> {
  ToolStep::start_with(renderer, dir, message, tool)
}

#[cfg(test)]
mod tests {
  use miette::miette;

  use super::*;
  use crate::progress::quiet::QuietRenderer;

  fn quiet() -> QuietRenderer {
    QuietRenderer::new(Box::new(std::io::sink()))
  }

  fn sh(script: &str) -> Command {
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg(script);
    cmd
  }

  #[test]
  fn pass_through_creates_no_log() {
    let dir = tempfile::tempdir().unwrap();
    let step = start_in(&quiet(), dir.path(), "Building", "make").unwrap();
    assert!(step.capture.is_none());
    step.done();
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
  }

  #[test]
  fn pass_through_sends_stdout_to_stderr_and_leaves_stderr() {
    let dir = tempfile::tempdir().unwrap();
    let step = start_in(&quiet(), dir.path(), "Building", "make").unwrap();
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
    let dir = tempfile::tempdir().unwrap();
    let step = start_in(&quiet(), dir.path(), "Querying", "bazel").unwrap();
    let mut cmd = sh("echo data; echo note >&2");
    step.attach(&mut cmd, Streams::StderrOnly).unwrap();
    let out = cmd.output().unwrap();
    assert_eq!(out.stdout, b"data\n");
    assert_eq!(out.stderr, b"");
    step.done();
  }

  #[test]
  fn pass_through_failure_is_the_error_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let step = start_in(&quiet(), dir.path(), "Building", "make").unwrap();
    let r = step.fail(miette!("Make build failed (Exit 2)"));
    assert_eq!(
      format!("{r:?}"),
      format!("{:?}", miette!("Make build failed (Exit 2)"))
    );
    let step = start_in(&quiet(), dir.path(), "Building", "make").unwrap();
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
