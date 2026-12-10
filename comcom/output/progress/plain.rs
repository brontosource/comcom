use std::io::Write;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::Once;
use std::sync::Weak;
use std::time::Duration;
use std::time::Instant;

use super::format_duration;
use super::lock;
use super::BuildSummary;
use super::Live;
use super::Renderer;

/// A running step that the heartbeat reports on.
struct Beat {
  id: u64,
  message: String,
  started: Instant,
  last_beat: Instant,
}

struct Heartbeat {
  interval: Duration,
  running: Mutex<Vec<Beat>>,
  next_id: AtomicU64,
  thread: Once,
}

/// Writes the display as lines to `out`.
pub(crate) struct PlainRenderer {
  out: Mutex<Box<dyn Write + Send>>,
  /// This renderer, for the steps it starts and its heartbeat thread to refer
  /// back to.
  this: Weak<PlainRenderer>,
  heartbeat: Heartbeat,
}

impl PlainRenderer {
  /// A renderer writing to `out` that reports on each step every `heartbeat`
  /// while it runs.
  pub(crate) fn new(
    out: Box<dyn Write + Send>,
    heartbeat: Duration,
  ) -> Arc<PlainRenderer> {
    Arc::new_cyclic(|this| PlainRenderer {
      out: Mutex::new(out),
      heartbeat: Heartbeat {
        interval: heartbeat,
        running: Mutex::new(Vec::new()),
        next_id: AtomicU64::new(0),
        thread: Once::new(),
      },
      this: this.clone(),
    })
  }

  fn line(&self, text: &str) {
    let mut out = lock(&self.out);
    let _ = writeln!(out, "{text}");
  }

  /// Starts reporting on a running step, starting the heartbeat thread on
  /// first use, and returns the step's live state.
  fn start(&self, message: &str, count: Option<Count>) -> Box<dyn Live> {
    let heartbeat = &self.heartbeat;
    let id = heartbeat.next_id.fetch_add(1, Ordering::Relaxed);
    let now = Instant::now();
    lock(&heartbeat.running).push(Beat {
      id,
      message: message.to_string(),
      started: now,
      last_beat: now,
    });
    heartbeat.thread.call_once(|| {
      let weak = self.this.clone();
      let interval = heartbeat.interval;
      // If the thread can't be spawned, there are simply no heartbeats.
      let _ = std::thread::Builder::new()
        .name("comcom-heartbeat".into())
        .spawn(move || PlainRenderer::heartbeat_loop(weak, interval / 4));
    });
    Box::new(PlainLive {
      plain: self.this.upgrade().expect("a renderer outlives its calls"),
      beat_id: id,
      start: now,
      count,
    })
  }

  /// Stops reporting on `id`. Once this returns, no further heartbeat for it
  /// is printed.
  fn unregister(&self, id: u64) {
    lock(&self.heartbeat.running).retain(|b| b.id != id);
  }

  fn set_beat_message(&self, id: u64, message: &str) {
    if let Some(b) = lock(&self.heartbeat.running)
      .iter_mut()
      .find(|b| b.id == id)
    {
      b.message = message.to_string();
    }
  }

  fn heartbeat_loop(plain: Weak<PlainRenderer>, period: Duration) {
    loop {
      std::thread::sleep(period);
      // Holding only a weak reference lets an abandoned renderer shut the
      // thread down.
      let Some(plain) = plain.upgrade() else {
        return;
      };
      plain.beat();
    }
  }

