//! Drives the `ninja` program for the backends whose builds run on it: plain
//! Ninja, Meson, and CMake's Ninja generator.

use std::collections::BTreeSet;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;

use db::Db;
use db::Entry;
use miette::bail;
use miette::Context;
use miette::IntoDiagnostic;
use miette::Result;
use output::advise;
use output::warn;
use output::ToolStep;
use semver::SemVer;

use crate::run::run_build;
use crate::run::tool_name;

/// Which outputs of a Ninja build are generated files that compiles may need.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Generated {
  /// The outputs of custom commands (rules `CUSTOM_COMMAND` and
  /// `CUSTOM_COMMAND_DEP`), as CMake and Meson write them.
  CustomCommands,
  /// The outputs of any rule but `phony`, for Ninja files whose rules have no
  /// conventional names.
  AnyRule,
}

/// A `ninja` program and how to tell the generated files of its builds.
pub(crate) struct Ninja {
  ninja: PathBuf,
  generated: Generated,
}

impl Ninja {
  pub(crate) fn new(ninja: PathBuf, generated: Generated) -> Ninja {
    Ninja { ninja, generated }
  }

  /// Has Ninja regenerate `build.ninja` if it is out of date, so that what it
  /// describes (and anything written alongside it) is current. Does nothing
  /// when no build statement produces `build.ninja`.
  pub(crate) fn refresh(&self, build_dir: &Path) -> Result<()> {
    self.refresh_as("Refreshing build.ninja", build_dir)
  }

  /// [`Ninja::refresh`], as a step showing `message`.
  pub(crate) fn refresh_as(
    &self,
    message: &str,
    build_dir: &Path,
  ) -> Result<()> {
    let step = self.start(message)?;
    let r = self.refresh_in(&step, build_dir);
    step.finish(r)
  }

  fn refresh_in(&self, step: &ToolStep, build_dir: &Path) -> Result<()> {
    let targets = self.run(build_dir, &["-t", "targets", "all"])?;
    let regenerates = targets
      .lines()
      .filter_map(|l| l.rsplit_once(": "))
      .any(|(path, rule)| path == "build.ninja" && rule.trim() != "phony");
    if regenerates {
      self.build(step, build_dir, &["build.ninja".to_string()])?;
    }
    Ok(())
  }

  /// Starts a step showing `message` for running this Ninja.
  fn start(&self, message: &str) -> Result<ToolStep> {
    ToolStep::start(message, &tool_name(&self.ninja, "ninja"))
  }

  /// Builds the generated files (such as headers) that compilations in `db`
  /// need.
  pub(crate) fn build_generated_inputs(
    &self,
    build_dir: &Path,
    db: &Db,
  ) -> Result<()> {
    let only_generated = self.supports_inputs_query();
    if only_generated {
      advise("Building generated files (via ninja)");
    } else {
      advise(
        "Generating build inputs requires a full rebuild (ninja version < \
         1.13)",
      );
    }
    let step = self.start("Building generated headers")?;
    let r = if only_generated {
      self.build_only_generated(&step, build_dir, db)
    } else {
      self.build_all(&step, build_dir)
    };
    step.finish(r)
  }

  /// The commands of every build statement in `build_dir`, as `ninja -t
  /// compdb -x` reports them: response files are expanded, and nothing is
  /// built.
  pub(crate) fn compdb(&self, build_dir: &Path) -> Result<Vec<Entry>> {
    let json = self.run(build_dir, &["-t", "compdb", "-x"])?;
    db::parse_entries(&json).with_context(|| {
      format!("While parsing `{} -t compdb`", self.ninja.display())
    })
  }

  /// Builds `targets` (in chunks, to stay under ARG_MAX), doing nothing when
  /// there are none.
  fn build(
    &self,
    step: &ToolStep,
    build_dir: &Path,
    targets: &[String],
  ) -> Result<()> {
    for chunk in chunk_by_len(targets, MAX_ARGS_BYTES) {
      self.build_chunk(step, build_dir, chunk)?;
    }
    Ok(())
  }

  /// A plain full build (`ninja` with no targets).
  fn build_all(&self, step: &ToolStep, build_dir: &Path) -> Result<()> {
    self.build_chunk(step, build_dir, &[])
  }

