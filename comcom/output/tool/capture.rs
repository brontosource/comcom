//! Capturing a build tool's output: one pipe for stdout and stderr, read by a
//! thread into a temp log file, a ring of the last lines, and the step's box.

use std::fmt;
use std::fs::File;
use std::io::Read;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;
use std::sync::mpsc;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use miette::Diagnostic;
use miette::IntoDiagnostic;
use miette::Report;
use miette::WrapErr;
use tempfile::NamedTempFile;

use super::frame::render_box;
use super::lines::LineBuffer;
use super::Streams;
use crate::progress::lock;
use crate::progress::OutputBox;
use crate::progress::Renderer;
use crate::progress::Step;

/// How long `done`/`fail` wait for the tool's output to finish arriving.
const DRAIN_GRACE: Duration = Duration::from_millis(200);
/// How many of the last lines a failure report carries.
const TAIL_LINES: usize = 50;
/// How many of the last lines the live box shows.
const BOX_LINES: usize = 10;

/// A tool step's captured output.
pub(super) struct Capture {
  tool: String,
  log: Option<NamedTempFile>,
  log_path: PathBuf,
  writer: Option<std::io::PipeWriter>,
  eof: mpsc::Receiver<()>,
  lines: Arc<Mutex<LineBuffer>>,
  view: Arc<Mutex<Option<Box<dyn OutputBox>>>>,
}

impl Capture {
  /// Starts a step on `renderer` showing `message`, with `tool`'s output
  /// going to a new `comcom-<tool>-XXXXXX.log` in `dir`.
  pub(super) fn start(
    renderer: &dyn Renderer,
    dir: &Path,
    message: String,
    tool: &str,
  ) -> miette::Result<(Step, Capture)> {
    let log = tempfile::Builder::new()
      .prefix(&format!("comcom-{tool}-"))
      .suffix(".log")
      .tempfile_in(dir)
      .into_diagnostic()
      .wrap_err_with(|| {
        format!("cannot create a log file in {}", dir.display())
      })?;
    let log_path = log.path().to_path_buf();
    let log_file = log
      .as_file()
      .try_clone()
      .into_diagnostic()
      .wrap_err_with(|| format!("cannot open {}", log_path.display()))?;
    let (reader, writer) = std::io::pipe()
      .into_diagnostic()
      .wrap_err("cannot create a pipe for build tool output")?;

    let start = format!("{message}... (log: {})", log_path.display());
    let step = Step::start(renderer, message, Some(&start));
    let view = Arc::new(Mutex::new(step.add_box()));
    let lines = Arc::new(Mutex::new(LineBuffer::new(TAIL_LINES)));
    let reading = Reading {
      log: log_file,
      lines: lines.clone(),
      view: view.clone(),
      tool: tool.to_string(),
      log_path: log_path.clone(),
    };
    reading.draw(&[]);
    let (tx, eof) = mpsc::channel();
    std::thread::Builder::new()
      .name(format!("comcom-{tool}-output"))
      .spawn(move || {
        reading.run(reader);
        let _ = tx.send(());
      })
      .into_diagnostic()
      .wrap_err("cannot start a thread for build tool output")?;
    let capture = Capture {
      tool: tool.to_string(),
      log: Some(log),
      log_path,
      writer: Some(writer),
      eof,
      lines,
      view,
    };
    Ok((step, capture))
  }

  /// Sends `cmd`'s stderr, and its stdout for `Streams::Both`, to the log.
  pub(super) fn attach(
    &self,
    cmd: &mut Command,
    streams: Streams,
  ) -> miette::Result<()> {
    let clone = || -> miette::Result<Stdio> {
      let w = self
        .writer
        .as_ref()
        .expect("the pipe is open until the step ends");
      Ok(Stdio::from(
        w.try_clone()
          .into_diagnostic()
          .wrap_err("cannot share the pipe for build tool output")?,
      ))
    };
    cmd.stderr(clone()?);
    if streams == Streams::Both {
      cmd.stdout(clone()?);
    }
    Ok(())
  }

  /// Ends the capture of a completed step, deleting the log.
  pub(super) fn done(mut self) {
    self.close();
    drop(self.log.take());
  }

