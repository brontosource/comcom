use std::collections::HashSet;
use std::ffi::OsString;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

use crate::Db;
use crate::Entry;

impl Db {
  /// Returns a `Db` consisting of an overapproximation of those compilations
  /// that depend on a file in `files`. That is, if a compilation depends on an
  /// item in `files`, it will be in the returned `Db`. If an entry does not
  /// depend on such a file, no guarantees are provided. Relative paths in
  /// `files` are relative to the current directory.
  pub fn depends_on(mut self, files: impl IntoIterator<Item = PathBuf>) -> Db {
    let files = ChangedFiles::new(files);
    if files.paths.is_empty() {
      return Db(vec![]);
    }

    let total = self.entries().len();
    let counter =
      output::counted("Scanning dependencies", self.entries().len() as u64);
    let results = parallel_dependency_results(self.entries(), &files, &counter);
    if let Some(warning) = summarize(&results) {
      output::warn(&warning);
    }
    let mut keep = results.iter().map(|r| !matches!(r, Ok(false)));
    self.retain(|_| keep.next().unwrap_or(true));
    counter.done_with(format!(
      "Scanned dependencies: {} of {} commands affected",
      output::with_commas(self.entries().len()),
      output::with_commas(total)
    ));
    self
  }
}

#[derive(Debug)]
struct DependencyError(String);

/// The changed files, normalized, and the names of those that no longer exist.
struct ChangedFiles {
  paths: HashSet<PathBuf>,
  deleted_names: HashSet<OsString>,
}

impl ChangedFiles {
  /// `files` with relative paths resolved against the current directory.
  fn new(files: impl IntoIterator<Item = PathBuf>) -> ChangedFiles {
    let paths: HashSet<PathBuf> = files
      .into_iter()
      .map(|f| normalize(&f, Path::new(".")))
      .collect();
    let deleted_names = paths
      .iter()
      .filter(|p| !p.exists())
      .filter_map(|p| p.file_name().map(OsString::from))
      .collect();
    ChangedFiles { paths, deleted_names }
  }

  /// Whether `path`, relative to `base`, may be affected by the changed files:
  /// it is one of them, or it has the name of a deleted one. `-MG` lists a
  /// missing header as it was spelled in the `#include`, not where it was
  /// found, and deleting a header can make the `#include` find another one
  /// with the same name.
  fn affect(&self, path: &Path, base: &Path) -> bool {
    self.paths.contains(&normalize(path, base))
      || path
        .file_name()
        .is_some_and(|n| self.deleted_names.contains(n))
  }
}

/// One warning covering every entry kept because its dependencies are unknown,
/// or `None` if there are none.
fn summarize(results: &[Result<bool, DependencyError>]) -> Option<String> {
  let mut errors = results.iter().filter_map(|r| r.as_ref().err());
  let DependencyError(first) = errors.next()?;
  let others = match errors.count() {
    0 => String::new(),
    n => format!(" (and {n} others)"),
  };
  Some(format!(
    "Could not list the files a compile reads: {first}, so it was kept{others}"
  ))
}

/// The result of [`Entry::depends_on`] for each of `entries`, in order.
/// Compilers run on as many threads as there is parallelism available.
fn parallel_dependency_results(
  entries: &[Entry],
  files: &ChangedFiles,
  counter: &output::Counter,
) -> Vec<Result<bool, DependencyError>> {
  let next = AtomicUsize::new(0);
  let num_workers = std::thread::available_parallelism()
    .map_or(1, |n| n.get())
    .min(entries.len())
    .max(1);
  let mut found: Vec<(usize, Result<bool, DependencyError>)> =
    std::thread::scope(|s| {
      let workers: Vec<_> = (0..num_workers)
        .map(|_| {
          s.spawn(|| {
            let mut local_results = Vec::new();
            loop {
              let i = next.fetch_add(1, Ordering::Relaxed);
              let Some(entry) = entries.get(i) else {
                return local_results;
              };
              local_results.push((i, entry.depends_on(files)));
              counter.inc(1);
            }
          })
        })
        .collect();
      workers
        .into_iter()
        .flat_map(|w| w.join().expect("a dependency thread panicked"))
        .collect()
    });
  found.sort_by_key(|(i, _)| *i);
  found.into_iter().map(|(_, r)| r).collect()
}

