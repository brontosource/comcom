//! Recognizes compiles among command lines: which programs are compilers or
//! compiler wrappers, and the compile command for each source a compiler
//! command builds.

use std::path::Path;
use std::path::PathBuf;

use db::Entry;

use crate::warnings::Warnings;

/// The compile commands found in a build, and why they might be incomplete.
#[derive(Debug, Default, PartialEq)]
pub struct Analysis {
  pub entries: Vec<Entry>,
  pub warnings: Warnings,
}

/// The compile commands among `commands`, each a build step as a build tool
/// such as Ninja describes it: the command, its directory, its first input as
/// `file` and its output. Notes the steps that build a source but were not
/// recognized as compiles. A wrapper such as `ccache` is dropped from the
/// commands that use one.
pub fn analyze_commands(commands: Vec<Entry>) -> Analysis {
  let mut analysis = Analysis::default();
  let mut unrecognized = Vec::new();
  for command in commands {
    let mut found = command_compiles(&command.arguments, &command.directory);
    if found.is_empty() {
      if is_source(&command.file) {
        unrecognized.push(command);
      }
      continue;
    }
    // The build tool knows the output even when the compiler is not told it
    // with `-o`.
    if let [only] = found.as_mut_slice() {
      if only.output.is_none() {
        only.output = command.output;
      }
    }
    analysis.entries.extend(found);
  }
  if let [first, rest @ ..] = unrecognized.as_slice() {
    let others = match rest.len() {
      0 => String::new(),
      1 => " (and 1 other)".to_string(),
      n => format!(" (and {n} others)"),
    };
    analysis.warnings.push(format!(
      "`{}` in {} builds {} but comcom does not recognize it as a compile, \
       so it is left out{others}",
      first.arguments.join(" "),
      first.directory.display(),
      first.file.display(),
    ));
  }
  analysis
}

/// The entries for the command `argv` run in `cwd` when it runs a compiler,
/// directly or through a wrapper such as `ccache`; none otherwise.
fn command_compiles(argv: &[String], cwd: &Path) -> Vec<Entry> {
  let command = match kind(argv, None) {
    Kind::Compiler => Some(argv),
    Kind::Wrapper => wrapped(argv),
    Kind::Stage | Kind::Other => None,
  };
  match command.map(|c| compile(c, cwd)) {
    Some(Compile::Entries(entries)) => entries,
    _ => Vec::new(),
  }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
  /// A compiler driver, such as `gcc` or `clang`.
  Compiler,
  /// A compiler wrapper such as `ccache`. It may produce the output without
  /// running a compiler, so its own command is the one to record.
  Wrapper,
  /// A stage a compiler driver runs, such as GCC's `cc1` or `clang -cc1`.
  Stage,
  Other,
}

const WRAPPERS: &[&str] =
  &["ccache", "sccache", "distcc", "icecc", "buildcache"];
const STAGES: &[&str] = &["cc1", "cc1plus", "cc1obj", "cc1objplus"];
/// Compiler drivers. Besides the usual ones, these include Clang-based drivers
/// that some vendors ship under names of their own.
const COMPILERS: &[&str] = &[
  "gcc",
  "g++",
  "cc",
  "c++",
  "clang",
  "clang++",
  "icx",
  "icpx",
  "armclang",
  "amdclang",
  "amdclang++",
  "xlclang++",
];

/// What the program run by `argv` is. `exe` is the executable actually run,
/// with symlinks resolved, when it is known; a wrapper such as `ccache`
/// installed under a compiler's name is recognized only by it.
pub(crate) fn kind(argv: &[String], exe: Option<&Path>) -> Kind {
  let arg0 = argv.first().map_or("", |a| file_name(Path::new(a)));
  let exe = exe.map_or(arg0, file_name);
  if WRAPPERS.contains(&exe) || WRAPPERS.contains(&arg0) {
    Kind::Wrapper
  } else if STAGES.contains(&exe) {
    Kind::Stage
  } else if is_compiler(exe) || is_compiler(arg0) {
    match argv.get(1).map(String::as_str) {
      Some("-cc1" | "-cc1as") => Kind::Stage,
      _ => Kind::Compiler,
    }
  } else {
    Kind::Other
  }
}