  /// Ends the capture of a step that failed, keeps the log, and returns
  /// `error` with the tail of the tool's output and the log's path attached.
  pub(super) fn fail(mut self, error: Report) -> Report {
    self.close();
    // `keep` only fails if the file was already removed; the path is still
    // the best thing to show.
    if let Some(log) = self.log.take() {
      let _ = log.keep();
    }
    let tail = lock(&self.lines).last(TAIL_LINES);
    let mut help = String::new();
    if !tail.is_empty() {
      help += &format!("last {TAIL_LINES} lines of {} output:\n", self.tool);
      for line in &tail {
        help += &format!("│ {line}\n");
      }
    }
    help += &format!("Full output: {}", self.log_path.display());
    Report::new(ToolFailure { error, help })
  }

  /// Closes comcom's end of the pipe, lets the reader drain what the tool
  /// wrote, and removes the box. A background process may still hold the
  /// pipe open, so the reader is given only a short grace period and is
  /// otherwise left running, detached.
  fn close(&mut self) {
    if self.writer.take().is_some() {
      let _ = self.eof.recv_timeout(DRAIN_GRACE);
    }
    if let Some(view) = lock(&self.view).take() {
      view.clear();
    }
  }
}

impl Drop for Capture {
  /// A step ending without `done` or `fail` is a failure.
  fn drop(&mut self) {
    self.close();
    if let Some(log) = self.log.take() {
      let _ = log.keep();
    }
  }
}

struct Reading {
  log: File,
  lines: Arc<Mutex<LineBuffer>>,
  view: Arc<Mutex<Option<Box<dyn OutputBox>>>>,
  tool: String,
  log_path: PathBuf,
}

impl Reading {
  /// Copies `reader` to the log and to the line buffer until EOF.
  fn run(mut self, mut reader: std::io::PipeReader) {
    let mut buf = [0u8; 8192];
    loop {
      let n = match reader.read(&mut buf) {
        Ok(0) => return,
        Ok(n) => n,
        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
        Err(_) => return,
      };
      // If the log can't be written proceed anyway. We still write to `lines`.
      let _ = self.log.write_all(&buf[..n]);
      let shown = {
        let mut lines = lock(&self.lines);
        lines.push(&buf[..n]);
        lines.last(BOX_LINES)
      };
      self.draw(&shown);
    }
  }

  /// Sets the box, if there is one, to show `lines`.
  fn draw(&self, lines: &[String]) {
    let view = lock(&self.view);
    let Some(view) = view.as_ref() else {
      return;
    };
    view.show(&render_box(&self.tool, &self.log_path, lines, view.width()));
  }
}

/// A tool failure: the original error, with the tool's last lines and where
/// its full log is added to its help. The tail is part of the help, not a
/// related diagnostic, so it renders without a severity heading.
#[derive(Debug)]
struct ToolFailure {
  error: Report,
  help: String,
}

impl fmt::Display for ToolFailure {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    fmt::Display::fmt(&*self.error, f)
  }
}

impl std::error::Error for ToolFailure {
  fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
    self.error.source()
  }
}

impl Diagnostic for ToolFailure {
  fn code<'a>(&'a self) -> Option<Box<dyn fmt::Display + 'a>> {
    self.error.code()
  }

  fn severity(&self) -> Option<miette::Severity> {
    self.error.severity()
  }

  fn help<'a>(&'a self) -> Option<Box<dyn fmt::Display + 'a>> {
    match self.error.help() {
      Some(h) => Some(Box::new(format!("{h}\n{}", self.help))),
      None => Some(Box::new(&self.help)),
    }
  }

  fn url<'a>(&'a self) -> Option<Box<dyn fmt::Display + 'a>> {
    self.error.url()
  }

  fn source_code(&self) -> Option<&dyn miette::SourceCode> {
    self.error.source_code()
  }

  fn labels(
    &self,
  ) -> Option<Box<dyn Iterator<Item = miette::LabeledSpan> + '_>> {
    self.error.labels()
  }

  fn related<'a>(
    &'a self,
  ) -> Option<Box<dyn Iterator<Item = &'a dyn Diagnostic> + 'a>> {
    self.error.related()
  }

  fn diagnostic_source(&self) -> Option<&dyn Diagnostic> {
    self.error.diagnostic_source()
  }
}

#[cfg(test)]
mod tests {
  use std::io::Write;
  use std::path::Path;
  use std::process::Command;
  use std::sync::Arc;
  use std::sync::Mutex;
  use std::time::Duration;
  use std::time::Instant;

  use miette::miette;

  use super::super::start_in;
  use super::super::ToolStep;
  use super::*;
  use crate::progress::plain::PlainRenderer;
  use crate::progress::terminal::Terminal;

