use std::sync::Arc;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::sync::OnceLock;

pub(crate) mod quiet;

/// Description of what a run of `comcom` is building. `Renderer` impls may use
/// this in their display. This information should not be relied upon for
/// anything other than display.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildSummary {
  /// The tool run, e.g. "cmake".
  pub tool: &'static str,
  /// More tool-specific information (e.g., build directory).
  pub subject: String,
}

pub(crate) trait Renderer: Send + Sync {
  fn summary(&self, summary: &BuildSummary);
  fn success(&self, message: &str);
  fn warn(&self, message: &str);
  fn advise(&self, message: &str);
  /// Starts a step showing `message`.
  fn step(&self, message: &str) -> Box<dyn Live>;
  /// Starts a step of `len` units of work.
  fn counted(&self, message: &str, len: u64) -> Box<dyn Live>;
}

/// A running step or counter.
pub(crate) trait Live: Send + Sync {
  fn set_message(&self, message: &str);
  fn inc(&self, n: u64);
  /// Prints the step's permanent last line. Called at most once.
  fn finish(&self, ok: bool, message: &str);
}

/// Locks `m`, ignoring poisoning. Display state is always left consistent, and
/// this runs from `Drop`, where a panic could abort during unwinding.
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
  m.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn global() -> &'static Arc<dyn Renderer> {
  static GLOBAL: OnceLock<Arc<dyn Renderer>> = OnceLock::new();
  GLOBAL.get_or_init(|| {
    Arc::new(quiet::QuietRenderer::new(Box::new(std::io::stderr())))
  })
}

/// A running step. Call `done`, `done_with`, or `finish` to complete the step.
/// Dropping it without doing so marks it failed.
pub struct Step {
  live: Box<dyn Live>,
  message: Mutex<String>,
  ended: bool,
}

impl Step {
  /// Starts a step on `renderer`; see [`Renderer::step`].
  pub(crate) fn start(renderer: &dyn Renderer, message: String) -> Step {
    Step {
      live: renderer.step(&message),
      message: Mutex::new(message),
      ended: false,
    }
  }

  pub fn set_message(&self, message: impl Into<String>) {
    let message = message.into();
    self.live.set_message(&message);
    *lock(&self.message) = message;
  }

  pub fn done(mut self) {
    let message = lock(&self.message).clone();
    self.end(true, &message);
  }

  pub fn done_with(mut self, message: impl Into<String>) {
    self.end(true, &message.into());
  }

  /// Ends the step as done if `r` is `Ok` and as failed otherwise, and returns
  /// `r` unchanged.
  pub fn finish<T>(self, r: miette::Result<T>) -> miette::Result<T> {
    if r.is_ok() {
      self.done();
    }
    // On `Err`, dropping `self` marks the step failed.
    r
  }

  fn end(&mut self, ok: bool, message: &str) {
    if !std::mem::replace(&mut self.ended, true) {
      self.live.finish(ok, message);
    }
  }
}

impl Drop for Step {
  fn drop(&mut self) {
    let message = lock(&self.message).clone();
    self.end(false, &message);
  }
}

/// A running step with a known number of units of work. Share it by
/// reference between threads. Call `done_with`; dropping it without doing so
/// marks it failed.
pub struct Counter {
  live: Box<dyn Live>,
  message: String,
  ended: bool,
}

impl Counter {
  /// Starts a counter on `renderer`; see [`Renderer::counted`].
  pub(crate) fn start(
    renderer: &dyn Renderer,
    message: String,
    len: u64,
  ) -> Counter {
    Counter {
      live: renderer.counted(&message, len),
      message,
      ended: false,
    }
  }

  pub fn inc(&self, n: u64) {
    self.live.inc(n);
  }

  pub fn done_with(mut self, message: impl Into<String>) {
    self.end(true, &message.into());
  }

  fn end(&mut self, ok: bool, message: &str) {
    if !std::mem::replace(&mut self.ended, true) {
      self.live.finish(ok, message);
    }
  }
}

impl Drop for Counter {
  fn drop(&mut self) {
    let message = self.message.clone();
    self.end(false, &message);
  }
}

pub fn summary(summary: &BuildSummary) {
  global().summary(summary)
}

pub fn step(message: impl Into<String>) -> Step {
  Step::start(&**global(), message.into())
}

pub fn counted(message: impl Into<String>, len: u64) -> Counter {
  Counter::start(&**global(), message.into(), len)
}

pub fn success(message: &str) {
  global().success(message)
}

pub fn warn(message: &str) {
  global().warn(message)
}

pub fn advise(message: &str) {
  global().advise(message)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn step_and_counter_have_the_expected_auto_traits() {
    fn is_send<T: Send>() {}
    fn is_send_sync<T: Send + Sync>() {}
    is_send::<Step>();
    is_send_sync::<Counter>();
  }
}