  /// Prints a "still running" line for each step that has gone a full
  /// interval without printing one. The registry lock is held while printing,
  /// so `unregister` orders every heartbeat before the step's final line.
  fn beat(&self) {
    let mut running = lock(&self.heartbeat.running);
    for b in running.iter_mut() {
      if b.last_beat.elapsed() >= self.heartbeat.interval {
        b.last_beat = Instant::now();
        self.line(&format!(
          "{}... still running ({})",
          b.message,
          format_duration(b.started.elapsed())
        ));
      }
    }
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

  fn step(&self, message: &str, start_line: Option<&str>) -> Box<dyn Live> {
    match start_line {
      Some(start) => self.line(start),
      None => self.line(&format!("{message}...")),
    }
    self.start(message, None)
  }

  fn counted(&self, message: &str, len: u64) -> Box<dyn Live> {
    self.line(&format!("{message} ({len})..."));
    let count = Count {
      message: message.to_string(),
      len,
      pos: AtomicU64::new(0),
      last_decile: AtomicU64::new(0),
    };
    self.start(message, Some(count))
  }

  fn captures_tool_output(&self) -> bool {
    true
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
  beat_id: u64,
  start: Instant,
  /// The progress of a counter; `None` for a step.
  count: Option<Count>,
}

impl Live for PlainLive {
  fn set_message(&self, message: &str) {
    self.plain.set_beat_message(self.beat_id, message);
  }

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
    self.plain.unregister(self.beat_id);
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
    plain_with_heartbeat(3_600_000)
  }

  fn plain_with_heartbeat(heartbeat_ms: u64) -> (Arc<PlainRenderer>, Buf) {
    let buf = Buf::default();
    let p = PlainRenderer::new(
      Box::new(buf.clone()),
      Duration::from_millis(heartbeat_ms),
    );
    (p, buf)
  }

  fn step(p: &PlainRenderer, message: &str) -> Step {
    Step::start(p, message.to_string(), None)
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
  fn plain_step_with_start_line() {
    let (p, buf) = plain();
    Step::start(&*p, "Building".to_string(), Some("Building... (log: x)"))
      .done();
    let lines = buf.lines();
    assert_eq!(lines[0], "Building... (log: x)");
    assert!(lines[1].starts_with("✓ Building  "), "{}", lines[1]);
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
  fn plain_has_no_output_box() {
    let (p, _) = plain();
    let s = step(&p, "Querying");
    assert!(s.add_box().is_none());
    s.done();
  }

  /// Waits until `buf` has at least `n` lines starting with `prefix`, failing
  /// after a deadline generous enough for a loaded machine.
  fn wait_for_lines(buf: &Buf, prefix: &str, n: usize) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while buf.lines().iter().filter(|l| l.starts_with(prefix)).count() < n {
      assert!(Instant::now() < deadline, "{:?}", buf.lines());
      std::thread::sleep(Duration::from_millis(10));
    }
  }

  #[test]
  fn plain_heartbeat_for_long_step() {
    let (p, buf) = plain_with_heartbeat(50);
    let s = step(&p, "Building");
    wait_for_lines(&buf, "Building... still running (", 2);
    s.done();
    let lines = buf.lines();
    let beats: Vec<usize> = lines
      .iter()
      .enumerate()
      .filter(|(_, l)| l.starts_with("Building... still running ("))
      .map(|(i, _)| i)
      .collect();
    assert!(beats.len() >= 2, "{lines:?}");
    let done = lines
      .iter()
      .position(|l| l.starts_with("✓ Building"))
      .unwrap();
    assert!(beats.iter().all(|&i| i < done), "{lines:?}");
  }

  #[test]
  fn plain_heartbeat_uses_the_current_message() {
    let (p, buf) = plain_with_heartbeat(50);
    let s = step(&p, "Building");
    s.set_message("Linking");
    wait_for_lines(&buf, "Linking... still running (", 1);
    s.done();
    let lines = buf.lines();
    assert!(
      lines
        .iter()
        .any(|l| l.starts_with("Linking... still running (")),
      "{lines:?}"
    );
    assert!(
      !lines
        .iter()
        .any(|l| l.starts_with("Building... still running (")),
      "{lines:?}"
    );
  }

  #[test]
  fn plain_heartbeat_for_long_counter() {
    let (p, buf) = plain_with_heartbeat(50);
    let c = counted(&p, "Scanning", 10);
    wait_for_lines(&buf, "Scanning... still running (", 1);
    c.done_with("Scanned");
    let lines = buf.lines();
    let beat = lines
      .iter()
      .position(|l| l.starts_with("Scanning... still running ("))
      .unwrap();
    let done = lines
      .iter()
      .position(|l| l.starts_with("✓ Scanned"))
      .unwrap();
    assert!(beat < done, "{lines:?}");
  }

  #[test]
  fn plain_no_heartbeat_for_quick_step() {
    let (p, buf) = plain_with_heartbeat(200);
    let s = step(&p, "Building");
    std::thread::sleep(Duration::from_millis(10));
    s.done();
    std::thread::sleep(Duration::from_millis(60));
    assert!(!buf.text().contains("still running"), "{:?}", buf.lines());
  }

  #[test]
  fn plain_no_heartbeat_after_done() {
    let (p, buf) = plain_with_heartbeat(50);
    step(&p, "Building").done();
    std::thread::sleep(Duration::from_millis(150));
    let lines = buf.lines();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[1].starts_with("✓ Building"), "{lines:?}");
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
