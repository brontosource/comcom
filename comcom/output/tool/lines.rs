//! Turning raw tool output bytes into clean display lines.

use std::collections::VecDeque;

/// The longest partial (not yet newline-terminated) line kept, in bytes.
const MAX_PARTIAL: usize = 4096;

pub(crate) fn clean_line(raw: &[u8]) -> String {
  let text = String::from_utf8_lossy(raw);
  let segment = text
    .rsplit('\r')
    .find(|s| !s.is_empty())
    .unwrap_or_default();
  console::strip_ansi_codes(segment)
    .chars()
    .filter_map(|c| match c {
      '\t' => Some(' '),
      c if c.is_control() => None,
      c => Some(c),
    })
    .collect()
}

/// A ring buffer of the most recent cleaned lines of a byte stream.
pub(crate) struct LineBuffer {
  keep: usize,
  lines: VecDeque<String>,
  partial: Vec<u8>,
}

impl LineBuffer {
  pub(crate) fn new(keep: usize) -> Self {
    Self {
      keep,
      lines: VecDeque::new(),
      partial: Vec::new(),
    }
  }

  pub(crate) fn push(&mut self, bytes: &[u8]) {
    let mut pieces = bytes.split(|&b| b == b'\n');
    let mut piece = pieces.next().unwrap_or_default();
    loop {
      self.append(piece);
      let Some(next) = pieces.next() else {
        break;
      };
      self.lines.push_back(clean_line(&self.partial));
      if self.lines.len() > self.keep {
        self.lines.pop_front();
      }
      self.partial.clear();
      piece = next;
    }
  }

  /// Appends a piece of the current line. Text that a later `\r` overwrites
  /// is dropped before the cap applies, so a `\r`-rewritten progress line
  /// never fills the buffer.
  fn append(&mut self, piece: &[u8]) {
    let mut start = 0;
    let mut end = 0;
    let mut pos = 0;
    for seg in piece.split(|&b| b == b'\r') {
      if !seg.is_empty() {
        start = pos;
        end = pos + seg.len();
      }
      pos += seg.len() + 1;
    }
    let mut piece = piece;
    if end > start {
      let overwrites = start > 0 || self.partial.last() == Some(&b'\r');
      if overwrites {
        self.partial.clear();
      }
      piece = &piece[start..];
    }
    let room = MAX_PARTIAL.saturating_sub(self.partial.len());
    self
      .partial
      .extend_from_slice(&piece[..piece.len().min(room)]);
  }

  /// The last `n` lines, newest last, ending with the partial line if it has
  /// any text.
  pub(crate) fn last(&self, n: usize) -> Vec<String> {
    let mut all: Vec<String> = self.lines.iter().cloned().collect();
    let partial = clean_line(&self.partial);
    if !partial.is_empty() {
      all.push(partial);
    }
    all.split_off(all.len().saturating_sub(n))
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn splits_on_newlines_across_pushes() {
    let mut b = LineBuffer::new(50);
    b.push(b"ab");
    b.push(b"c\nd\n");
    assert_eq!(b.last(10), ["abc", "d"]);
  }

  #[test]
  fn keeps_partial_line_last() {
    let mut b = LineBuffer::new(50);
    b.push(b"x\ny");
    assert_eq!(b.last(10), ["x", "y"]);
  }

  #[test]
  fn ring_keeps_only_keep_lines() {
    let mut b = LineBuffer::new(3);
    b.push(b"1\n2\n3\n4\n5\n");
    assert_eq!(b.last(10), ["3", "4", "5"]);
  }

  #[test]
  fn carriage_return_keeps_last_segment() {
    assert_eq!(clean_line(b"10%\r20%\r30%"), "30%");
    assert_eq!(clean_line(b"done\r"), "done");
    assert_eq!(clean_line(b"a\rb"), "b");
    assert_eq!(clean_line(b"a\r\r"), "a");
  }

  #[test]
  fn strips_ansi_and_controls() {
    assert_eq!(clean_line(b"\x1b[1;32mok\x1b[0m\x07\tx"), "ok x");
  }

  #[test]
  fn invalid_utf8_is_lossy() {
    assert_eq!(clean_line(b"a\xffb"), "a\u{FFFD}b");
  }

  #[test]
  fn partial_line_is_capped() {
    let mut b = LineBuffer::new(50);
    b.push(&vec![b'x'; 1 << 20]);
    assert!(b.last(1)[0].len() <= 4096);
    b.push(b"\nz\n");
    assert_eq!(b.last(1), ["z"]);
  }

  #[test]
  fn carriage_return_progress_never_freezes() {
    let mut b = LineBuffer::new(50);
    for n in 0..10_000 {
      b.push(format!("{n}%\r").as_bytes());
    }
    assert_eq!(b.last(1), ["9999%"]);

    let mut b = LineBuffer::new(50);
    let all: String = (0..10_000).map(|n| format!("{n}%\r")).collect();
    b.push(all.as_bytes());
    assert_eq!(b.last(1), ["9999%"]);

    b.push(b"x\r");
    assert_eq!(b.last(1), ["x"]);
  }
}