impl Entry {
  /// Returns whether the compilation of `self` depends on any of the files
  /// named in `files`, or an error if we were unable to determine.
  fn depends_on(&self, files: &ChangedFiles) -> Result<bool, DependencyError> {
    if files.affect(&self.file, &self.directory) {
      return Ok(true);
    }
    Ok(
      self
        .dependent_files()?
        .iter()
        .any(|f| files.affect(f, &self.directory)),
    )
  }

  /// Every file read by the compilation of `self`, or an error indicating why
  /// they could not be determined.
  fn dependent_files(&self) -> Result<Vec<PathBuf>, DependencyError> {
    let mut command = self.dependency_command()?;

    let shown = format!("`{command:?}` in {}", self.directory.display());

    let output = command
      .output()
      .map_err(|e| DependencyError(format!("{shown} could not run: {e}")))?;

    if !output.status.success() {
      let stderr = String::from_utf8_lossy(&output.stderr);
      let reason = stderr
        .lines()
        .find(|l| !l.trim().is_empty())
        .map_or_else(|| output.status.to_string(), str::to_string);
      return Err(DependencyError(format!("{shown} failed: {reason}")));
    }

    parse_makefile_dependencies(&String::from_utf8_lossy(&output.stdout))
      .map_err(|DependencyError(e)| DependencyError(format!("{shown}: {e}")))
  }

  fn dependency_command(&self) -> Result<Command, DependencyError> {
    /// Flags that change what a compilation produces or already request
    /// dependencies.
    const DROPPED: &[&str] =
      &["-c", "-S", "-E", "-M", "-MM", "-MD", "-MMD", "-MP"];

    /// Flags dropped together with their value, which is either the next
    /// argument or, except for `--output`, joined to the flag (`-ofoo.o`).
    /// Those that name a file must go: `-M` would overwrite it.
    const DROPPED_WITH_VALUE: &[&str] =
      &["-o", "-MF", "-MT", "-MQ", "-MJ", "--output"];

    /// Arguments dropped by prefix: `--output=` and preprocessor pass-throughs
    /// that ask for a dependency file.
    const DROPPED_PREFIXES: &[&str] = &["--output=", "-Wp,-MD,", "-Wp,-MMD,"];

    let mut iter = self.arguments.iter();
    let Some(program) = iter.next() else {
      return Err(DependencyError(format!(
        "the entry for {} has no command",
        self.file.display()
      )));
    };

    let mut args = vec![];
    while let Some(arg) = iter.next() {
      let a = arg.as_str();
      if DROPPED.contains(&a)
        || DROPPED_PREFIXES.iter().any(|p| a.starts_with(p))
      {
        continue;
      }
      if DROPPED_WITH_VALUE.contains(&a) {
        iter.next();
        continue;
      }
      let mut joined =
        DROPPED_WITH_VALUE.iter().filter(|f| !f.starts_with("--"));
      if joined.any(|f| a.starts_with(f)) {
        continue;
      }
      args.push(arg.clone());
    }
    args.extend(["-M".to_string(), "-MG".to_string()]);

    let mut command = Command::new(program);
    command
      .args(args)
      .current_dir(&self.directory)
      .stdin(Stdio::null());
    Ok(command)
  }
}

/// The prerequisites of every rule in `text`, the Make rules `-M` prints.
fn parse_makefile_dependencies(
  text: &str,
) -> Result<Vec<PathBuf>, DependencyError> {
  let text = text.replace("\\\r\n", " ").replace("\\\n", " ");

  let mut found = Vec::new();
  let mut rules = 0;

  for line in text.lines().filter(|l| !l.trim().is_empty()) {
    found.extend(makefile_dependencies(line)?);
    rules += 1;
  }
  if rules == 0 {
    return Err(DependencyError("no Make rule in the output".to_string()));
  }
  Ok(found)
}

