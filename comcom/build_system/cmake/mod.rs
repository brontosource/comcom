//! The CMake backend: lets CMake refresh the `compile_commands.json` it writes
//! in a configured build directory, then normalizes it. Anything that depends
//! on the CMake generator is done by its [`generator::Generator`].
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

use db::Db;
use miette::bail;
use miette::Context;
use miette::IntoDiagnostic;
use miette::Result;
use output::Streams;
use output::ToolStep;

use crate::run::tool_name;
use crate::BuildSystem;

mod cache;
pub use cache::Cache;

mod generator;

mod parse;

pub struct Cmake {
  pub build_dir: PathBuf,
  pub build_deps: bool,
  cache: Cache,
}

impl BuildSystem for Cmake {
  fn exists_in(root: &Path) -> bool {
    root.join("CMakeLists.txt").is_file()
  }

  fn summary(&self, root: &Path) -> output::BuildSummary {
    output::BuildSummary {
      tool: "cmake",
      subject: crate::shown_path(&self.build_dir, root),
    }
  }

  fn generate(&self) -> Result<Db> {
    let generator = generator::from_cache(&self.cache)?;
    generator.refresh(&self.build_dir)?;

    let path = self.db_path()?;
    let step = output::step("Reading compile_commands.json");
    let db = step.finish(Db::read_from(&path))?;
    if self.build_deps {
      generator.build_generated_inputs(&self.build_dir, &db)?;
    }
    Ok(db)
  }
}

impl Cmake {
  pub fn new(build_dir: PathBuf, build_deps: bool) -> Result<Cmake> {
    let cache = Cache::read_from(&build_dir)?;
    Ok(Cmake { build_dir, build_deps, cache })
  }

  /// The path of the `compile_commands.json` CMake wrote in the build
  /// directory, first reconfiguring with `cmake` and the export on if there is
  /// none.
  ///
  /// Whether the export is on is decided by whether the database exists, not
  /// by the cache: a project that turns it on with
  /// `set(CMAKE_EXPORT_COMPILE_COMMANDS ON)` (as cmake/comcom.cmake does)
  /// still gets a cache entry with an empty, false value. A database left
  /// behind after the export was turned off cannot be told apart by mtime:
  /// CMake 3.20.6 and 4.4.5 write build.ninja after compile_commands.json in
  /// the same generate step.
  fn db_path(&self) -> Result<PathBuf> {
    let path = self.build_dir.join("compile_commands.json");
    if path.is_file() {
      return Ok(path);
    }

    output::advise(&format!(
      "{} is missing; reconfiguring with CMAKE_EXPORT_COMPILE_COMMANDS=ON",
      path.display()
    ));

    let cmake = self.cmake_program()?;
    let step =
      ToolStep::start("Reconfiguring CMake", &tool_name(&cmake, "cmake"))?;
    let r = self.reconfigure(&step, &cmake);
    step.finish(r)?;

    if !path.is_file() {
      bail!("CMake did not write {}", path.display());
    }
    Ok(path)
  }

  /// Runs `cmake` on the build directory with the export on, its output set
  /// up by `step`. The command is dropped on return, before `step` ends.
  fn reconfigure(&self, step: &ToolStep, cmake: &Path) -> Result<()> {
    let show_cmd = || {
      format!(
        "{} -DCMAKE_EXPORT_COMPILE_COMMANDS=ON {}",
        cmake.display(),
        self.build_dir.display()
      )
    };
    let mut cmd = Command::new(cmake);
    cmd
      .arg("-DCMAKE_EXPORT_COMPILE_COMMANDS=ON")
      .arg(&self.build_dir);
    step.attach(&mut cmd, Streams::Both)?;
    let status = cmd
      .status()
      .into_diagnostic()
      .with_context(|| format!("Failed to run `{}`", show_cmd()))?;
    if !status.success() {
      bail!("`{}` failed ({status})", show_cmd());
    }
    Ok(())
  }

  /// The `cmake` the build directory was configured with.
  fn cmake_program(&self) -> Result<PathBuf> {
    let cmake: PathBuf = self.cache.require("CMAKE_COMMAND")?;
    if !cmake.exists() {
      bail!(
        "{} (CMAKE_COMMAND in CMakeCache.txt) does not exist; reconfigure the \
       build directory",
        cmake.display()
      );
    }
    Ok(cmake)
  }
}

#[cfg(test)]
mod tests {
  use std::fs;

  use super::*;

  #[test]
  fn exists_with_top_level_lists_file() {
    let t = tempfile::tempdir().unwrap();
    assert!(!Cmake::exists_in(t.path()));
    fs::write(t.path().join("CMakeLists.txt"), "").unwrap();
    assert!(Cmake::exists_in(t.path()));
  }

  /// A `Cmake` for a build directory at `build_dir`, configured for the
  /// source tree `home`.
  fn configured(build_dir: &Path, home: &Path) -> Cmake {
    fs::create_dir_all(build_dir).unwrap();
    fs::write(
      build_dir.join("CMakeCache.txt"),
      format!("CMAKE_HOME_DIRECTORY:INTERNAL={}\n", home.display()),
    )
    .unwrap();
    Cmake::new(build_dir.to_path_buf(), false).unwrap()
  }

  #[test]
  fn summary_shows_build_dir_inside_root_relative() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().canonicalize().unwrap();
    let summary = configured(&root.join("build"), &root).summary(&root);
    assert_eq!(summary.tool, "cmake");
    assert_eq!(summary.subject, "build");
    let summary = configured(&root.join("out/debug"), &root).summary(&root);
    assert_eq!(summary.subject, "out/debug");
  }

  #[test]
  fn summary_shows_build_dir_outside_root_absolute() {
    let t = tempfile::tempdir().unwrap();
    let base = t.path().canonicalize().unwrap();
    let root = base.join("src");
    let build_dir = base.join("build");
    let summary = configured(&build_dir, &root).summary(&root);
    assert_eq!(summary.subject, build_dir.display().to_string());
  }

  #[test]
  fn nested_lists_file_does_not_count() {
    let t = tempfile::tempdir().unwrap();
    fs::create_dir(t.path().join("sub")).unwrap();
    fs::write(t.path().join("sub/CMakeLists.txt"), "").unwrap();
    assert!(!Cmake::exists_in(t.path()));
  }
}
