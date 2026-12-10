//! Drawing the live box of tool output as plain strings.

use std::path::Path;

use console::measure_text_width;
use console::truncate_str;

/// Below this many columns there is no room for a frame.
const MIN_FRAME_WIDTH: usize = 20;

/// Renders the box rows, each exactly `width` columns when
/// `width >= MIN_FRAME_WIDTH`; narrower, just the truncated lines.
pub(crate) fn render_box(
  tool: &str,
  log: &Path,
  lines: &[String],
  width: usize,
) -> Vec<String> {
  if width < MIN_FRAME_WIDTH {
    return lines.iter().map(|l| cut(l, width)).collect();
  }
  let log = format!("full log: {}", log.display());
  let (top, log_on_top) = top(tool, &log, width);
  let mut rows = vec![top];
  let inner = width - 4;
  for line in lines {
    let text = cut(line, inner);
    let pad = inner.saturating_sub(measure_text_width(&text));
    rows.push(format!("│ {text}{} │", " ".repeat(pad)));
  }
  let label = if log_on_top { None } else { bottom_label(&log, width) };
  rows.push(match label {
    // "╰─ " label " " fill(>=1) "╯"
    Some(label) => {
      let fill =
        "─".repeat(width.saturating_sub(5 + measure_text_width(&label)));
      format!("╰─ {label} {fill}╯")
    }
    None => format!("╰{}╯", "─".repeat(width - 2)),
  });
  rows
}

/// The label for the bottom border, at most `width - 6` columns: `log`
/// whole, or with the middle of the path elided so the file name is kept.
/// `None` if not even `full log: …/<file name>` fits.
fn bottom_label(log: &str, width: usize) -> Option<String> {
  let room = width - 6;
  if measure_text_width(log) <= room {
    return Some(log.to_string());
  }
  let path = &log["full log: ".len()..];
  let name_start = path.rfind('/').unwrap_or(0);
  let name = &path[name_start..];
  let budget = room.checked_sub(measure_text_width("full log: …"))?;
  let name_width = measure_text_width(name);
  if name_width > budget {
    return None;
  }
  // Give the end of the path two thirds of the room, and at least the name.
  let tail_width = name_width.max(budget - budget / 3);
  let head_width = budget - tail_width;
  let head = take_width(path.chars(), head_width);
  let tail: String = take_width(path.chars().rev(), tail_width)
    .chars()
    .rev()
    .collect();
  Some(format!("full log: {head}…{tail}"))
}

/// The longest prefix of `chars` at most `width` columns wide.
fn take_width(chars: impl Iterator<Item = char>, width: usize) -> String {
  let mut out = String::new();
  let mut used = 0;
  for c in chars {
    let w = measure_text_width(c.encode_utf8(&mut [0; 4]));
    if used + w > width {
      break;
    }
    used += w;
    out.push(c);
  }
  out
}

fn cut(s: &str, width: usize) -> String {
  if width == 0 {
    String::new()
  } else {
    truncate_str(s, width, "…").into_owned()
  }
}

/// The top border, and whether it names the log.
fn top(tool: &str, log: &str, width: usize) -> (String, bool) {
  let title = format!("{tool} output");
  // "╭─ " title " " fill(>=1) " " log " ─╮"
  let with_log =
    3 + measure_text_width(&title) + 1 + 1 + 1 + measure_text_width(log) + 3;
  if with_log <= width {
    let fill = "─".repeat((width + 1).saturating_sub(with_log));
    return (format!("╭─ {title} {fill} {log} ─╮"), true);
  }
  // "╭─ " title " " fill(>=1) "╮"
  let title = cut(&title, width - 6);
  let fill = "─".repeat(width.saturating_sub(5 + measure_text_width(&title)));
  (format!("╭─ {title} {fill}╮"), false)
}

#[cfg(test)]
mod tests {
  use std::path::Path;

  use console::measure_text_width;

  use super::*;

