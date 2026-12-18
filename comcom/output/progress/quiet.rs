use std::io::Write;
use std::sync::Mutex;

use miette::miette;
use miette::Severity;

use super::lock;
use super::BuildSummary;
use super::Live;
use super::Renderer;

/// Writes only messages, each as a miette report, to `out`.
pub(crate) struct QuietRenderer {
  out: Mutex<Box<dyn Write + Send>>,
}

impl QuietRenderer {
  pub(crate) fn new(out: Box<dyn Write + Send>) -> QuietRenderer {
    QuietRenderer { out: Mutex::new(out) }
  }

  /// Writes `message` as a miette report of the given `severity`, as
  /// `eprintln!("{:?}", miette!(...))` would.
  fn report(&self, severity: Severity, message: &str) {
    let mut out = lock(&self.out);
    let _ = writeln!(out, "{:?}", miette!(severity = severity, "{message}"));
  }
}

impl Renderer for QuietRenderer {
  fn summary(&self, _summary: &BuildSummary) {}

  /// The final line is advice.
  fn success(&self, message: &str) {
    self.report(Severity::Advice, message);
  }

  fn warn(&self, message: &str) {
    self.report(Severity::Warning, message);
  }

  fn advise(&self, message: &str) {
    self.report(Severity::Advice, message);
  }

  fn step(&self, _message: &str, _start_line: Option<&str>) -> Box<dyn Live> {
    Box::new(NullLive)
  }

  fn counted(&self, _message: &str, _len: u64) -> Box<dyn Live> {
    Box::new(NullLive)
  }

  fn captures_tool_output(&self) -> bool {
    false
  }
}

/// A step or counter that shows nothing.
struct NullLive;

impl Live for NullLive {
  fn set_message(&self, _message: &str) {}

  fn inc(&self, _n: u64) {}

  fn finish(&self, _ok: bool, _message: &str) {}
}

#[cfg(test)]
mod tests {
  use std::sync::Arc;

  use miette::miette;

  use super::*;
  use crate::progress::Counter;
  use crate::progress::Step;

  #[derive(Clone, Default)]
  struct Buf(Arc<Mutex<Vec<u8>>>);

  impl Write for Buf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
      lock(&self.0).extend_from_slice(b);
      Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
      Ok(())
    }
  }

  impl Buf {
    fn text(&self) -> String {
      String::from_utf8(lock(&self.0).clone()).unwrap()
    }
  }

  fn quiet() -> (QuietRenderer, Buf) {
    let buf = Buf::default();
    (QuietRenderer::new(Box::new(buf.clone())), buf)
  }

  /// What `eprintln!("{:?}", miette!(severity = severity, "{message}"))`
  /// printed for warnings and advice before steps were shown.
  fn report(severity: Severity, message: &str) -> String {
    format!("{:?}\n", miette!(severity = severity, "{message}"))
  }

  #[test]
  fn warn_and_advise_are_miette_reports() {
    let (n, buf) = quiet();
    n.warn("w");
    n.advise("a");
    assert_eq!(
      buf.text(),
      report(Severity::Warning, "w") + &report(Severity::Advice, "a")
    );
  }

  #[test]
  fn success_is_advice() {
    let (n, buf) = quiet();
    n.success("Wrote 3 entries to compile_commands.json");
    assert_eq!(
      buf.text(),
      report(Severity::Advice, "Wrote 3 entries to compile_commands.json")
    );
  }

  #[test]
  fn summary_steps_and_counters_print_nothing() {
    let (n, buf) = quiet();
    n.summary(&BuildSummary {
      tool: "bazel",
      subject: "//...".to_string(),
    });
    let s = Step::start(&n, "Querying".to_string(), None);
    s.set_message("Querying more");
    s.done();
    Step::start(&n, "Again".to_string(), None).done_with("Done again");
    drop(Step::start(&n, "Failing".to_string(), None));
    let r: miette::Result<()> =
      Step::start(&n, "Finishing".to_string(), None).finish(Err(miette!("x")));
    assert!(r.is_err());
    let s = Step::start(&n, "Boxed".to_string(), None);
    assert!(s.add_box().is_none());
    s.done();
    let c = Counter::start(&n, "Scanning".to_string(), 4);
    c.inc(4);
    c.done_with("Scanned");
    drop(Counter::start(&n, "Dropped".to_string(), 4));
    assert_eq!(buf.text(), "");
  }

  #[test]
  fn does_not_capture_tool_output() {
    let (n, _) = quiet();
    assert!(!n.captures_tool_output());
  }
}
