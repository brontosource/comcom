//! The Bazel backend: asks `bazel aquery` for the compilation actions of the
//! requested targets and their dependencies in the main repository, without
//! building anything (unless `build_deps` is set).

use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;

use db::Db;
use miette::bail;
use miette::Context;
use miette::IntoDiagnostic;
use miette::Result;
use output::Streams;
use output::ToolStep;

use crate::run::run_build;
use crate::run::tool_name;
use crate::BuildSystem;

mod action_graph;
use action_graph::ActionGraph;

pub struct Bazel {
  pub bazel: PathBuf,
  /// Target patterns, applied in order; those starting with `-` exclude.
  pub patterns: Vec<String>,
  pub build_deps: bool,
  /// Extra arguments for every `bazel` command run.
  pub extra_args: Vec<String>,
}

/// Files whose presence marks the root of a Bazel workspace.
const WORKSPACE_MARKERS: [&str; 4] =
  ["MODULE.bazel", "REPO.bazel", "WORKSPACE.bazel", "WORKSPACE"];

/// Features turned off for every compile, in both target and exec
/// configurations.
///
/// Param files hide the arguments until a build writes them. `layering_check`
/// names module maps absent until a build writes them.
const DISABLED_FEATURES: &[&str] = &["-compiler_param_file", "-layering_check"];

impl BuildSystem for Bazel {
  fn exists_in(root: &Path) -> bool {
    WORKSPACE_MARKERS.iter().any(|m| root.join(m).is_file())
  }

  fn summary(&self, _root: &Path) -> output::BuildSummary {
    output::BuildSummary {
      tool: "bazel",
      subject: self.patterns.join(" "),
    }
  }

  fn generate(&self) -> Result<Db> {
    let root = self.workspace_root()?;
    let commands = self.aquery()?.compile_commands(&root);
    let step = output::step(format!(
      "Normalizing {} commands",
      output::with_commas(commands.len())
    ));
    let db = step.finish(Db::normalize(commands))?;
    link_external(&root)?;
    if self.build_deps {
      self.build_compilation_inputs()?;
    }
    Ok(db)
  }
}

impl Bazel {
  fn workspace_root(&self) -> Result<PathBuf> {
    let step = self.start("Finding the workspace")?;
    let out =
      output(&step, self.command("info").arg("workspace"), "bazel info");
    let root = step.finish(out)?;
    let root = String::from_utf8(root).into_diagnostic()?;
    Ok(PathBuf::from(root.trim_end()))
  }

  /// Starts a step showing `message` for running Bazel.
  fn start(&self, message: &str) -> Result<ToolStep> {
    ToolStep::start(message, &tool_name(&self.bazel, "bazel"))
  }

  fn command(&self, subcommand: &str) -> Command {
    let mut cmd = Command::new(&self.bazel);
    cmd.args(["--quiet", subcommand]).stdin(Stdio::null());
    cmd
  }

  fn aquery(&self) -> Result<ActionGraph> {
    let step = self.start("Querying compile actions (bazel aquery)")?;
    let out = output(
      &step,
      self
        .command("aquery")
        .arg(aquery_expression(&self.patterns))
        .args(["--output=jsonproto", "--include_artifacts=false"])
        .args(self.flags()),
      "bazel aquery",
    );
    let out = step.finish(out)?;
    serde_json::from_slice(&out)
      .into_diagnostic()
      .context("While parsing the output of `bazel aquery`")
  }

  /// Builds the generated files (such as headers) the compiles need.
  fn build_compilation_inputs(&self) -> Result<()> {
    let step = self.start("Building generated headers")?;
    // Despite the name of this flag value, it's tested upstream, widely relied
    // upon, and unlikely to change. Thanks, Hyrum!
    let r = run_build(
      &step,
      self
        .command("build")
        .arg("--output_groups=compilation_prerequisites_INTERNAL_")
        .args(self.flags())
        .arg("--")
        .args(&self.patterns),
      "Bazel",
    );
    step.finish(r)
  }

  /// Flags that make the commands visible to `aquery`, then the user's.
  fn flags(&self) -> impl Iterator<Item = String> + '_ {
    DISABLED_FEATURES
      .iter()
      .map(|f| format!("--features={f}"))
      .chain(
        DISABLED_FEATURES
          .iter()
          .map(|f| format!("--host_features={f}")),
      )
      .chain(self.extra_args.iter().cloned())
  }
}

/// The compile actions of the targets `patterns` select (as `bazel build`
/// would), and of their dependencies, in the main repository.
fn aquery_expression(patterns: &[String]) -> String {
  // Query's `+` and `-` are left-associative, so applying them in order
  // matches `bazel build`. Exclusions before any inclusion exclude nothing.
  let mut targets = String::new();
  for pattern in patterns {
    match pattern.strip_prefix('-') {
      Some(p) if !targets.is_empty() => {
        targets += &format!(" - {}", quote(p));
      }
      Some(_) => {}
      None if targets.is_empty() => targets = quote(pattern),
      None => targets += &format!(" + {}", quote(pattern)),
    }
  }
  if targets.is_empty() {
    targets = "set()".to_string();
  }
  format!("mnemonic('CppCompile', filter('^(//|@//)', deps({targets})))")
}

