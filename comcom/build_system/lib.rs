use std::path::Path;

use db::Db;

pub mod bazel;
mod classify;
pub mod cmake;
pub mod custom;
mod exit;
pub mod make;
pub mod ninja;
mod ptrace;
mod run;
mod warnings;

/// The path of `relative`, a path from this crate's root, when running tests.
/// Bazel runs tests from the runfiles root, where this crate lives at
/// `comcom/build_system`, while cargo runs them from this crate's root.
#[cfg(test)]
fn testdata(relative: &str) -> std::path::PathBuf {
  let root = if std::env::var_os("TEST_SRCDIR").is_some() {
    std::env::current_dir().unwrap().join("comcom/build_system")
  } else {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
  };
  root.join(relative)
}

pub trait BuildSystem {
  /// Whether `root` is the top of a project that uses this build system.
  fn exists_in(root: &Path) -> bool
  where
    Self: Sized;

  fn generate(&self) -> miette::Result<Db>;
}
