use std::io::Write;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::Weak;
use std::time::Instant;

use super::format_duration;
use super::lock;
use super::BuildSummary;
use super::Live;
use super::Renderer;

/// Writes the display as lines to `out`.
pub(crate) struct PlainRenderer {
  out: Mutex<Box<dyn Write + Send>>,
  /// This renderer, for the steps it starts to refer back to.
  this: Weak<PlainRenderer>,
}

impl PlainRenderer {
  /// A renderer writing to `out`.
  pub(crate) fn new(out: Box<dyn Write + Send>) -> Arc<PlainRenderer> {
    Arc::new_cyclic(|this| PlainRenderer {
      out: Mutex::new(out),
      this: this.clone(),
    })
  }

  fn line(&self, text: &str) {
    let mut out = lock(&self.out);
    let _ = writeln!(out, "{text}");
  }

  /// Returns the live state of a step just started.
  fn start(&self, count: Option<Count>) -> Box<dyn Live> {
    Box::new(PlainLive {
      plain: self.this.upgrade().expect("a renderer outlives its calls"),
      start: Instant::now(),
      count,
    })
  }
}

impl Renderer for PlainRenderer {
  fn summary(&self, summary: &BuildSummary) {
    self.line(&format!("comcom {} · {}", summary.tool, summary.subject));
  }

  fn success(&self, message: &str) {
    self.line("");
    self.line(&format!("✔ {message}"));
  }

  fn warn(&self, message: &str) {
    self.line(&format!("⚠ {message}"));
  }

  fn advise(&self, message: &str) {
    self.line(&format!("ℹ {message}"));
  }

  fn step(&self, message: &str) -> Box<dyn Live> {
    self.line(&format!("{message}..."));
    self.start(None)
  }

  fn counted(&self, message: &str, len: u64) -> Box<dyn Live> {
    self.line(&format!("{message} ({len})..."));
    let count = Count {
      message: message.to_string(),
      len,
      pos: AtomicU64::new(0),
      last_decile: AtomicU64::new(0),
    };
    self.start(Some(count))
  }
}

/// A counter's progress, reported every tenth of the way.
struct Count {
  message: String,
  len: u64,
  pos: AtomicU64,
  /// The last tenth (0 to 10) of `len` reported.
  last_decile: AtomicU64,
}

/// A running step or counter.
struct PlainLive {
  plain: Arc<PlainRenderer>,
  start: Instant,
  /// The progress of a counter; `None` for a step.
  count: Option<Count>,
}

impl Live for PlainLive {
  /// A step's message is only printed when it ends, which `Step` passes to
  /// `finish`.
  fn set_message(&self, _message: &str) {}

  fn inc(&self, n: u64) {
    let Some(count) = &self.count else {
      return;
    };
    let pos = count.pos.fetch_add(n, Ordering::SeqCst) + n;
    if count.len == 0 {
      return;
    }
    // Compare and print under the writer lock so lines come out in order and
    // each tenth is reported once.
    let mut out = lock(&self.plain.out);
    let decile = pos.min(count.len) * 10 / count.len;
    if decile > count.last_decile.load(Ordering::SeqCst) {
      count.last_decile.store(decile, Ordering::SeqCst);
      let _ = writeln!(
        out,
        "{}: {}% ({}/{})",
        count.message,
        decile * 10,
        pos.min(count.len),
        count.len
      );
    }
  }

  fn finish(&self, ok: bool, message: &str) {
    let mark = if ok { "✓" } else { "✗" };
    let elapsed = format_duration(self.start.elapsed());
    self.plain.line(&format!("{mark} {message}  {elapsed}"));
  }
}