pub(crate) fn file_name(path: &Path) -> &str {
  path.file_name().and_then(|n| n.to_str()).unwrap_or("")
}

/// Whether `name` names a C or C++ compiler driver, possibly with a target
/// prefix (`aarch64-linux-gnu-gcc`) or a version suffix (`clang-19`).
pub(crate) fn is_compiler(name: &str) -> bool {
  let name = match name.rsplit_once('-') {
    Some((base, version))
      if !version.is_empty()
        && version.chars().all(|c| c.is_ascii_digit() || c == '.') =>
    {
      base
    }
    _ => name,
  };
  COMPILERS.iter().any(|c| {
    name == *c
      || name
        .strip_suffix(c)
        .is_some_and(|prefix| prefix.ends_with('-'))
  })
}

/// The compile command a wrapper runs: its own arguments when it is installed
/// under the compiler's name, else the arguments after its name. `None` for
/// the wrapper's own commands, such as `ccache -s`.
pub(crate) fn wrapped(argv: &[String]) -> Option<&[String]> {
  let arg0 = argv.first().map_or("", |a| file_name(Path::new(a)));
  if !WRAPPERS.contains(&arg0) {
    return Some(argv);
  }
  let rest = &argv[1..];
  match rest.first() {
    Some(first) if !first.starts_with('-') => Some(rest),
    _ => None,
  }
}

pub(crate) enum Compile {
  Entries(Vec<Entry>),
  /// Some arguments are in a response file, so the sources are unknown.
  ResponseFile,
  None,
}

/// Options whose value is the next argument.
const TAKES_VALUE: &[&str] = &[
  "-o",
  "-I",
  "-D",
  "-U",
  "-include",
  "-imacros",
  "-isystem",
  "-iquote",
  "-idirafter",
  "-iprefix",
  "-iwithprefix",
  "-iwithprefixbefore",
  "-isysroot",
  "-imultilib",
  "-MF",
  "-MT",
  "-MQ",
  "-MJ",
  "-Xclang",
  "-Xlinker",
  "-Xpreprocessor",
  "-Xassembler",
  "-mllvm",
  "-L",
  "-l",
  "-T",
  "-u",
  "-e",
  "-z",
  "-B",
  "-F",
  "-arch",
  "-target",
  "-framework",
  "-aux-info",
  "-dumpbase",
  "-dumpdir",
  "--param",
  "--sysroot",
];

/// Options after which the compiler does not compile.
const NO_COMPILE: [&str; 4] = ["-E", "-M", "-MM", "-fsyntax-only"];

const SOURCE_EXTENSIONS: [&str; 10] =
  ["c", "cc", "cp", "cpp", "CPP", "cxx", "c++", "C", "m", "mm"];
const SOURCE_LANGUAGES: [&str; 4] =
  ["c", "c++", "objective-c", "objective-c++"];

/// Whether `path` names a C, C++ or Objective-C source file, by its extension.
fn is_source(path: &Path) -> bool {
  path
    .extension()
    .and_then(|x| x.to_str())
    .is_some_and(|x| SOURCE_EXTENSIONS.contains(&x))
}

/// The entries for the compiler command `argv` run in `cwd`: one per source,
/// each with the other sources left out of its arguments.
pub(crate) fn compile(argv: &[String], cwd: &Path) -> Compile {
  let mut sources = Vec::new();
  let mut output = None;
  let mut compile_only = false;
  let mut response_file = false;
  // The language set by `-x`: `None` before any, or after `-x none`.
  let mut language: Option<&str> = None;
  let mut i = 1;
  while i < argv.len() {
    let arg = argv[i].as_str();
    if NO_COMPILE.contains(&arg) {
      return Compile::None;
    }
    if arg == "-x" {
      language = argv.get(i + 1).map(String::as_str).filter(|l| *l != "none");
      i += 2;
      continue;
    }
    if TAKES_VALUE.contains(&arg) {
      if arg == "-o" {
        output = argv.get(i + 1);
      }
      i += 2;
      continue;
    }
    if arg == "-c" || arg == "-S" {
      compile_only = true;
    } else if arg.starts_with('@') {
      response_file = true;
    } else if !arg.starts_with('-') {
      let is_source = match language {
        Some(l) => SOURCE_LANGUAGES.contains(&l),
        None => is_source(Path::new(arg)),
      };
      if is_source {
        sources.push(i);
      }
    }
    i += 1;
  }
  if sources.is_empty() && response_file {
    return Compile::ResponseFile;
  }
  let output = output
    .filter(|_| compile_only && sources.len() == 1)
    .map(PathBuf::from);
  Compile::Entries(
    sources
      .iter()
      .map(|&s| Entry {
        directory: cwd.to_path_buf(),
        file: PathBuf::from(&argv[s]),
        arguments: argv
          .iter()
          .enumerate()
          .filter(|(j, _)| *j == s || !sources.contains(j))
          .map(|(_, a)| a.clone())
          .collect(),
        output: output.clone(),
      })
      .collect(),
  )
}