  /// Runs `ninja -C <build_dir> <targets>` with its output set up by `step`,
  /// so comcom's own stdout stays empty. With no targets this builds Ninja's
  /// defaults. The command is dropped on return, before `step` ends.
  fn build_chunk(
    &self,
    step: &ToolStep,
    build_dir: &Path,
    targets: &[String],
  ) -> Result<()> {
    run_build(
      step,
      Command::new(&self.ninja)
        .arg("-C")
        .arg(build_dir)
        .args(targets),
      "Ninja",
    )
  }

  fn version(&self) -> Result<SemVer> {
    let out = Command::new(&self.ninja)
      .arg("--version")
      .stdin(Stdio::null())
      .output()
      .into_diagnostic()
      .with_context(|| format!("Failed to run {}", self.ninja.display()))?;
    if !out.status.success() {
      bail!(
        "{} --version failed: {}",
        self.ninja.display(),
        String::from_utf8_lossy(&out.stderr).trim()
      );
    }
    String::from_utf8_lossy(&out.stdout).parse()
  }

  /// Whether this Ninja can answer `-t inputs -E -0`: those options first
  /// appear in Ninja 1.13.0. A Ninja whose version cannot be determined is
  /// treated as too old.
  fn supports_inputs_query(&self) -> bool {
    self.version().is_ok_and(|v| v >= SemVer::new(1, 13, 0))
  }

  /// Builds the custom-command outputs the compilations in `db` need.
  fn build_only_generated(
    &self,
    step: &ToolStep,
    build_dir: &Path,
    db: &Db,
  ) -> Result<()> {
    let objects = objects(db, build_dir);
    let mapped = self.build_generated(step, build_dir, &objects)?;
    if mapped == 0 && !db.is_empty() {
      warn(
        "Could not map any database entry to a Ninja target; \
         no generated files built",
      );
    }
    Ok(())
  }

  /// Builds the custom-command outputs needed by the compilations of `objects`.
  /// `-t inputs` rejects unknown targets, so objects Ninja does not know about
  /// are dropped first. Returns how many objects Ninja knew. Runs `ninja -t
  /// targets all` once.
  fn build_generated(
    &self,
    step: &ToolStep,
    dir: &Path,
    objects: &[String],
  ) -> Result<usize> {
    let targets_all = &self.run(dir, &["-t", "targets", "all"])?;

    let targets_all = targets_all.lines().filter_map(|l| l.rsplit_once(": "));

    let known = targets_all.clone().map(|(p, _)| p).collect::<Vec<_>>();
    let objects_known_to_ninja = objects
      .iter()
      .filter(|o| known.contains(&o.as_str()))
      .cloned()
      .collect::<Vec<_>>();
    let deps =
      self.generated_deps(dir, targets_all, &objects_known_to_ninja)?;
    self.build(step, dir, &deps)?;
    Ok(objects_known_to_ninja.len())
  }

  /// Runs `ninja -C <build_dir> <args>` and returns its stdout.
  /// On failure the error carries Ninja's stderr.
  fn run(&self, build_dir: &Path, args: &[&str]) -> Result<String> {
    let mut cmd = Command::new(&self.ninja);
    cmd.arg("-C").arg(build_dir);
    let out = cmd
      .args(args)
      .stdin(Stdio::null())
      .output()
      .into_diagnostic()
      .with_context(|| format!("failed to run {}", self.ninja.display()))?;
    if !out.status.success() {
      bail!(
        "{} {} failed: {}",
        self.ninja.display(),
        summarize_args(args),
        String::from_utf8_lossy(&out.stderr).trim()
      );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
  }

  /// Generated files (see [`Generated`]) among the transitive inputs of
  /// `objects`.
  /// `targets_all` is the output of `ninja -t targets all` for the same Ninja
  /// file.
  ///
  /// Uses `ninja -t inputs -E -0 <objects>` (needs [`supports_inputs_query`]):
  /// it lists every transitive input, including implicit and order-only ones
  /// (verified on Ninja 1.13.2 against a CMake build, where the generated
  /// header is reached only through an order-only phony), unescaped and
  /// NUL-separated. Intersecting with the generated outputs from `-t targets
  /// all` leaves the generated files. Custom targets that nothing compiles
  /// depend on are never reachable, so they are not returned. This
  /// is simpler than walking `-t query` and needs no visited set. Objects go
  /// in chunks so huge projects stay under ARG_MAX.
  fn generated_deps<'a>(
    &self,
    build_dir: &Path,
    targets_all: impl Iterator<Item = (&'a str, &'a str)>,
    objects: &[String],
  ) -> Result<Vec<String>> {
    if objects.is_empty() {
      return Ok(Vec::new());
    }
    let generated = generated_outputs(targets_all, self.generated);
    let mut found = BTreeSet::new();
    for chunk in chunk_by_len(objects, MAX_ARGS_BYTES) {
      let mut args = vec!["-t", "inputs", "-E", "-0"];
      args.extend(chunk.iter().map(String::as_str));
      let inputs = self.run(build_dir, &args)?;
      found.extend(
        split_inputs(&inputs)
          .into_iter()
          .filter(|i| generated.contains(*i))
          .map(String::from),
      );
    }
    Ok(found.into_iter().collect())
  }
}

