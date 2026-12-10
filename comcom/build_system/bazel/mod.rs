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
    let db = Db::normalize(self.aquery()?.compile_commands(&root))?;
    link_external(&root)?;
    if self.build_deps {
      self.build_compilation_inputs()?;
    }
    Ok(db)
  }
}

impl Bazel {
  fn workspace_root(&self) -> Result<PathBuf> {
    let out = output(self.command("info").arg("workspace"), "bazel info")?;
    let root = String::from_utf8(out).into_diagnostic()?;
    Ok(PathBuf::from(root.trim_end()))
  }

  fn command(&self, subcommand: &str) -> Command {
    let mut cmd = Command::new(&self.bazel);
    cmd.args(["--quiet", subcommand]).stdin(Stdio::null());
    cmd
  }

  fn aquery(&self) -> Result<ActionGraph> {
    let mut cmd = self.command("aquery");
    cmd
      .arg(aquery_expression(&self.patterns))
      .args(["--output=jsonproto", "--include_artifacts=false"])
      .args(self.flags());
    let out = output(&mut cmd, "bazel aquery")?;
    serde_json::from_slice(&out)
      .into_diagnostic()
      .context("While parsing the output of `bazel aquery`")
  }

  /// Builds the generated files (such as headers) the compiles need.
  fn build_compilation_inputs(&self) -> Result<()> {
    let mut cmd = self.command("build");
    // Despite the name of this flag value, it's tested upstream, widely relied
    // upon, and unlikely to change. Thanks, Hyrum!
    cmd
      .arg("--output_groups=compilation_prerequisites_INTERNAL_")
      .args(self.flags())
      .arg("--")
      .args(&self.patterns)
      // Keeps comcom's own stdout empty.
      .stdout(std::io::stderr());
    let status = cmd
      .status()
      .into_diagnostic()
      .with_context(|| format!("Failed to run {}", self.bazel.display()))?;
    if !status.success() {
      bail!("Bazel build failed ({})", crate::exit::describe(status));
    }
    Ok(())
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

/// Runs `cmd`, with its stderr shown, and returns its stdout.
fn output(cmd: &mut Command, name: &str) -> Result<Vec<u8>> {
  let out = cmd
    .stderr(Stdio::inherit())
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