#[cfg(test)]
mod tests {
  use std::path::PathBuf;

  use super::*;

  fn entry(file: &str, args: &[&str], output: Option<&str>) -> Entry {
    Entry {
      directory: PathBuf::from("/src"),
      file: PathBuf::from(file),
      arguments: args.iter().map(|s| s.to_string()).collect(),
      output: output.map(PathBuf::from),
    }
  }

  fn argv(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| s.to_string()).collect()
  }

  #[test]
  fn command_compiles_of_a_compiler() {
    let args = ["cc", "-c", "a.c", "-o", "a.o"];
    assert_eq!(
      command_compiles(&argv(&args), Path::new("/src")),
      [entry("a.c", &args, Some("a.o"))]
    );
  }

  #[test]
  fn command_compiles_of_a_wrapper_drop_it() {
    assert_eq!(
      command_compiles(
        &argv(&["ccache", "c++", "-c", "a.cc"]),
        Path::new("/src")
      ),
      [entry("a.cc", &["c++", "-c", "a.cc"], None)]
    );
  }

  #[test]
  fn command_compiles_of_other_commands_are_none() {
    for args in [
      &["cc", "a.o", "-o", "prog"][..],
      &["touch", "build.ninja"],
      &["sh", "-c", "cc -c a.c"],
      &["ccache", "-s"],
      &["clang", "-cc1", "a.c"],
      &[],
    ] {
      assert!(
        command_compiles(&argv(args), Path::new("/src")).is_empty(),
        "{args:?}"
      );
    }
  }

  #[test]
  fn analyze_commands_keeps_only_compiles() {
    let a = analyze_commands(vec![
      entry("a.c", &["cc", "-c", "a.c", "-o", "a.o"], Some("a.o")),
      entry("a.o", &["cc", "a.o", "-o", "prog"], Some("prog")),
      entry("build.in", &["touch", "build.ninja"], Some("build.ninja")),
    ]);
    assert_eq!(
      a.entries,
      [entry("a.c", &["cc", "-c", "a.c", "-o", "a.o"], Some("a.o"))]
    );
    assert!(a.warnings.is_empty(), "{:?}", a.warnings);
  }

  #[test]
  fn analyze_commands_drops_a_wrapper() {
    let a = analyze_commands(vec![entry(
      "a.cc",
      &["ccache", "c++", "-c", "a.cc", "-o", "a.o"],
      Some("a.o"),
    )]);
    assert_eq!(
      a.entries,
      [entry("a.cc", &["c++", "-c", "a.cc", "-o", "a.o"], Some("a.o"))]
    );
  }

  #[test]
  fn analyze_commands_takes_the_output_from_the_build_tool() {
    let a =
      analyze_commands(vec![entry("a.c", &["cc", "-c", "a.c"], Some("a.o"))]);
    assert_eq!(a.entries, [entry("a.c", &["cc", "-c", "a.c"], Some("a.o"))]);
  }

  #[test]
  fn analyze_commands_warns_of_unrecognized_compiles() {
    let a = analyze_commands(vec![
      entry("a.c", &["mycc", "a.c"], None),
      entry("b.c", &["mycc", "b.c"], None),
      entry("c.c", &["mycc", "c.c"], None),
      entry("d.txt", &["cp", "d.txt", "e.txt"], None),
    ]);
    assert!(a.entries.is_empty());
    assert_eq!(
      a.warnings.in_order(),
      ["`mycc a.c` in /src builds a.c but comcom does not recognize it as a \
        compile, so it is left out (and 2 others)"]
    );
  }
}
