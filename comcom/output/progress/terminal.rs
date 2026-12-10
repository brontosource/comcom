//! The display on a terminal: live spinners and bars drawn with indicatif,
//! and permanent lines printed above them, in color.

use std::time::Duration;
use std::time::Instant;

use console::Style;
use console::Term;
use indicatif::MultiProgress;
use indicatif::ProgressBar;
use indicatif::ProgressStyle;

use super::format_duration;
use super::BuildSummary;
use super::Live;
use super::OutputBox;
use super::Renderer;

const SPINNER: &[&str] =
  &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏", "✓"];

/// A running step: cyan braille spinner, bold message, dim elapsed time.
fn spinner_style() -> ProgressStyle {
  ProgressStyle::with_template("  {spinner:.cyan} {msg:.bold}  {elapsed:.dim}")
    .unwrap()
    .tick_strings(SPINNER)
}

/// A running step with a known length: the spinner style plus a bar, counts,
/// percentage, and ETA.
fn counted_style() -> ProgressStyle {
  ProgressStyle::with_template(
    "  {spinner:.cyan} {msg:.bold}  {bar:32.green/238} {pos:>5}/{len} \
     {percent:>3}%  {elapsed:.dim} · {eta:.dim} left",
  )
  .unwrap()
  .progress_chars("━╸━")
  .tick_strings(SPINNER)
}

/// The box of tool output under a step: the message is the whole box.
fn box_style() -> ProgressStyle {
  ProgressStyle::with_template("{msg}").unwrap()
}

// Styles are for stderr, which is the only stream the display draws to.

fn summary_tool() -> Style {
  Style::new().for_stderr().bold().magenta()
}

fn dim() -> Style {
  Style::new().for_stderr().dim()
}

fn done_mark() -> Style {
  Style::new().for_stderr().green()
}

fn failed_mark() -> Style {
  Style::new().for_stderr().red()
}

fn warn_mark() -> Style {
  Style::new().for_stderr().bold().yellow()
}

fn warn_text() -> Style {
  Style::new().for_stderr().yellow()
}

fn success_mark() -> Style {
  Style::new().for_stderr().green().bold()
}

/// Columns of a spinner line that are not its message: the indent, spinner,
/// and spaces around it, the elapsed time, and a spare column.
const SPINNER_LINE_EXTRA: usize = 16;

/// `message` cut with "…" to fit on a spinner line of the terminal, so the
/// live line never wraps (a wrapped line is redrawn on every tick).
fn fit_spinner_line(message: &str) -> String {
  let width = Term::stderr().size().1 as usize;
  fit(message, width.saturating_sub(SPINNER_LINE_EXTRA))
}

/// `message` cut with "…" to at most `width` columns.
fn fit(message: &str, width: usize) -> String {
  console::truncate_str(message, width, "…").into_owned()
}

/// Draws to stderr: live bars at the bottom, permanent lines above them.
pub(crate) struct Terminal {
  multi: MultiProgress,
}

impl Terminal {
  pub(crate) fn new() -> Terminal {
    Terminal { multi: MultiProgress::new() }
  }

  /// A terminal display that draws nowhere, to exercise its code paths.
  #[cfg(test)]
  pub(crate) fn hidden() -> Terminal {
    let target = indicatif::ProgressDrawTarget::hidden();
    Terminal {
      multi: MultiProgress::with_draw_target(target),
    }
  }

  fn line(&self, text: &str) {
    let _ = self.multi.println(text);
  }

  /// Adds `bar` with `style` and `message` and starts it ticking.
  fn live(
    &self,
    bar: ProgressBar,
    style: ProgressStyle,
    message: String,
  ) -> Box<dyn Live> {
    let bar = self.multi.add(bar);
    bar.set_style(style);
    bar.set_message(message);
    bar.enable_steady_tick(Duration::from_millis(80));
    Box::new(TerminalLive {
      multi: self.multi.clone(),
      bar,
      start: Instant::now(),
    })
  }
}

impl Renderer for Terminal {
  fn summary(&self, summary: &BuildSummary) {
    self.line(&format!(
      "{} {}",
      summary_tool().apply_to("comcom"),
      dim().apply_to(format!("{} · {}", summary.tool, summary.subject)),
    ));
  }

