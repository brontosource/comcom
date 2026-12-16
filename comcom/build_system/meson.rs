//! The Meson backend. Meson builds through Ninja: configuring writes a
//! `build.ninja`, and Ninja runs the compiles. Configuring also writes a
//! `compile_commands.json` with the commands of exactly Meson's compiler rules,
//! including those that precompile headers. comcom reads that file, dropping
//! the compiler wrappers such as `ccache` that Meson keeps in its commands.
//! Only Meson's Ninja backend writes the file, so only it is supported.

use std::path::Path;
use std::path::PathBuf;

use db::Db;
use miette::bail;
use miette::Context;
use miette::IntoDiagnostic;
use miette::Result;

use crate::classify;
use crate::ninja_tool::Generated;
use crate::ninja_tool::Ninja;
use crate::BuildSystem;

pub struct Meson {
  /// The `ninja` program.
  pub ninja: PathBuf,
  /// The configured build directory.
  pub build_dir: PathBuf,
  /// Whether to build the generated files the compiles need.
  pub build_deps: bool,
}

impl BuildSystem for Meson {
  fn exists_in(root: &Path) -> bool {
    root.join("meson.build").is_file()
  }

  fn summary(&self, root: &Path) -> output::BuildSummary {
    output::BuildSummary {
      tool: "meson",
      subject: crate::shown_path(&self.build_dir, root),
    }
  }

  fn generate(&self) -> Result<Db> {
    if !self.build_dir.join("build.ninja").is_file() {
      // Meson cannot change the backend of a configured build directory, so
      // it has to be wiped.
      bail!(
        help = format!(
          "Reconfigure it with `meson setup --wipe --backend ninja {}`, or set \
           up a new build directory with `--backend ninja`",
          self.build_dir.display()
        ),
        "{} does not use Meson's Ninja backend (no build.ninja)",
        self.build_dir.display()
      );
    }
    // Meson names the rules of its custom commands as CMake does.
    let ninja = Ninja::new(self.ninja.clone(), Generated::CustomCommands);
    // Regenerating build.ninja rewrites compile_commands.json too.
    ninja.refresh(&self.build_dir)?;
    let step = output::step("Reading compile_commands.json");
    let db = step.finish(read_compile_commands(&self.build_dir))?;
    if self.build_deps {
      ninja.build_generated_inputs(&self.build_dir, &db)?;
    }
    Ok(db)
  }
}

/// Returns the compile commands Meson wrote for `build_dir`.
fn read_compile_commands(build_dir: &Path) -> Result<Db> {
  let path = build_dir.join("compile_commands.json");
  let text = std::fs::read_to_string(&path)
    .into_diagnostic()
    .with_context(|| format!("While reading {}", path.display()))?;
  let entries = db::parse_entries(&text)
    .with_context(|| format!("While parsing {}", path.display()))?;
  Db::normalize_with(entries, |e| {
    // Every entry compiles, so only a wrapper needs dropping.
    if let Some(compile) = classify::wrapped(&e.arguments) {
      e.arguments = compile.to_vec();
    }
    Ok(())
  })
}

/// Returns whether `dir` is a configured Meson build directory.
pub fn is_build_dir(dir: &Path) -> bool {
  info_path(dir).is_file()
}

/// Returns the source directory for which the Meson build directory `build_dir`
/// was configured.
pub fn source_dir(build_dir: &Path) -> Result<PathBuf> {
  let path = info_path(build_dir);
  let text = std::fs::read_to_string(&path)
    .into_diagnostic()
    .with_context(|| format!("While reading {}", path.display()))?;
  let info: serde_json::Value =
    serde_json::from_str(&text)
      .into_diagnostic()
      .with_context(|| format!("While parsing {}", path.display()))?;
  let Some(source) = info["directories"]["source"].as_str() else {
    bail!("{} names no source directory", path.display());
  };
  Ok(PathBuf::from(source))
}

/// Returns the file in which Meson describes a build directory it configured.
fn info_path(build_dir: &Path) -> PathBuf {
  build_dir.join("meson-info").join("meson-info.json")
}

#[cfg(test)]
mod tests {
  use std::fs;

  use super::*;

  #[test]
  fn exists_with_top_level_meson_build() {
    let t = tempfile::tempdir().unwrap();
    assert!(!Meson::exists_in(t.path()));
    fs::create_dir(t.path().join("sub")).unwrap();
    fs::write(t.path().join("sub/meson.build"), "").unwrap();
    assert!(!Meson::exists_in(t.path()));
    fs::write(t.path().join("meson.build"), "").unwrap();
    assert!(Meson::exists_in(t.path()));
  }

  #[test]
  fn summary_shows_build_dir_relative_to_root() {
    let summary = |build_dir: &str, root: &str| {
      Meson {
        ninja: PathBuf::from("ninja"),
        build_dir: PathBuf::from(build_dir),
        build_deps: false,
      }
      .summary(Path::new(root))
    };
    let s = summary("/src/build", "/src");
    assert_eq!((s.tool, s.subject.as_str()), ("meson", "build"));
    assert_eq!(summary("/elsewhere/out", "/src").subject, "/elsewhere/out");
  }

  fn write_info(build_dir: &Path, json: &str) {
    fs::create_dir_all(build_dir.join("meson-info")).unwrap();
    fs::write(build_dir.join("meson-info/meson-info.json"), json).unwrap();
  }