  fn lines(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("line {i}")).collect()
  }

  #[test]
  fn box_rows_have_terminal_width() {
    let rows = render_box("ninja", Path::new("/tmp/x.log"), &lines(3), 60);
    assert_eq!(rows.len(), 5);
    for r in &rows {
      assert_eq!(measure_text_width(r), 60, "{r}");
    }
  }

  #[test]
  fn box_title_and_log_path() {
    let rows = render_box("ninja", Path::new("/tmp/x.log"), &lines(1), 60);
    assert!(rows[0].contains("ninja output"), "{}", rows[0]);
    assert!(rows[0].contains("full log: /tmp/x.log"), "{}", rows[0]);
  }

  #[test]
  fn long_lines_truncated_with_ellipsis() {
    let long = vec!["y".repeat(200)];
    let rows = render_box("ninja", Path::new("/tmp/x.log"), &long, 40);
    assert!(rows[1].ends_with("… │"), "{}", rows[1]);
    assert_eq!(measure_text_width(&rows[1]), 40);
  }

  #[test]
  fn narrow_box_drops_path_first() {
    let p = Path::new("/very/long/path/to/some/build/directory/x.log");
    let rows = render_box("ninja", p, &lines(1), 30);
    assert!(rows[0].contains("ninja output"), "{}", rows[0]);
    assert!(!rows[0].contains("full log"), "{}", rows[0]);
    let bottom = rows.last().unwrap();
    assert!(bottom.contains("full log: "), "{bottom}");
    assert!(bottom.contains('…'), "{bottom}");
    assert!(bottom.ends_with("/x.log ─╯"), "{bottom}");
    for r in &rows {
      assert_eq!(measure_text_width(r), 30, "{r}");
    }
  }

  const LONG: &str =
    "/var/folders/xy/abcdefghijklmnop_qrstuvwxyz0123/T/comcom-ninja-x7f2Ab.log";

  #[test]
  fn long_path_moves_to_bottom_border() {
    // Too long for the top border at 100 columns, like a macOS temp path.
    assert!(LONG.len() > 70);
    let rows = render_box("ninja", Path::new(LONG), &lines(2), 100);
    assert!(rows[0].contains("ninja output"), "{}", rows[0]);
    assert!(!rows[0].contains("full log"), "{}", rows[0]);
    let bottom = rows.last().unwrap();
    assert!(bottom.starts_with("╰─ full log: "), "{bottom}");
    assert!(bottom.contains(LONG), "{bottom}");
    assert!(bottom.ends_with("─╯"), "{bottom}");
    for r in &rows {
      assert_eq!(measure_text_width(r), 100, "{r}");
    }
  }

  #[test]
  fn very_long_path_elided_keeping_file_name() {
    let rows = render_box("ninja", Path::new(LONG), &lines(2), 50);
    let bottom = rows.last().unwrap();
    assert!(bottom.contains("full log: "), "{bottom}");
    assert!(bottom.contains('…'), "{bottom}");
    let text = bottom.trim_end_matches(['─', '╯']).trim_end();
    assert!(text.ends_with("/comcom-ninja-x7f2Ab.log"), "{bottom}");
    assert!(text.starts_with("╰─ full log: /var/"), "{bottom}");
    for r in &rows {
      assert_eq!(measure_text_width(r), 50, "{r}");
    }
  }

  #[test]
  fn path_falls_back_to_plain_border_when_name_does_not_fit() {
    let rows = render_box("ninja", Path::new(LONG), &lines(1), 30);
    let bottom = rows.last().unwrap();
    assert_eq!(bottom, &format!("╰{}╯", "─".repeat(28)));
  }

  #[test]
  fn every_width_keeps_rows_exact() {
    for w in 20..140 {
      for p in [LONG, "/tmp/x.log", "relative.log"] {
        for r in render_box("ninja", Path::new(p), &lines(1), w) {
          assert_eq!(measure_text_width(&r), w, "{w} {r}");
        }
      }
    }
  }

  #[test]
  fn tiny_widths_do_not_panic() {
    for w in 0..20 {
      let rows = render_box("ninja", Path::new("/tmp/x.log"), &lines(2), w);
      for r in &rows {
        assert!(measure_text_width(r) <= w);
        if w == 0 {
          assert!(r.is_empty());
        }
      }
    }
  }

  #[test]
  fn empty_lines_gives_frame_only() {
    assert_eq!(render_box("ninja", Path::new("/tmp/x"), &[], 40).len(), 2);
  }
}