/// The generated files, from the `(path, rule)` pairs of `ninja -t targets
/// all`.
fn generated_outputs<'a>(
  targets_all: impl Iterator<Item = (&'a str, &'a str)>,
  generated: Generated,
) -> BTreeSet<String> {
  targets_all
    .filter_map(|(path, rule)| {
      let is_generated = match (generated, rule.trim()) {
        (Generated::CustomCommands, rule) => {
          matches!(rule, "CUSTOM_COMMAND" | "CUSTOM_COMMAND_DEP")
        }
        (Generated::AnyRule, rule) => rule != "phony",
      };
      (is_generated && !path.is_empty()).then(|| path.to_string())
    })
    .collect()
}

/// Splits `ninja -t inputs -0` output into paths.
fn split_inputs(text: &str) -> Vec<&str> {
  text.split('\0').filter(|s| !s.is_empty()).collect()
}

/// Roughly how many bytes of targets go on one Ninja command line, kept well
/// under ARG_MAX.
const MAX_ARGS_BYTES: usize = 100_000;

/// Splits `items` into consecutive chunks whose cumulative byte length (plus
/// one separator per item) is at most `max_bytes`; an oversized item gets a
/// chunk of its own.
fn chunk_by_len(items: &[String], max_bytes: usize) -> Vec<&[String]> {
  let mut chunks = Vec::new();
  let (mut start, mut size) = (0, 0);
  for (i, item) in items.iter().enumerate() {
    let cost = item.len() + 1;
    if i > start && size + cost > max_bytes {
      chunks.push(&items[start..i]);
      start = i;
      size = 0;
    }
    size += cost;
  }
  if start < items.len() {
    chunks.push(&items[start..]);
  }
  chunks
}

/// First few arguments plus a count of the rest, for error messages.
fn summarize_args(args: &[&str]) -> String {
  const SHOWN: usize = 5;
  if args.len() <= SHOWN {
    args.join(" ")
  } else {
    format!("{} ... ({} more)", args[..SHOWN].join(" "), args.len() - SHOWN)
  }
}

/// The object file of each entry as Ninja names it: relative to the build
/// directory. Uses `output`, else the argument after `-o`. `output` is resolved
/// against the entry's `directory`: Meson writes it relative to `directory`
/// (the build directory), CMake 4.x writes it absolute, and CMake 3.20 writes
/// none. Objects outside the build directory are dropped.
fn objects(db: &Db, build_dir: &Path) -> Vec<String> {
  let build_dirs = spellings(build_dir);
  let found: BTreeSet<String> = db
    .entries()
    .iter()
    .filter_map(|e| {
      let out = e.get_output()?;
      spellings(&e.directory)
        .iter()
        .find_map(|dir| relative_to_any(&dir.join(&out), &build_dirs))
    })
    .collect();
  found.into_iter().collect()
}

/// `path` as written, plus its canonical form if it exists. The database and
/// CMakeCache.txt may reach the same directory through different symlinks
/// (macOS's `/tmp` is `/private/tmp`), so paths are compared in both forms.
fn spellings(path: &Path) -> Vec<PathBuf> {
  let mut all = vec![path.to_path_buf()];
  all.extend(path.canonicalize().ok());
  all
}

/// `path` relative to the first of `roots` it is under.
fn relative_to_any(path: &Path, roots: &[PathBuf]) -> Option<String> {
  roots
    .iter()
    .find_map(|root| path.strip_prefix(root).ok()?.to_str().map(String::from))
}

#[cfg(test)]
mod tests {
  use super::*;