  #[test]
  fn source_dir_is_read_from_meson_info() {
    let t = tempfile::tempdir().unwrap();
    assert!(!is_build_dir(t.path()));
    write_info(
      t.path(),
      r#"{"directories": {"source": "/src", "build": "/src/build"}}"#,
    );
    assert!(is_build_dir(t.path()));
    assert_eq!(source_dir(t.path()).unwrap(), PathBuf::from("/src"));
  }

  #[test]
  fn source_dir_without_source_errors() {
    for json in [r#"{"directories": {}}"#, "not json"] {
      let t = tempfile::tempdir().unwrap();
      write_info(t.path(), json);
      let err = format!("{:?}", source_dir(t.path()).unwrap_err());
      assert!(err.contains("meson-info.json"), "{json}: {err}");
    }
  }

  /// A `Meson` for the fake `ninja` in testdata, which answers `-t targets`
  /// and `-t inputs` from files in the build directory and records the
  /// arguments of any build there. The build directories here have no
  /// `compdb.json`, so asking the fake for `-t compdb` fails.
  fn fake(build_dir: &Path, build_deps: bool) -> Meson {
    Meson {
      ninja: crate::testdata("ninja_tool/testdata/fake_ninja.sh"),
      build_dir: build_dir.to_path_buf(),
      build_deps,
    }
  }

  /// A configured Meson build directory in which Meson wrote
  /// `compile_commands` and whose `ninja -t targets all` reports `targets`.
  fn build_dir(compile_commands: &str, targets: &str) -> tempfile::TempDir {
    let t = tempfile::tempdir().unwrap();
    write_info(t.path(), r#"{"directories": {"source": "/src"}}"#);
    fs::write(t.path().join("build.ninja"), "").unwrap();
    fs::write(t.path().join("compile_commands.json"), compile_commands)
      .unwrap();
    fs::write(t.path().join("targets"), targets).unwrap();
    t
  }

  /// The arguments of each build the fake ran, one run per line.
  fn builds(dir: &Path) -> Vec<String> {
    fs::read_to_string(dir.join("builds"))
      .unwrap_or_default()
      .lines()
      .map(String::from)
      .collect()
  }

  #[test]
  fn generate_without_build_ninja_suggests_reconfigure() {
    let t = tempfile::tempdir().unwrap();
    write_info(t.path(), r#"{"directories": {"source": "/src"}}"#);
    // The message and help themselves: the `{err:?}` report wraps lines.
    let err = fake(t.path(), false).generate().unwrap_err();
    let message = err.to_string();
    assert!(message.contains("does not use Meson's Ninja backend"), "{err:?}");
    let help = err.help().map(|h| h.to_string()).unwrap_or_default();
    // Meson cannot change the backend of a configured build directory, so
    // `--reconfigure` would fail.
    let wipe =
      format!("meson setup --wipe --backend ninja {}", t.path().display());
    assert!(help.contains(&wipe), "{err:?}");
  }

  #[test]
  fn generate_reads_mesons_compile_commands_without_wrappers() {
    // Meson's file has only what its compiler rules run: here a compile
    // through ccache and the compile of a precompiled header.
    let t = build_dir(
      r#"[
        {"directory": "/b",
         "command": "/usr/bin/ccache cc -Iapp.p -o app.p/a.c.o -c ../a.c",
         "file": "../a.c", "output": "app.p/a.c.o"},
        {"directory": "/b",
         "command": "cc -x c-header -o app.p/pch.h.gch -c ../pch.h",
         "file": "../pch.h", "output": "app.p/pch.h.gch"}
      ]"#,
      "app.p/a.c.o: c_COMPILER\napp.p/pch.h.gch: c_PCH\n",
    );
    let db = fake(t.path(), false).generate().unwrap();
    let files: Vec<_> = db.entries().iter().map(|e| e.file.clone()).collect();
    assert_eq!(files, [PathBuf::from("../a.c"), PathBuf::from("../pch.h")]);
    for e in db.entries() {
      assert_eq!(e.arguments[0], "cc", "{e:?}");
    }
    assert!(builds(t.path()).is_empty());
  }

  #[test]
  fn generate_without_compile_commands_names_it() {
    let t = build_dir("", "");
    fs::remove_file(t.path().join("compile_commands.json")).unwrap();
    let err = fake(t.path(), false).generate().unwrap_err();
    assert!(err.to_string().contains("compile_commands.json"), "{err:?}");
  }

  #[test]
  fn generate_builds_only_custom_command_outputs() {
    let t = build_dir(
      "",
      "gen.h: CUSTOM_COMMAND\napp.p/a.c.o: c_COMPILER\n\
       build.ninja: REGENERATE_BUILD\nall: phony\n",
    );
    let compile_commands = format!(
      r#"[{{"directory": "{}", "command": "cc -c ../a.c -o app.p/a.c.o",
            "file": "../a.c", "output": "app.p/a.c.o"}}]"#,
      t.path().display()
    );
    fs::write(t.path().join("compile_commands.json"), compile_commands)
      .unwrap();
    fs::write(t.path().join("inputs"), "a.c\0gen.h\0").unwrap();
    fake(t.path(), true).generate().unwrap();
    // The refresh regenerates build.ninja first.
    assert_eq!(builds(t.path()), ["build.ninja", "gen.h"]);
  }
}
