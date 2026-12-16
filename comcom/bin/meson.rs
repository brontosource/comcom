use std::path::Path;
use std::path::PathBuf;

use build_system::meson;
use build_system::meson::Meson;
use build_system::BuildSystem;
use miette::bail;
use miette::miette;
use miette::Context;
use miette::IntoDiagnostic;
use miette::Result;

use crate::common::candidate_build_dirs;
use crate::common::current_dir;
use crate::common::find_ninja;
use crate::common::CommonArgs;

#[derive(clap::Args)]
pub(crate) struct Args {
  #[command(flatten)]
  pub(crate) common: CommonArgs,

  /// The build directory (default: the one configured for this project).
  pub(crate) build_dir: Option<PathBuf>,
  /// The ninja binary (default: $COMCOM_NINJA, else ninja, else ninja-build).
  #[arg(long)]
  pub(crate) ninja: Option<PathBuf>,
}

impl Args {
  /// The arguments of a bare `comcom meson`, with `common` flags.
  pub(crate) fn with_defaults(common: CommonArgs) -> Args {
    Args { common, build_dir: None, ninja: None }
  }

  pub(crate) fn build_system(&self) -> Result<Box<dyn BuildSystem>> {
    let build_dir = find_build_dir(&current_dir()?, self.build_dir.as_deref())?;
    Ok(Box::new(Meson {
      ninja: find_ninja(self.ninja.as_deref())?,
      build_dir,
      build_deps: self.common.build_deps,
    }))
  }
}

/// The Meson build directory to use: `explicit` (relative to `root`) if given,
/// wherever it is, else the one build directory configured for the source
/// tree `root`. Directories whose `meson-info.json` cannot be read are
/// skipped.
fn find_build_dir(root: &Path, explicit: Option<&Path>) -> Result<PathBuf> {
  if let Some(explicit) = explicit {
    let dir = root.join(explicit);
    if !meson::is_build_dir(&dir) {
      bail!(
        "{} is not a configured Meson build directory (no \
         meson-info/meson-info.json)",
        dir.display()
      );
    }
    return Ok(dir);
  }
  let want = root
    .canonicalize()
    .into_diagnostic()
    .with_context(|| format!("resolving {}", root.display()))?;
  let mut found: Vec<PathBuf> = candidate_build_dirs(root)
    .into_iter()
    .filter(|c| {
      meson::source_dir(c)
        .is_ok_and(|s| s.canonicalize().is_ok_and(|s| s == want))
    })
    .collect();
  match found.len() {
    0 => Err(miette!(
      "no configured Meson build directory found in {}; configure one with \
       `meson setup build` or pass its path",
      root.display()
    )),
    1 => Ok(found.remove(0)),
    _ => {
      let rel: Vec<String> = found
        .iter()
        .map(|p| p.strip_prefix(root).unwrap_or(p).display().to_string())
        .collect();
      Err(miette!(
        "found several configured Meson build directories:\n  {}\npass one, \
         e.g. `comcom meson {}`",
        rel.join("\n  "),
        rel[0]
      ))
    }
  }
}

#[cfg(test)]
mod tests {
  use std::fs;

  use super::*;
  use crate::cli::Cli;
  use crate::cli::Cmd;

  /// Makes `dir` look like a Meson build directory configured for `source`.
  fn fake_meson(dir: &Path, source: &Path) {
    fs::create_dir_all(dir.join("meson-info")).unwrap();
    fs::write(
      dir.join("meson-info/meson-info.json"),
      format!(
        r#"{{"directories": {{"source": "{}", "build": "{}"}}}}"#,
        source.display(),
        dir.display()
      ),
    )
    .unwrap();
  }

  fn root() -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let r = t.path().canonicalize().unwrap();
    (t, r)
  }

  fn err(r: Result<PathBuf>) -> String {
    format!("{:#}", r.unwrap_err())
  }

  fn parse(args: &[&str]) -> Args {
    match Cli::try_parse(args).unwrap_or_else(|e| panic!("{args:?}: {e}")) {
      Cli { cmd: Some(Cmd::Meson(a)), .. } => a,
      _ => panic!("not meson"),
    }
  }

  #[test]
  fn meson_args() {
    let a = parse(&[
      "comcom",
      "meson",
      "build",
      "--ninja",
      "/opt/ninja",
      "--build-deps",
      "-o",
      "x.json",
    ]);
    assert_eq!(a.build_dir, Some(PathBuf::from("build")));
    assert_eq!(a.ninja, Some(PathBuf::from("/opt/ninja")));
    assert!(a.common.build_deps);
    assert_eq!(a.common.output, Some(PathBuf::from("x.json")));
  }

  #[test]
  fn detect_single() {
    let (_t, r) = root();
    fake_meson(&r.join("build"), &r);
    assert_eq!(find_build_dir(&r, None).unwrap(), r.join("build"));
  }

  #[test]
  fn detect_in_out_dir() {
    let (_t, r) = root();
    fake_meson(&r.join("out/debug"), &r);
    assert_eq!(find_build_dir(&r, None).unwrap(), r.join("out/debug"));
  }

  #[test]
  fn detect_several_errors() {
    let (_t, r) = root();
    fake_meson(&r.join("build-a"), &r);
    fake_meson(&r.join("build-b"), &r);
    let e = err(find_build_dir(&r, None));
    for s in
      ["several configured", "build-a", "build-b", "comcom meson build-a"]
    {
      assert!(e.contains(s), "{s} not in {e}");
    }
  }

  #[test]
  fn detect_none_errors() {
    let (_t, r) = root();
    let e = err(find_build_dir(&r, None));
    assert!(e.contains("no configured Meson build directory"), "{e}");
    assert!(e.contains("meson setup build"), "{e}");
  }

  #[test]
  fn detect_ignores_other_source_tree() {
    let (_t, r) = root();
    fake_meson(&r.join("build"), &r.join("elsewhere"));
    assert!(err(find_build_dir(&r, None)).contains("no configured Meson"));
  }

  #[test]
  fn detect_through_symlinked_root() {
    let (_t, r) = root();
    let real = r.join("real");
    fake_meson(&real.join("build"), &real);
    let link = r.join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let found = find_build_dir(&link, None).unwrap();
    assert_eq!(found.canonicalize().unwrap(), real.join("build"));
  }

  #[test]
  fn detect_skips_malformed_info() {
    let (_t, r) = root();
    fs::create_dir_all(r.join("build/meson-info")).unwrap();
    fs::write(r.join("build/meson-info/meson-info.json"), "not json").unwrap();
    fake_meson(&r.join("good"), &r);
    assert_eq!(find_build_dir(&r, None).unwrap(), r.join("good"));
  }

  #[test]
  fn explicit_absolute_dir_outside_tree() {
    let (_t, r) = root();
    fake_meson(&r.join("work/b"), &r.join("src"));
    fs::create_dir(r.join("elsewhere")).unwrap();
    let dir = r.join("work/b");
    assert_eq!(find_build_dir(&r.join("elsewhere"), Some(&dir)).unwrap(), dir);
  }

  #[test]
  fn explicit_dir_not_configured_errors() {
    let (_t, r) = root();
    fs::create_dir(r.join("b")).unwrap();
    let e = err(find_build_dir(&r, Some(Path::new("b"))));
    assert!(e.contains("not a configured Meson build directory"), "{e}");
  }
}