/// The prerequisites of the single Make rule `line`.
fn makefile_dependencies(line: &str) -> Result<Vec<PathBuf>, DependencyError> {
  let bytes = line.as_bytes();
  let Some(index) = bytes.iter().enumerate().find_map(|(i, &b)| {
    let ends = bytes.get(i + 1).is_none_or(|n| n.is_ascii_whitespace());
    (b == b':' && ends).then_some(i)
  }) else {
    return Err(DependencyError(format!("not a Make rule: {line}")));
  };

  let line = &line[index + 1..];

  let mut deps = Vec::new();
  let mut dep = String::new();
  let mut chars = line.chars().peekable();
  while let Some(c) = chars.next() {
    match (c, chars.peek()) {
      ('\\', Some(&n)) if n == ' ' || n == '#' => {
        dep.push(n);
        chars.next();
      }
      ('$', Some('$')) => {
        dep.push('$');
        chars.next();
      }
      (c, _) if c.is_whitespace() => {
        if !dep.is_empty() {
          deps.push(std::mem::take(&mut dep).into());
        }
      }
      (c, _) => dep.push(c),
    }
  }
  if !dep.is_empty() {
    deps.push(dep.into());
  }
  Ok(deps)
}

/// `path` resolved against `base`, with the longest prefix that exists
/// canonicalized (so symlinks resolve) and the rest cleaned lexically.
fn normalize(path: &Path, base: &Path) -> PathBuf {
  let path = base.join(path);
  let components: Vec<Component> = path.components().collect();
  for split in (0..=components.len()).rev() {
    let prefix: PathBuf = components[..split].iter().collect();
    let Ok(mut result) = prefix.canonicalize() else {
      continue;
    };
    for c in &components[split..] {
      match c {
        Component::CurDir => {}
        Component::ParentDir => {
          result.pop();
        }
        c => result.push(c),
      }
    }
    return result;
  }
  path
}

#[cfg(test)]
mod tests {
  use std::fs;
  use std::path::Path;
  use std::path::PathBuf;

  use super::*;

