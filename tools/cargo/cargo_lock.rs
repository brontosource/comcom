use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::absolute;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::ExitCode;

use clap::Parser;
use miette::miette;
use miette::IntoDiagnostic;
use miette::WrapErr;
use serde::Deserialize;

/// Generates the workspace's Cargo.lock, with every crate both builds use
/// pinned to the version Bazel resolved. `CARGO` and `RUSTC` name the
/// toolchain binaries.
#[derive(Parser)]
struct Cli {
  /// JSON describing the lock's inputs, written by `cargo_workspace` in
  /// `defs.bzl`.
  spec: PathBuf,
  /// Where to write Cargo.lock.
  output: PathBuf,
}

/// A crate version, as `(package name, version)`.
type Pin = (String, String);

/// Each package's locked versions, by package name.
type Locked = BTreeMap<String, BTreeSet<String>>;

#[derive(Deserialize)]
struct Spec {
  /// The files cargo reads, by their path in the workspace: the generated
  /// manifests, plus the checked-in Cargo.lock and `.cargo/config.toml`.
  files: BTreeMap<PathBuf, PathBuf>,
  /// crates.io crates Bazel resolved.
  resolved: Vec<Pin>,
}

/// The parts of a Cargo.lock that pinning reads.
#[derive(Deserialize)]
struct Lock {
  #[serde(default)]
  package: Vec<LockedPackage>,
}

#[derive(Deserialize)]
struct LockedPackage {
  name: String,
  version: String,
}

impl Lock {
  fn versions(&self) -> Locked {
    let mut locked = Locked::new();
    for package in &self.package {
      locked
        .entry(package.name.clone())
        .or_default()
        .insert(package.version.clone());
    }
    locked
  }
}

fn main() -> ExitCode {
  initialize_miette();
  match run() {
    Ok(()) => ExitCode::SUCCESS,
    Err(err) => {
      eprintln!("{err:?}");
      ExitCode::FAILURE
    }
  }
}

fn initialize_miette() {
  // Long lines are left whole so the paths in them can be copied.
  miette::set_hook(Box::new(|_| {
    Box::new(miette::MietteHandlerOpts::new().wrap_lines(false).build())
  }))
  .expect("the report handler is set once");
}

fn run() -> miette::Result<()> {
  let args = Cli::parse();
  let tool = |name: &str| {
    env::var(name)
      .into_diagnostic()
      .and_then(|path| absolute(path).into_diagnostic())
      .wrap_err(name.to_owned())
  };
  let cargo = tool("CARGO")?;
  let rustc = tool("RUSTC")?;
  let spec: Spec =
    serde_json::from_str(&read(&args.spec).map_err(|msg| miette!("{msg}"))?)
      .into_diagnostic()
      .wrap_err_with(|| args.spec.display().to_string())?;

  let temp = tempfile::tempdir().into_diagnostic()?;
  let workspace = temp.path().join("workspace");
  stage(&spec.files, &workspace).map_err(|msg| miette!("{msg}"))?;
  let cargo_home = temp.path().join("cargo_home");
  let lock_file = workspace.join("Cargo.lock");
  generate(&spec.resolved, &lock_file, |args| {
    let status = Command::new(&cargo)
      .args(args)
      .current_dir(&workspace)
      .env("CARGO_HOME", &cargo_home)
      .env("RUSTC", &rustc)
      .status()
      .map_err(|err| format!("{}: {err}", cargo.display()))?;
    if status.success() {
      Ok(())
    } else {
      Err(format!("cargo {} failed: {status}", args.join(" ")))
    }
  })
  .map_err(|msg| miette!("{msg}"))?;
  fs::copy(&lock_file, &args.output)
    .map(drop)
    .into_diagnostic()
    .wrap_err_with(|| args.output.display().to_string())
}

/// Copies each file to its path under `workspace`.
fn stage(
  files: &BTreeMap<PathBuf, PathBuf>,
  workspace: &Path,
) -> Result<(), String> {
  for (to, from) in files {
    let to = workspace.join(to);
    let copied = fs::create_dir_all(to.parent().expect("a file has a parent"))
      .and_then(|()| fs::copy(from, &to));
    copied.map_err(|err| {
      format!("{} -> {}: {err}", from.display(), to.display())
    })?;
  }
  Ok(())
}