  fn success(&self, message: &str) {
    self.line("");
    self.line(&format!("  {} {message}", success_mark().apply_to("✔")));
  }

  fn warn(&self, message: &str) {
    self.line(&format!(
      "  {} {}",
      warn_mark().apply_to("⚠"),
      warn_text().apply_to(message)
    ));
  }

  fn advise(&self, message: &str) {
    self.line(&format!(
      "  {} {}",
      dim().apply_to("ℹ"),
      dim().apply_to(message)
    ));
  }

  /// The spinner line is the start of the step, so `start_line` is unused.
  fn step(&self, message: &str, _start_line: Option<&str>) -> Box<dyn Live> {
    self.live(
      ProgressBar::new_spinner(),
      spinner_style(),
      fit_spinner_line(message),
    )
  }

  fn counted(&self, message: &str, len: u64) -> Box<dyn Live> {
    self.live(ProgressBar::new(len), counted_style(), message.to_string())
  }

  fn captures_tool_output(&self) -> bool {
    true
  }
}

/// A step's or counter's live bar.
struct TerminalLive {
  multi: MultiProgress,
  bar: ProgressBar,
  start: Instant,
}

impl Live for TerminalLive {
  fn set_message(&self, message: &str) {
    self.bar.set_message(fit_spinner_line(message));
  }

  fn inc(&self, n: u64) {
    self.bar.inc(n);
  }

  fn finish(&self, ok: bool, message: &str) {
    self.bar.finish_and_clear();
    let mark = if ok {
      done_mark().apply_to("✓")
    } else {
      failed_mark().apply_to("✗")
    };
    let elapsed = format_duration(self.start.elapsed());
    let _ = self
      .multi
      .println(format!("  {mark} {message}  {}", dim().apply_to(elapsed)));
  }

  fn add_box(&self) -> Option<Box<dyn OutputBox>> {
    let bar = ProgressBar::new_spinner().with_style(box_style());
    Some(Box::new(TerminalBox {
      bar: self.multi.insert_after(&self.bar, bar),
    }))
  }
}

/// The box of tool output, a bar whose message is the box's rows.
struct TerminalBox {
  bar: ProgressBar,
}

impl OutputBox for TerminalBox {
  fn width(&self) -> usize {
    // Leave room for the indent, and a spare column: a row of exactly the
    // terminal's width can wrap.
    (Term::stderr().size().1 as usize).saturating_sub(3)
  }

  /// Sets the rows, indented and dimmed. indicatif rate-limits the actual
  /// drawing.
  fn show(&self, rows: &[String]) {
    let dim = dim();
    let rows: Vec<String> = rows
      .iter()
      .map(|r| format!("  {}", dim.apply_to(r)))
      .collect();
    self.bar.set_message(rows.join("\n"));
  }

  fn clear(self: Box<Self>) {
    self.bar.finish_and_clear();
  }
}

#[cfg(test)]
mod tests {
  use miette::miette;

  use super::*;
  use crate::progress::Counter;
  use crate::progress::Step;

  #[test]
  fn fit_truncates_long_messages_only() {
    assert_eq!(fit("Building", 20), "Building");
    assert_eq!(fit("Running and tracing make -B", 12), "Running and…");
    assert_eq!(console::measure_text_width(&fit(&"x".repeat(200), 40)), 40);
  }

  #[test]
  fn hidden_steps_do_not_panic() {
    let t = Terminal::hidden();
    let step = |m: &str| Step::start(&t, m.to_string(), None);
    t.summary(&BuildSummary {
      tool: "bazel",
      subject: "//...".to_string(),
    });
    let s = step("Querying");
    s.set_message("Querying more");
    s.done();
    step("Again").done_with("Done again");
    drop(step("Failing"));
    let r: miette::Result<()> = step("Finishing").finish(Err(miette!("x")));
    assert!(r.is_err());
    let s = step("Boxed");
    let below = s.add_box().expect("a box under the step");
    below.show(&["row".to_string()]);
    below.clear();
    s.done();
    let c = Counter::start(&t, "Scanning".to_string(), 4);
    c.inc(4);
    c.done_with("Scanned");
    t.warn("w");
    t.advise("a");
    t.success("ok");
  }
}
