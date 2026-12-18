use std::path::PathBuf;

use build_system::ninja::Ninja;
use build_system::BuildSystem;
use miette::Result;

use crate::common::current_dir;
use crate::common::find_ninja;
use crate::common::CommonArgs;

#[derive(clap::Args)]
pub(crate) struct Args {
  #[command(flatten)]
  pub(crate) common: CommonArgs,

  /// The directory holding build.ninja (default: the current directory).
  pub(crate) build_dir: Option<PathBuf>,
  /// The ninja binary (default: $COMCOM_NINJA, else ninja, else ninja-build).
  #[arg(long)]
  pub(crate) ninja: Option<PathBuf>,
}

impl Args {
  /// The arguments of a bare `comcom ninja`, with `common` flags.
  pub(crate) fn with_defaults(common: CommonArgs) -> Args {
    Args { common, build_dir: None, ninja: None }
  }

  pub(crate) fn build_system(&self) -> Result<Box<dyn BuildSystem>> {
    Ok(Box::new(Ninja {
      ninja: find_ninja(self.ninja.as_deref())?,
      build_dir: match &self.build_dir {
        Some(dir) => current_dir()?.join(dir),
        None => current_dir()?,
      },
      build_deps: self.common.build_deps,
    }))
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::cli::Cli;
  use crate::cli::Cmd;

  fn parse(args: &[&str]) -> Args {
    match Cli::try_parse(args).unwrap_or_else(|e| panic!("{args:?}: {e}")) {
      Cli { cmd: Some(Cmd::Ninja(a)), .. } => a,
      _ => panic!("not ninja"),
    }
  }

  #[test]
  fn bare_ninja() {
    let a = parse(&["comcom", "ninja"]);
    assert!(a.build_dir.is_none() && a.ninja.is_none());
  }

  #[test]
  fn ninja_args() {
    let a = parse(&[
      "comcom",
      "ninja",
      "out",
      "--ninja",
      "/opt/ninja",
      "--build-deps",
      "-o",
      "x.json",
    ]);
    assert_eq!(a.build_dir, Some(PathBuf::from("out")));
    assert_eq!(a.ninja, Some(PathBuf::from("/opt/ninja")));
    assert!(a.common.build_deps);
    assert_eq!(a.common.output, Some(PathBuf::from("x.json")));
  }
}