/// Brings `lock_file` up to date with the workspace through `cargo`, then
/// pins each crate both builds use to the version Bazel resolved.
fn generate(
  resolved: &[Pin],
  lock_file: &Path,
  mut cargo: impl FnMut(&[&str]) -> Result<(), String>,
) -> Result<(), String> {
  // `update --workspace` refreshes the members' entries and adds any crates
  // they newly need, leaving the other pins alone.
  if lock_file.exists() {
    cargo(&["update", "--workspace"])?;
  } else {
    cargo(&["generate-lockfile"])?;
  }
  // One update can move other crates too, so re-read the lock each time.
  let mut attempted = BTreeSet::new();
  loop {
    let locked = read_lock(lock_file)?.versions();
    let Some((name, version)) =
      mismatched(resolved, &locked).into_iter().next()
    else {
      return Ok(());
    };
    if !attempted.insert((name, version)) {
      return Err(format!("cargo could not pin {name} {version}"));
    }
    let from = locked[name]
      .iter()
      .find(|v| compatible(v, version))
      .ok_or_else(|| {
        format!("Cargo.lock has no version of {name} compatible with {version}")
      })?;
    cargo(&[
      "update",
      "--package",
      &format!("{name}@{from}"),
      "--precise",
      version,
    ])?;
  }
}

fn read(path: &Path) -> Result<String, String> {
  fs::read_to_string(path).map_err(|err| format!("{}: {err}", path.display()))
}

fn read_lock(path: &Path) -> Result<Lock, String> {
  toml::from_str(&read(path)?)
    .map_err(|err| format!("{}: {err}", path.display()))
}

/// Returns the crates both builds use but at different versions.
///
/// A crate absent from Cargo.lock is one cargo never needs: Bazel's single
/// crate hub unifies features across every Bazel target, `tools/cargo`'s own
/// deps included, so it can resolve crates the Cargo workspace never enables.
fn mismatched<'a>(resolved: &'a [Pin], locked: &Locked) -> Vec<&'a Pin> {
  resolved
    .iter()
    .filter(|(name, version)| {
      locked
        .get(name)
        .is_some_and(|versions| !versions.contains(version))
    })
    .collect()
}

/// Whether one caret requirement can hold both versions, so one `cargo update
/// --precise` can move between them.
fn compatible(a: &str, b: &str) -> bool {
  fn key(version: &str) -> Vec<&str> {
    let core = version.split(['-', '+']).next().unwrap_or(version);
    let parts: Vec<&str> = core.split('.').collect();
    let significant =
      parts.iter().position(|p| *p != "0").unwrap_or(parts.len());
    parts[..(significant + 1).min(parts.len())].to_vec()
  }
  key(a) == key(b)
}

#[cfg(test)]
mod tests {
  use super::*;

  const LOCK: &str = r#"
version = 4

[[package]]
name = "miette"
version = "7.6.0"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "windows-sys"
version = "0.59.0"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "windows-sys"
version = "0.61.2"
source = "registry+https://github.com/rust-lang/crates.io-index"
"#;

  fn locked() -> Locked {
    toml::from_str::<Lock>(LOCK).unwrap().versions()
  }

  fn pin(name: &str, version: &str) -> Pin {
    (name.to_owned(), version.to_owned())
  }

  #[test]
  fn collects_versions() {
    let locked = locked();
    assert_eq!(locked.len(), 2);
    assert!(locked["miette"].contains("7.6.0"));
    assert_eq!(locked["windows-sys"].len(), 2);
  }

  #[test]
  fn finds_mismatched_pins() {
    let resolved = vec![
      pin("miette", "7.6.0"),
      pin("miette", "7.5.0"),
      pin("windows-sys", "0.61.2"),
      pin("absent", "1.0.0"),
    ];
    assert_eq!(mismatched(&resolved, &locked()), vec![&pin("miette", "7.5.0")]);
  }