  const TARGETS: [(&str, &str); 5] = [
    ("gen.h", "CUSTOM_COMMAND"),
    ("x.h", "CUSTOM_COMMAND_DEP"),
    ("lib.o", "CXX_COMPILER__lib_Debug"),
    ("build.ninja", "RERUN_CMAKE"),
    ("all", "phony"),
  ];

  fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| s.to_string()).collect()
  }

  #[test]
  fn generated_outputs_of_custom_commands() {
    assert_eq!(
      generated_outputs(TARGETS.into_iter(), Generated::CustomCommands),
      set(&["gen.h", "x.h"])
    );
  }

  #[test]
  fn generated_outputs_of_any_rule() {
    assert_eq!(
      generated_outputs(TARGETS.into_iter(), Generated::AnyRule),
      set(&["build.ninja", "gen.h", "lib.o", "x.h"])
    );
  }

  fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
  }

  #[test]
  fn chunk_by_len_fills_chunks_up_to_the_limit() {
    // Each item costs its length plus one: 5, 5, 5, 3.
    let items = strings(&["aaaa", "bbbb", "cccc", "dd"]);
    assert_eq!(chunk_by_len(&items, 10), [&items[0..2], &items[2..4]]);
  }

  #[test]
  fn chunk_by_len_gives_an_oversized_item_its_own_chunk() {
    let items = strings(&["a", "bbbbbbbbbbbb", "c"]);
    assert_eq!(
      chunk_by_len(&items, 5),
      [&items[0..1], &items[1..2], &items[2..3]]
    );
  }

  #[test]
  fn chunk_by_len_of_nothing_is_no_chunks() {
    assert!(chunk_by_len(&[], 5).is_empty());
  }

  fn entry(dir: &Path, output: Option<&str>) -> Entry {
    Entry {
      directory: dir.to_path_buf(),
      file: "/src/a.cc".into(),
      arguments: strings(&["cc", "-c", "a.cc"]),
      output: output.map(PathBuf::from),
    }
  }

  fn objects_of(entries: Vec<Entry>, build_dir: &Path) -> Vec<String> {
    objects(&Db::normalize(entries).unwrap(), build_dir)
  }

  #[test]
  fn objects_are_relative_to_the_build_dir() {
    let b = Path::new("/nonexistent/build");
    let entries = vec![
      // CMake 4.x writes absolute outputs.
      entry(b, Some("/nonexistent/build/CMakeFiles/a.dir/a.cc.o")),
      // Relative outputs are relative to the entry's directory.
      entry(b, Some("CMakeFiles/b.dir/b.cc.o")),
    ];
    assert_eq!(
      objects_of(entries, b),
      ["CMakeFiles/a.dir/a.cc.o", "CMakeFiles/b.dir/b.cc.o"]
    );
  }

  #[test]
  fn objects_skip_entries_without_output_or_outside_the_build_dir() {
    let b = Path::new("/nonexistent/build");
    let entries = vec![
      entry(b, None),
      entry(Path::new("/elsewhere"), Some("e.o")),
      entry(b, Some("/elsewhere/f.o")),
    ];
    assert!(objects_of(entries, b).is_empty());
  }

  #[test]
  fn objects_are_sorted_without_duplicates() {
    let b = Path::new("/nonexistent/build");
    let mut other_flags = entry(b, Some("a.o"));
    other_flags.arguments.push("-DX".into());
    let entries =
      vec![entry(b, Some("b.o")), entry(b, Some("a.o")), other_flags];
    assert_eq!(objects_of(entries, b), ["a.o", "b.o"]);
  }

  /// A real build directory and a symlink to it, like macOS's `/tmp` and
  /// `/private/tmp`.
  fn linked_build_dir() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let real = t.path().canonicalize().unwrap().join("build");
    std::fs::create_dir(&real).unwrap();
    let link = t.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    (t, real, link)
  }

  #[test]
  fn objects_match_a_build_dir_reached_through_a_symlink() {
    let (_t, real, link) = linked_build_dir();
    assert_eq!(objects_of(vec![entry(&real, Some("a.o"))], &link), ["a.o"]);
  }

  #[test]
  fn objects_match_entries_reached_through_a_symlink() {
    let (_t, real, link) = linked_build_dir();
    assert_eq!(objects_of(vec![entry(&link, Some("a.o"))], &real), ["a.o"]);
  }
}
