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
/// Both cargo and Bazel set `CARGO_MANIFEST_DIR` when running tests: cargo to
/// this crate's root, and Bazel to its package relative to the runfiles root,
/// where tests run. It must be read at run time, since the value Bazel sets
/// when compiling is a path into the build's exec root.
#[cfg(test)]
fn testdata(relative: &str) -> std::path::PathBuf {
  std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap())
    .join(relative)
}

pub trait BuildSystem {
  /// Whether `root` is the top of a project that uses this build system.
  fn exists_in(root: &Path) -> bool
  where
    Self: Sized;

  fn generate(&self) -> miette::Result<Db>;
}