  impl ToolStep {
    fn log_path(&self) -> &Path {
      &self.capture.as_ref().expect("a captured step").log_path
    }
  }

  #[derive(Clone, Default)]
  struct Buf(Arc<Mutex<Vec<u8>>>);

  impl Write for Buf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
      self.0.lock().unwrap().extend_from_slice(b);
      Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
      Ok(())
    }
  }

  impl Buf {
    fn lines(&self) -> Vec<String> {
      String::from_utf8(self.0.lock().unwrap().clone())
        .unwrap()
        .lines()
        .map(String::from)
        .collect()
    }
  }

  fn plain() -> (Arc<PlainRenderer>, Buf) {
    let buf = Buf::default();
    let d =
      PlainRenderer::new(Box::new(buf.clone()), Duration::from_secs(3600));
    (d, buf)
  }

  fn sh(script: &str) -> Command {
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg(script);
    cmd
  }

  /// Runs `script` under `step` with both streams captured.
  fn run(step: &ToolStep, script: &str) -> std::process::ExitStatus {
    let mut cmd = sh(script);
    step.attach(&mut cmd, Streams::Both).unwrap();
    let status = cmd.status().unwrap();
    drop(cmd);
    status
  }

  fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap()
  }

  #[test]
  fn captures_both_streams_in_order() {
    let (d, _) = plain();
    let dir = tempfile::tempdir().unwrap();
    let step = start_in(&*d, dir.path(), "Building", "make").unwrap();
    run(&step, "echo out; echo err >&2; echo out2");
    let path = step.log_path().to_path_buf();
    let r = step.fail(miette!("x"));
    drop(r);
    assert_eq!(read(&path), "out\nerr\nout2\n");
  }

  #[test]
  fn done_deletes_log() {
    let (d, buf) = plain();
    let dir = tempfile::tempdir().unwrap();
    let step = start_in(&*d, dir.path(), "Building", "make").unwrap();
    run(&step, "echo hi");
    let path = step.log_path().to_path_buf();
    assert!(path.exists());
    step.done();
    assert!(!path.exists());
    assert!(buf.lines()[1].starts_with("✓ Building  "), "{:?}", buf.lines());
  }

  #[test]
  fn fail_keeps_log_and_carries_tail() {
    let (d, buf) = plain();
    let dir = tempfile::tempdir().unwrap();
    let step = start_in(&*d, dir.path(), "Building", "make").unwrap();
    let status =
      run(&step, "for i in $(seq 1 60); do echo line $i; done; exit 2");
    assert_eq!(status.code(), Some(2));
    let path = step.log_path().to_path_buf();
    let r = step.fail(miette!("Make build failed (Exit 2)"));
    let s = format!("{r:?}");
    assert!(s.contains("Make build failed (Exit 2)"), "{s}");
    assert!(s.contains("last 50 lines of make output:"), "{s}");
    assert!(s.contains("│ line 60"), "{s}");
    assert!(!s.contains("Advice"), "{s}");
    assert!(!s.contains("☞"), "{s}");
    // The tail comes before the path to the full output.
    let tail = s.find("last 50 lines").unwrap();
    assert!(tail < s.find("Full output:").unwrap(), "{s}");
    assert_eq!(r.to_string(), "Make build failed (Exit 2)");
    assert!(s.contains("line 11"), "{s}");
    assert!(!s.contains("line 10\n"), "{s}");
    assert!(!s.contains("line 10 "), "{s}");
    // Without comcom's hook, miette wraps long words (like the path) at 80
    // columns.
    let squashed: String = s.split_whitespace().collect();
    assert!(squashed.contains(&path.display().to_string()), "{s}");
    assert!(path.exists());
    assert!(buf.lines()[1].starts_with("✗ Building  "), "{:?}", buf.lines());
    std::fs::remove_file(&path).unwrap();
  }

  #[test]
  fn fail_with_fewer_lines_than_50() {
    let (d, _) = plain();
    let dir = tempfile::tempdir().unwrap();
    let step = start_in(&*d, dir.path(), "Building", "make").unwrap();
    run(&step, "echo alpha; echo beta; printf gamma");
    let r = step.fail(miette!("failed"));
    let s = format!("{r:?}");
    assert!(s.contains("last 50 lines of make output"), "{s}");
    assert!(!s.contains("Advice"), "{s}");
    for w in ["alpha", "beta", "gamma"] {
      assert!(s.contains(w), "{s}");
    }
  }

  #[test]
  fn fail_without_output_has_help_only() {
    let (d, _) = plain();
    let dir = tempfile::tempdir().unwrap();
    let step = start_in(&*d, dir.path(), "Building", "make").unwrap();
    run(&step, "true");
    let r = step.fail(miette!("failed"));
    let s = format!("{r:?}");
    assert!(s.contains("failed"), "{s}");
    assert!(!s.contains("last 50 lines"), "{s}");
    assert!(s.contains("Full output:"), "{s}");
  }

  #[test]
  fn stderr_only_leaves_stdout_to_caller() {
    let (d, _) = plain();
    let dir = tempfile::tempdir().unwrap();
    let step = start_in(&*d, dir.path(), "Querying", "bazel").unwrap();
    let mut cmd = sh("echo data; echo note >&2");
    step.attach(&mut cmd, Streams::StderrOnly).unwrap();
    let out = cmd.output().unwrap();
    drop(cmd);
    assert_eq!(out.stdout, b"data\n");
    let path = step.log_path().to_path_buf();
    drop(step.fail(miette!("x")));
    assert_eq!(read(&path), "note\n");
  }

  #[test]
  fn several_runs_share_one_log() {
    let (d, _) = plain();
    let dir = tempfile::tempdir().unwrap();
    let step = start_in(&*d, dir.path(), "Building", "bazel").unwrap();
    run(&step, "echo first");
    run(&step, "echo second");
    let path = step.log_path().to_path_buf();
    drop(step.fail(miette!("x")));
    assert_eq!(read(&path), "first\nsecond\n");
  }

  #[test]
  fn background_holder_does_not_block() {
    let (d, _) = plain();
    let dir = tempfile::tempdir().unwrap();
    let step = start_in(&*d, dir.path(), "Building", "make").unwrap();
    // The background sleep inherits the pipe and holds it open.
    run(&step, "sleep 30 & echo hi");
    let path = step.log_path().to_path_buf();
    let t = Instant::now();
    let r = step.fail(miette!("x"));
    assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
    assert!(read(&path).contains("hi"));
    assert!(format!("{r:?}").contains("hi"));
  }

  #[test]
  fn background_holder_does_not_block_done() {
    let (d, _) = plain();
    let dir = tempfile::tempdir().unwrap();
    let step = start_in(&*d, dir.path(), "Building", "make").unwrap();
    run(&step, "sleep 30 & echo hi");
    let t = Instant::now();
    step.done();
    assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
  }

  #[test]
  fn unwritable_dir_errors_clearly() {
    let (d, _) = plain();
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing");
    let Err(e) = start_in(&*d, &missing, "Building", "make") else {
      panic!("expected an error");
    };
    let s = format!("{e}");
    assert!(s.contains(&missing.display().to_string()), "{s}");
  }

  #[test]
  fn plain_start_line_names_the_log() {
    let (d, buf) = plain();
    let dir = tempfile::tempdir().unwrap();
    let step = start_in(&*d, dir.path(), "Building", "make").unwrap();
    let name = step.log_path().file_name().unwrap().to_str().unwrap();
    assert!(name.starts_with("comcom-make-"), "{name}");
    assert!(name.ends_with(".log"), "{name}");
    assert_eq!(
      buf.lines()[0],
      format!("Building... (log: {})", step.log_path().display())
    );
    step.done();
  }

  #[test]
  fn dropped_tool_step_keeps_log() {
    let (d, buf) = plain();
    let dir = tempfile::tempdir().unwrap();
    let step = start_in(&*d, dir.path(), "Building", "make").unwrap();
    run(&step, "echo kept");
    let path = step.log_path().to_path_buf();
    drop(step);
    assert_eq!(read(&path), "kept\n");
    assert!(buf.lines()[1].starts_with("✗ Building  "), "{:?}", buf.lines());
  }

  #[test]
  fn fancy_hidden_tool_step_does_not_panic() {
    let d = Arc::new(Terminal::hidden());
    let dir = tempfile::tempdir().unwrap();
    let step = start_in(&*d, dir.path(), "Building", "make").unwrap();
    run(&step, "for i in $(seq 1 30); do echo line $i; done");
    step.done();
    let step = start_in(&*d, dir.path(), "Building", "make").unwrap();
    run(&step, "echo oops");
    let s = format!("{:?}", step.fail(miette!("failed")));
    assert!(s.contains("oops"), "{s}");
  }
}
