//! The plain Ninja backend: reads the command of every build statement with
//! `ninja -t compdb` and keeps the ones that compile. Nothing needs to be
//! built, so it works on every platform.

use std::path::Path;
use std::path::PathBuf;

use db::Db;
use miette::Result;

use crate::classify;
use crate::BuildSystem;

pub(crate) mod tool;

pub struct Ninja {
  /// The `ninja` program.
  pub ninja: PathBuf,
  /// The directory holding `build.ninja`.
  pub build_dir: PathBuf,
  /// Whether to build the generated files the compiles need.
  pub build_deps: bool,
}

impl BuildSystem for Ninja {
  fn exists_in(root: &Path) -> bool {
    Ninja::has_build_file(root)
  }

  fn summary(&self, root: &Path) -> output::BuildSummary {
    output::BuildSummary {
      tool: "ninja",
      subject: crate::shown_path(&self.build_dir, root),
    }
  }

  fn generate(&self) -> Result<Db> {
    if !Ninja::has_build_file(&self.build_dir) {
      miette::bail!(
        help = "Pass the directory that holds it, e.g. `comcom ninja build`",
        "no build.ninja in {}",
        self.build_dir.display()
      );
    }
    let ninja = tool::Ninja::new(self.ninja.clone(), tool::Generated::AnyRule);
    ninja.refresh(&self.build_dir)?;
    let step = output::step("Listing build commands (ninja -t compdb)");
    let commands = step.finish(ninja.compdb(&self.build_dir))?;
    let analysis = classify::analyze_commands(commands);
    for w in analysis.warnings.in_order() {
      output::warn(w);
    }
    let step = output::step(format!(
      "Normalizing {} commands",
      output::with_commas(analysis.entries.len())
    ));
    let db = step.finish(Db::normalize(analysis.entries))?;
    if self.build_deps {
      ninja.build_generated_inputs(&self.build_dir, &db)?;
    }
    Ok(db)
  }
}

impl Ninja {
  fn has_build_file(path: &Path) -> bool {
    path.join("build.ninja").is_file()
  }
}

#[cfg(test)]
mod tests {
  use std::fs;

  use db::Entry;

  use super::*;

  #[test]
  fn exists_with_build_ninja() {
    let t = tempfile::tempdir().unwrap();
    assert!(!Ninja::exists_in(t.path()));
    fs::write(t.path().join("build.ninja"), "").unwrap();
    assert!(Ninja::exists_in(t.path()));
  }

  fn summary(build_dir: &str, root: &str) -> output::BuildSummary {
    let ninja = Ninja {
      ninja: PathBuf::from("ninja"),
      build_dir: PathBuf::from(build_dir),
      build_deps: false,
    };
    ninja.summary(Path::new(root))
  }

  #[test]
  fn summary_shows_build_dir_relative_to_root() {
    let h = summary("/src", "/src");
    assert_eq!((h.tool, h.subject.as_str()), ("ninja", "."));
    assert_eq!(summary("/src/out", "/src").subject, "out");
    assert_eq!(summary("/elsewhere/out", "/src").subject, "/elsewhere/out");
  }

  fn command(file: &str, args: &[&str], output: Option<&str>) -> Entry {
    Entry {
      directory: PathBuf::from("/b"),
      file: PathBuf::from(file),
      arguments: args.iter().map(|s| s.to_string()).collect(),
      output: output.map(PathBuf::from),
    }
  }

  /// A `Ninja` for the fake `ninja` in testdata, which answers `-t compdb`
  /// and `-t targets` from files in the build directory and records the
  /// arguments of anything else there. It is checked in rather than written
  /// by the tests: running a script this process just wrote can fail with
  /// "Text file busy" when another test thread starts a process meanwhile.
  fn fake(build_dir: &Path, build_deps: bool) -> Ninja {
    Ninja {
      ninja: crate::testdata("ninja/testdata/fake_ninja.sh"),
      build_dir: build_dir.to_path_buf(),
      build_deps,
    }
  }

  /// A build directory with a build.ninja, whose `ninja -t compdb` reports
  /// `compdb` and whose `ninja -t targets all` reports `targets`.
  fn build_dir(compdb: &str, targets: &str) -> tempfile::TempDir {
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("build.ninja"), "").unwrap();
    fs::write(t.path().join("compdb.json"), compdb).unwrap();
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

  const COMPDB: &str = r#"[
    {"directory": "/b", "command": "cc -c a.c -o a.o", "file": "a.c",
     "output": "a.o"},
    {"directory": "/b", "command": "cc a.o -o prog", "file": "a.o",
     "output": "prog"}
  ]"#;

  #[test]
  fn generate_reads_the_compiles() {
    let t = build_dir(COMPDB, "a.o: cc\nprog: link\n");
    let db = fake(t.path(), false).generate().unwrap();
    assert_eq!(
      db.entries(),
      [command("a.c", &["cc", "-c", "a.c", "-o", "a.o"], Some("a.o"))]
    );
    assert!(builds(t.path()).is_empty());
  }

  #[test]
  fn generate_regenerates_build_ninja() {
    let t = build_dir(COMPDB, "a.o: cc\nbuild.ninja: regen\n");
    fake(t.path(), false).generate().unwrap();
    assert_eq!(builds(t.path()), ["build.ninja"]);
  }

  #[test]
  fn generate_builds_generated_inputs() {
    let t = build_dir("", "gen.h: gen\na.o: cc\nall: phony\n");
    let compdb = format!(
      r#"[{{"directory": "{}", "command": "cc -c a.c -o a.o",
            "file": "a.c", "output": "a.o"}}]"#,
      t.path().display()
    );
    fs::write(t.path().join("compdb.json"), compdb).unwrap();
    fs::write(t.path().join("inputs"), "a.c\0gen.h\0").unwrap();
    fake(t.path(), true).generate().unwrap();
    assert_eq!(builds(t.path()), ["gen.h"]);
  }

  #[test]
  fn failing_build_output_is_in_the_error() {
    let t = build_dir("", "gen.h: gen\na.o: cc\nall: phony\n");
    let compdb = format!(
      r#"[{{"directory": "{}", "command": "cc -c a.c -o a.o",
            "file": "a.c", "output": "a.o"}}]"#,
      t.path().display()
    );
    fs::write(t.path().join("compdb.json"), compdb).unwrap();
    fs::write(t.path().join("inputs"), "a.c\0gen.h\0").unwrap();
    fs::write(t.path().join("fail"), "").unwrap();
    let err = fake(t.path(), true).generate().unwrap_err();
    let err = format!("{err:?}");
    assert!(err.contains("Ninja build failed"), "{err}");
    assert!(err.contains("ninja: error: boom"), "{err}");
    assert!(err.contains("Full output:"), "{err}");
  }

  #[test]
  fn generate_without_build_ninja_is_an_error() {
    let t = tempfile::tempdir().unwrap();
    let err = fake(t.path(), false).generate().unwrap_err();
    assert!(err.to_string().starts_with("no build.ninja in"), "{err}");
  }

  #[test]
  fn generate_with_a_bad_compdb_is_an_error() {
    let t = build_dir("not json", "");
    let err = fake(t.path(), false).generate().unwrap_err();
    // The message itself: the `{err:?}` report wraps lines, which can split
    // `-t compdb` depending on the length of the path before it.
    assert!(err.to_string().ends_with(" -t compdb`"), "{err:?}");
  }
}