/// `pattern` as a query word. Target patterns never contain `"`.
fn quote(pattern: &str) -> String {
  format!("\"{pattern}\"")
}

/// Runs `cmd`, with its stderr set up by `step`, and returns its stdout.
/// The caller owns `cmd` and should drop it before finishing `step`.
fn output(step: &ToolStep, cmd: &mut Command, name: &str) -> Result<Vec<u8>> {
  step.attach(cmd, Streams::StderrOnly)?;
  // `output` pipes only the streams not already set, so stderr stays as
  // `step` set it up.
  let out = cmd
    .stdout(Stdio::piped())
    .output()
    .into_diagnostic()
    .with_context(|| {
      format!("Failed to run {}", Path::new(cmd.get_program()).display())
    })?;
  if !out.status.success() {
    bail!("`{name}` failed ({})", crate::exit::describe(out.status));
  }
  Ok(out.stdout)
}

const EXTERNAL_LINK: &str = "external";
const EXTERNAL_TARGET: &str = "bazel-out/../../../external";

/// Links `external` in `root` to the output base's, unless something is
/// already there.
fn link_external(root: &Path) -> Result<()> {
  let link = root.join(EXTERNAL_LINK);
  if link.symlink_metadata().is_ok() {
    return Ok(());
  }
  std::os::unix::fs::symlink(EXTERNAL_TARGET, &link)
    .into_diagnostic()
    .with_context(|| format!("While linking {}", link.display()))
}

#[cfg(test)]
mod tests {
  use std::fs;

  use super::*;

  #[test]
  fn exists_with_any_workspace_marker() {
    for marker in WORKSPACE_MARKERS {
      let t = tempfile::tempdir().unwrap();
      fs::write(t.path().join(marker), "").unwrap();
      assert!(Bazel::exists_in(t.path()), "{marker}");
    }
  }

  #[test]
  fn does_not_exist_without_marker() {
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("BUILD.bazel"), "").unwrap();
    // A directory named like a marker is not a marker.
    fs::create_dir(t.path().join("WORKSPACE")).unwrap();
    assert!(!Bazel::exists_in(t.path()));
  }

  fn bazel(patterns: &[&str]) -> Bazel {
    Bazel {
      bazel: PathBuf::from("bazel"),
      patterns: patterns.iter().map(|p| p.to_string()).collect(),
      build_deps: false,
      extra_args: Vec::new(),
    }
  }

  #[test]
  fn summary_for_default_patterns() {
    // `comcom bazel` fills in `//...` when given no patterns.
    let summary = bazel(&["//..."]).summary(Path::new("."));
    assert_eq!(summary.tool, "bazel");
    assert_eq!(summary.subject, "//...");
  }

  #[test]
  fn summary_joins_patterns() {
    let summary = bazel(&["//a/...", "-//a/b"]).summary(Path::new("."));
    assert_eq!(summary.subject, "//a/... -//a/b");
  }

  fn expression(patterns: &[&str]) -> String {
    let patterns: Vec<String> =
      patterns.iter().map(|p| p.to_string()).collect();
    aquery_expression(&patterns)
  }

  #[test]
  fn expression_applies_patterns_in_order() {
    assert_eq!(
      expression(&["//...", "-//nocc/...", "@r//x"]),
      r#"mnemonic('CppCompile', filter('^(//|@//)', deps("//..." - "//nocc/..." + "@r//x")))"#
    );
  }

  #[test]
  fn leading_exclusions_exclude_nothing() {
    assert_eq!(
      expression(&["-//a", "//b"]),
      r#"mnemonic('CppCompile', filter('^(//|@//)', deps("//b")))"#
    );
    assert_eq!(
      expression(&["-//a"]),
      "mnemonic('CppCompile', filter('^(//|@//)', deps(set())))"
    );
  }

  /// A `Bazel` running the fake `bazel` script `name` in testdata.
  fn fake(name: &str) -> Bazel {
    Bazel {
      bazel: crate::testdata("bazel/testdata").join(name),
      patterns: Vec::new(),
      build_deps: false,
      extra_args: Vec::new(),
    }
  }

  #[test]
  fn workspace_root_reads_stdout_only() {
    let root = fake("fake_bazel.sh").workspace_root().unwrap();
    assert_eq!(root, Path::new("/fake/workspace"));
  }

  #[test]
  fn failing_bazel_stderr_is_in_the_error() {
    let err = fake("failing_bazel.sh").workspace_root().unwrap_err();
    let err = format!("{err:?}");
    assert!(err.contains("`bazel info` failed"), "{err}");
    assert!(err.contains("ERROR: fake bazel failure"), "{err}");
    // Only stderr goes to the log; stdout is the command's data.
    assert!(!err.contains("fake stdout data"), "{err}");
    assert!(err.contains("Full output:"), "{err}");
  }

  #[test]
  fn existing_external_is_kept() {
    let t = tempfile::tempdir().unwrap();
    fs::create_dir(t.path().join("external")).unwrap();
    link_external(t.path()).unwrap();
    assert!(t.path().join("external").is_dir());
  }

  #[test]
  fn external_links_into_the_output_base() {
    let t = tempfile::tempdir().unwrap();
    link_external(t.path()).unwrap();
    assert_eq!(
      fs::read_link(t.path().join("external")).unwrap(),
      Path::new(EXTERNAL_TARGET)
    );
  }
}