#[cfg(test)]
mod tests {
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
    fn lines(&self) -> Vec<String> {
      self.text().lines().map(String::from).collect()
    }
  }

  fn plain() -> (Arc<PlainRenderer>, Buf) {
    let buf = Buf::default();
    let p = PlainRenderer::new(Box::new(buf.clone()));
    (p, buf)
  }

  fn step(p: &PlainRenderer, message: &str) -> Step {
    Step::start(p, message.to_string())
  }

  fn counted(p: &PlainRenderer, message: &str, len: u64) -> Counter {
    Counter::start(p, message.to_string(), len)
  }

  fn summary(p: &PlainRenderer) {
    p.summary(&BuildSummary {
      tool: "bazel",
      subject: "//...".to_string(),
    });
  }

  #[test]
  fn plain_step_prints_start_and_done() {
    let (p, buf) = plain();
    step(&p, "Querying").done();
    let lines = buf.lines();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0], "Querying...");
    assert!(lines[1].starts_with("✓ Querying  "), "{}", lines[1]);
    assert!(lines[1].ends_with('s'), "{}", lines[1]);
  }

  #[test]
  fn plain_step_done_with_replaces_text() {
    let (p, buf) = plain();
    step(&p, "Scanning").done_with("Scanned: 3 of 9");
    assert!(buf.lines()[1].starts_with("✓ Scanned: 3 of 9  "));
  }

  #[test]
  fn plain_set_message_changes_done_text() {
    let (p, buf) = plain();
    let s = step(&p, "Scanning");
    s.set_message("Scanning more");
    s.done();
    assert!(buf.lines()[1].starts_with("✓ Scanning more  "));
  }

  #[test]
  fn plain_step_dropped_is_failed() {
    let (p, buf) = plain();
    drop(step(&p, "Querying"));
    assert!(buf.lines()[1].starts_with("✗ Querying  "), "{:?}", buf.lines());
  }

  #[test]
  fn plain_finish_err_marks_failed_and_passes_error_through() {
    let (p, buf) = plain();
    let r: miette::Result<()> =
      step(&p, "Querying").finish(Err(miette!("boom")));
    assert_eq!(r.unwrap_err().to_string(), "boom");
    assert!(buf.lines()[1].starts_with("✗ Querying  "));
    let r = step(&p, "Again").finish(Ok(7));
    assert_eq!(r.unwrap(), 7);
    assert!(buf.lines()[3].starts_with("✓ Again  "));
  }

  #[test]
  fn plain_counted_prints_each_ten_percent() {
    let (p, buf) = plain();
    let c = counted(&p, "Scanning", 20);
    for _ in 0..20 {
      c.inc(1);
    }
    c.done_with("Scanned");
    let lines = buf.lines();
    assert_eq!(lines.len(), 12, "{lines:?}");
    assert_eq!(lines[0], "Scanning (20)...");
    for i in 1..=10 {
      assert_eq!(lines[i], format!("Scanning: {}% ({}/20)", i * 10, i * 2));
    }
    assert!(lines[11].starts_with("✓ Scanned  "), "{}", lines[11]);
  }

  #[test]
  fn plain_counted_with_zero_len_prints_no_percentages() {
    let (p, buf) = plain();
    let c = counted(&p, "Scanning", 0);
    c.inc(1);
    c.done_with("Scanned");
    let lines = buf.lines();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0], "Scanning (0)...");
  }

  #[test]
  fn plain_warn_advise_success_summary() {
    let (p, buf) = plain();
    summary(&p);
    p.warn("w");
    p.advise("a");
    p.success("Wrote 3");
    assert_eq!(
      buf.lines(),
      ["comcom bazel · //...", "⚠ w", "ℹ a", "", "✔ Wrote 3"]
    );
  }

  #[test]
  fn plain_output_has_no_ansi_escapes() {
    let (p, buf) = plain();
    summary(&p);
    step(&p, "Querying").done();
    let c = counted(&p, "Scanning", 10);
    c.inc(10);
    c.done_with("Scanned");
    drop(step(&p, "Failing"));
    p.warn("w");
    p.advise("a");
    p.success("Wrote 3");
    assert!(!buf.text().contains('\x1b'), "{:?}", buf.text());
  }

  #[test]
  fn counter_inc_from_threads() {
    let (p, buf) = plain();
    let c = counted(&p, "Scanning", 100);
    std::thread::scope(|s| {
      for _ in 0..4 {
        s.spawn(|| {
          for _ in 0..25 {
            c.inc(1);
          }
        });
      }
    });
    c.done_with("Scanned");
    let done = buf
      .lines()
      .iter()
      .filter(|l| l.as_str() == "Scanning: 100% (100/100)")
      .count();
    assert_eq!(done, 1, "{:?}", buf.lines());
  }
}
