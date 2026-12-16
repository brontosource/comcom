use std::path::Path;

use db::Db;

pub mod bazel;
mod classify;
pub mod cmake;
pub mod custom;
mod exit;
pub mod make;
pub mod meson;
pub mod ninja;
mod ninja_tool;
mod ptrace;
mod run;
mod warnings;

/// The path of `relative`, a path from this crate's root, when running tests.
/// Both cargo and Bazel set `CARGO_MANIFEST_DIR` when running tests: cargo to
/// this crate's root, and Bazel to its package relative to the runfiles root,
/// where tests run. It must be read at run time, since the value Bazel sets
/// when compiling is a path into the build's exec root.
#[cfg(test)]
fn testdata(relative: &str) -> std::path::PathBuf {
  std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap())
    .join(relative)
}

/// `path` as shown in the summary for a run from `root`: relative to `root`
/// where it is inside it (`.` for `root` itself), else as it is.
fn shown_path(path: &Path, root: &Path) -> String {
  match path.strip_prefix(root) {
    Ok(relative) if relative.as_os_str().is_empty() => ".".to_string(),
    Ok(relative) => relative.display().to_string(),
    Err(_) => path.display().to_string(),
  }
}

pub trait BuildSystem {
  /// Whether `root` is the top of a project that uses this build system.
  fn exists_in(root: &Path) -> bool
  where
    Self: Sized;

  /// Returns a summary of what this run builds. Displayed paths should be
  /// treated relative to `root`.
  fn summary(&self, root: &Path) -> output::BuildSummary;

  fn generate(&self) -> miette::Result<Db>;
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn shown_path_inside_root_is_relative() {
    let root = Path::new("/src");
    assert_eq!(shown_path(Path::new("/src/build"), root), "build");
    assert_eq!(shown_path(Path::new("/src/out/debug"), root), "out/debug");
  }

  #[test]
  fn shown_path_of_root_is_dot() {
    assert_eq!(shown_path(Path::new("/src"), Path::new("/src")), ".");
  }

  #[test]
  fn shown_path_outside_root_is_unchanged() {
    let root = Path::new("/src");
    assert_eq!(shown_path(Path::new("/elsewhere/b"), root), "/elsewhere/b");
  }
}