  #[test]
  fn parses_spec() {
    let spec: Spec = serde_json::from_str(
      r#"{"files": {"Cargo.toml": "bazel-out/bin/cargo_gen.toml"},
          "resolved": [["miette", "7.6.0"]]}"#,
    )
    .unwrap();
    assert_eq!(
      spec.files[Path::new("Cargo.toml")],
      Path::new("bazel-out/bin/cargo_gen.toml")
    );
    assert_eq!(spec.resolved, vec![pin("miette", "7.6.0")]);
  }

  #[test]
  fn stages_files() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("cargo_gen.toml");
    fs::write(&source, "[package]").unwrap();
    let workspace = dir.path().join("workspace");
    let files = BTreeMap::from([("comcom/db/Cargo.toml".into(), source)]);
    stage(&files, &workspace).unwrap();
    let staged = workspace.join("comcom/db/Cargo.toml");
    assert_eq!(fs::read_to_string(staged).unwrap(), "[package]");
  }

  /// Runs `generate` on `lock` against a fake cargo, which applies
  /// `--precise` only when `obeys` holds. Returns its calls and the result.
  fn generate_with(
    lock: Option<&str>,
    resolved: &[Pin],
    obeys: bool,
  ) -> (Vec<String>, Result<String, String>) {
    let dir = tempfile::tempdir().unwrap();
    let lock_file = dir.path().join("Cargo.lock");
    if let Some(lock) = lock {
      fs::write(&lock_file, lock).unwrap();
    }
    let mut calls = Vec::new();
    let result = generate(resolved, &lock_file, |args| {
      calls.push(args.join(" "));
      match args {
        ["generate-lockfile"] => fs::write(&lock_file, LOCK).unwrap(),
        ["update", "--package", package, "--precise", to] if obeys => {
          let (name, from) = package.split_once('@').unwrap();
          let old = format!("name = \"{name}\"\nversion = \"{from}\"");
          let new = format!("name = \"{name}\"\nversion = \"{to}\"");
          let lock = fs::read_to_string(&lock_file).unwrap();
          fs::write(&lock_file, lock.replace(&old, &new)).unwrap();
        }
        _ => {}
      }
      Ok(())
    });
    (calls, result.map(|()| fs::read_to_string(&lock_file).unwrap()))
  }

  #[test]
  fn updates_an_existing_lock() {
    let (calls, lock) =
      generate_with(Some(LOCK), &[pin("miette", "7.6.0")], true);
    assert_eq!(calls, ["update --workspace"]);
    assert_eq!(lock.unwrap(), LOCK);
  }

  #[test]
  fn creates_a_missing_lock() {
    let (calls, lock) = generate_with(None, &[pin("miette", "7.6.0")], true);
    assert_eq!(calls, ["generate-lockfile"]);
    assert_eq!(lock.unwrap(), LOCK);
  }

  #[test]
  fn pins_to_bazel_versions() {
    let resolved = [pin("miette", "7.5.0"), pin("windows-sys", "0.61.1")];
    let (calls, lock) = generate_with(Some(LOCK), &resolved, true);
    assert_eq!(
      calls,
      [
        "update --workspace",
        "update --package miette@7.6.0 --precise 7.5.0",
        "update --package windows-sys@0.61.2 --precise 0.61.1",
      ]
    );
    let locked = toml::from_str::<Lock>(&lock.unwrap()).unwrap().versions();
    assert!(locked["miette"].contains("7.5.0"));
    assert!(locked["windows-sys"].contains("0.61.1"));
    assert!(locked["windows-sys"].contains("0.59.0"));
  }

  #[test]
  fn fails_when_cargo_cannot_pin() {
    let (_, lock) = generate_with(Some(LOCK), &[pin("miette", "7.5.0")], false);
    assert_eq!(lock.unwrap_err(), "cargo could not pin miette 7.5.0");
  }

  #[test]
  fn fails_without_a_compatible_version() {
    let (_, lock) = generate_with(Some(LOCK), &[pin("miette", "8.0.0")], true);
    assert_eq!(
      lock.unwrap_err(),
      "Cargo.lock has no version of miette compatible with 8.0.0"
    );
  }

  #[test]
  fn compatible_follows_caret_rules() {
    assert!(compatible("1.2.3", "1.9.0"));
    assert!(!compatible("1.2.3", "2.0.0"));
    assert!(compatible("0.2.3", "0.2.9"));
    assert!(!compatible("0.2.3", "0.3.0"));
    assert!(compatible("0.0.3", "0.0.3"));
    assert!(!compatible("0.0.3", "0.0.4"));
    assert!(compatible("1.0.0-rc.1", "1.2.0"));
  }
}