  fn touch(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, "").unwrap();
  }

  #[test]
  fn relative_and_absolute_spellings_normalize_alike() {
    let t = tempfile::tempdir().unwrap();
    touch(&t.path().join("a.h"));
    fs::create_dir(t.path().join("x")).unwrap();
    let a = normalize(Path::new("a.h"), t.path());
    assert_eq!(normalize(&t.path().join("x/../a.h"), Path::new("/")), a);
    assert_eq!(normalize(Path::new("./a.h"), t.path()), a);
  }

  #[test]
  fn symlinked_spelling_normalizes_to_the_target() {
    let t = tempfile::tempdir().unwrap();
    touch(&t.path().join("real/a.h"));
    std::os::unix::fs::symlink(t.path().join("real"), t.path().join("link"))
      .unwrap();
    assert_eq!(
      normalize(Path::new("link/a.h"), t.path()),
      normalize(Path::new("real/a.h"), t.path())
    );
  }

  #[test]
  fn missing_file_normalizes_lexically() {
    let t = tempfile::tempdir().unwrap();
    assert_eq!(
      normalize(&t.path().join("gone/../gone.h"), t.path()),
      normalize(&t.path().join("gone.h"), Path::new("/"))
    );
  }

  fn entry(dir: &Path, file: &str, args: &[&str]) -> Entry {
    Entry {
      directory: dir.to_path_buf(),
      file: file.into(),
      arguments: args.iter().map(|s| s.to_string()).collect(),
      output: None,
    }
  }

  /// An entry whose "compiler" is `echo`, so its dependency command prints a
  /// Make rule listing `deps` (followed by the `-M -MG` it was given).
  fn echo_entry(dir: &Path, file: &str, deps: &[&str]) -> Entry {
    let mut args = vec!["/bin/echo", "out.o:"];
    args.extend(deps);
    entry(dir, file, &args)
  }

  fn files(db: &Db) -> Vec<PathBuf> {
    db.entries().iter().map(|e| e.file.clone()).collect()
  }

  #[test]
  fn no_files_gives_empty_db() {
    let t = tempfile::tempdir().unwrap();
    let db = Db(vec![echo_entry(t.path(), "a.c", &["a.c"])]);
    assert!(db.depends_on([]).is_empty());
  }

  #[test]
  fn direct_hit_is_kept() {
    let t = tempfile::tempdir().unwrap();
    touch(&t.path().join("a.c"));
    let e = echo_entry(t.path(), "a.c", &[]);
    assert_eq!(
      e.depends_on(&ChangedFiles::new([t.path().join("a.c")]))
        .unwrap(),
      true
    );
  }

  #[test]
  fn transitive_hit_is_kept_and_miss_is_dropped() {
    let t = tempfile::tempdir().unwrap();
    touch(&t.path().join("inc/b.h"));
    let db = Db(vec![
      echo_entry(t.path(), "a.c", &["a.c", "inc/b.h"]),
      echo_entry(t.path(), "c.c", &["c.c", "inc/d.h"]),
    ]);
    assert_eq!(
      files(&db.depends_on([t.path().join("inc/b.h")])),
      [PathBuf::from("a.c")]
    );
  }

  #[test]
  fn deleted_header_found_through_include_path_is_kept() {
    // With `-Iinc`, `#include "foo.h"` for a deleted inc/foo.h makes `-MG`
    // list it as written: `foo.h`, which resolves to build/foo.h.
    let t = tempfile::tempdir().unwrap();
    fs::create_dir(t.path().join("build")).unwrap();
    let db = Db(vec![echo_entry(
      &t.path().join("build"),
      "../a.c",
      &["../a.c", "foo.h"],
    )]);
    assert_eq!(
      files(&db.depends_on([t.path().join("inc/foo.h")])),
      [PathBuf::from("../a.c")]
    );
  }

  #[test]
  fn header_shadowed_by_a_deleted_one_is_kept() {
    // Deleting src/config.h makes `#include "config.h"` find
    // include/config.h, which exists; the compile still changed.
    let t = tempfile::tempdir().unwrap();
    touch(&t.path().join("include/config.h"));
    let db =
      Db(vec![echo_entry(t.path(), "a.c", &["a.c", "include/config.h"])]);
    assert_eq!(
      files(&db.depends_on([t.path().join("src/config.h")])),
      [PathBuf::from("a.c")]
    );
  }

  #[test]
  fn existing_changed_file_does_not_match_by_name() {
    let t = tempfile::tempdir().unwrap();
    touch(&t.path().join("a.h"));
    touch(&t.path().join("other/a.h"));
    let db = Db(vec![echo_entry(t.path(), "b.c", &["b.c", "other/a.h"])]);
    assert!(db.depends_on([t.path().join("a.h")]).is_empty());
  }

  #[test]
  fn failure_keeps_entry() {
    let t = tempfile::tempdir().unwrap();
    let db = Db(vec![entry(t.path(), "a.c", &["/nonexistent/cc", "a.c"])]);
    assert_eq!(
      files(&db.depends_on([t.path().join("b.h")])),
      [PathBuf::from("a.c")]
    );
  }

  #[test]
  fn failures_are_summarized() {
    let e = |s: &str| Err(DependencyError(s.to_string()));
    assert_eq!(summarize(&[Ok(true), Ok(false)]), None);
    assert_eq!(
      summarize(&[e("x failed"), Ok(false), e("y failed"), e("z failed")])
        .unwrap(),
      "Could not list the files a compile reads: x failed, so it was kept \
       (and 2 others)"
    );
  }

  fn rw(args: &[&str]) -> Vec<String> {
    let command = entry(Path::new("/"), "a.c", args)
      .dependency_command()
      .unwrap();
    std::iter::once(command.get_program())
      .chain(command.get_args())
      .map(|a| a.to_string_lossy().into_owned())
      .collect()
  }

  #[test]
  fn strips_output_and_mode_flags_and_appends_m_mg() {
    assert_eq!(
      rw(&["cc", "-c", "a.c", "-o", "a.o", "-Iinc", "-DX=1"]),
      ["cc", "a.c", "-Iinc", "-DX=1", "-M", "-MG"]
    );
  }

  #[test]
  fn strips_existing_dependency_flags() {
    assert_eq!(
      rw(&[
        "cc", "-MD", "-MMD", "-MP", "-MF", "a.d", "-MT", "t", "-MQ", "q", "-M",
        "-MM", "-S", "-E", "a.c"
      ]),
      ["cc", "a.c", "-M", "-MG"]
    );
  }

  #[test]
  fn strips_joined_forms() {
    assert_eq!(
      rw(&[
        "cc",
        "-ofoo.o",
        "-MFfoo.d",
        "-MTt",
        "-MQq",
        "-Wp,-MD,foo.d",
        "-Wp,-MMD,bar.d",
        "a.c"
      ]),
      ["cc", "a.c", "-M", "-MG"]
    );
  }

  #[test]
  fn keeps_lookalikes() {
    // `-Wp,` with other options, and flags that merely start with the same
    // letters as stripped ones.
    assert_eq!(
      rw(&["cc", "-Wp,-DFOO", "-march=native", "-O2", "--outputs", "a.c"]),
      [
        "cc",
        "-Wp,-DFOO",
        "-march=native",
        "-O2",
        "--outputs",
        "a.c",
        "-M",
        "-MG"
      ]
    );
  }

  #[test]
  fn strips_flags_that_write_files() {
    // Left in, `-M` would write its rule over the object file, and `-MJ` would
    // rewrite the build's compilation database fragment.
    assert_eq!(
      rw(&[
        "cc",
        "--output",
        "a.o",
        "--output=b.o",
        "-MJ",
        "a.json",
        "-MJb.json",
        "a.c"
      ]),
      ["cc", "a.c", "-M", "-MG"]
    );
  }

  #[test]
  fn empty_command_is_an_error() {
    assert!(entry(Path::new("/"), "a.c", &[])
      .dependency_command()
      .is_err());
  }

  fn paths(items: &[&str]) -> Vec<PathBuf> {
    items.iter().map(PathBuf::from).collect()
  }

  fn prerequisites(text: &str) -> Result<Vec<PathBuf>, String> {
    parse_makefile_dependencies(text).map_err(|DependencyError(e)| e)
  }

  #[test]
  fn single_line() {
    assert_eq!(
      prerequisites("a.o: a.c b.h\n").unwrap(),
      paths(&["a.c", "b.h"])
    );
  }

  #[test]
  fn continuations() {
    assert_eq!(
      prerequisites("a.o: a.c \\\n  inc/b.h \\\n  /usr/include/c.h\n").unwrap(),
      paths(&["a.c", "inc/b.h", "/usr/include/c.h"])
    );
  }

  #[test]
  fn escaped_space() {
    assert_eq!(
      prerequisites("a.o: my\\ dir/a.h x\\#y.h $$z.h\n").unwrap(),
      paths(&["my dir/a.h", "x#y.h", "$z.h"])
    );
  }

  #[test]
  fn colon_inside_a_path_does_not_end_the_targets() {
    // Only a colon followed by whitespace or the end of the line does.
    assert_eq!(prerequisites("a.o: c:/x.h\n").unwrap(), paths(&["c:/x.h"]));
  }

  #[test]
  fn several_rules_are_concatenated() {
    assert_eq!(prerequisites("a.o: a.c\nb.h:\n").unwrap(), paths(&["a.c"]));
  }

  #[test]
  fn empty_output_is_an_error() {
    assert!(prerequisites("").is_err());
  }

  #[test]
  fn missing_colon_is_an_error() {
    assert!(prerequisites("a.o a.c\n").is_err());
  }
}
