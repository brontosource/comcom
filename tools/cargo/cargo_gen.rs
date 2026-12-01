use std::collections::BTreeMap;
use std::fs;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use miette::miette;
use miette::IntoDiagnostic;
use miette::WrapErr;
use serde::Deserialize;
use starlark_syntax::codemap::Span;
use starlark_syntax::syntax::ast::ArgumentP;
use starlark_syntax::syntax::ast::AssignTargetP;
use starlark_syntax::syntax::ast::AstArgument;
use starlark_syntax::syntax::ast::AstExpr;
use starlark_syntax::syntax::ast::AstLiteral;
use starlark_syntax::syntax::ast::ExprP;
use starlark_syntax::syntax::ast::StmtP;
use starlark_syntax::syntax::top_level_stmts::top_level_stmts;
use starlark_syntax::syntax::AstModule;
use starlark_syntax::syntax::Dialect;

const HEADER: &str =
  "# @generated from Bazel BUILD and MODULE files by //tools/cargo. Do not edit.";
const RUST_EXTENSION: &str = "@rules_rust//rust:extensions.bzl";
const CRATE_EXTENSION: &str = "@rules_rust//crate_universe:extensions.bzl";

/// Renders the root `Cargo.toml` of the generated Cargo workspace.
#[derive(Parser)]
struct Cli {
  /// `MODULE.bazel`, the source of the version, Rust toolchain and
  /// `crate.spec` dependencies.
  module: PathBuf,
  /// JSON listing the members, written by `cargo_workspace` in `defs.bzl`.
  workspace: PathBuf,
  /// Where to write the root `Cargo.toml`.
  output: PathBuf,
}

#[derive(Deserialize)]
struct Workspace {
  members: Vec<Member>,
  external: Vec<String>,
  license: Option<String>,
  repository: Option<String>,
}

#[derive(Deserialize)]
struct Member {
  path: String,
  package: String,
  lib: Option<String>,
}

/// What the Cargo workspace needs from `MODULE.bazel`.
#[derive(Debug, Default, PartialEq)]
struct Module {
  version: Option<String>,
  rust_version: Option<String>,
  specs: Vec<Spec>,
}

/// One `crate.spec(...)`.
#[derive(Debug, PartialEq)]
struct Spec {
  package: String,
  version: String,
  features: Vec<String>,
  default_features: bool,
}

/// Which module extension a `use_extension` variable holds.
enum Extension {
  Rust,
  Crate,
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
  let at = |path: &Path| path.display().to_string();
  let ast = AstModule::parse_file(&args.module, &Dialect::Standard)
    .map_err(|err| miette!("{err}"))
    .wrap_err_with(|| at(&args.module))?;
  let module = parse_module(&ast).map_err(|msg| miette!("{msg}"))?;
  let workspace: Workspace = File::open(&args.workspace)
    .and_then(|file| Ok(serde_json::from_reader(BufReader::new(file))?))
    .into_diagnostic()
    .wrap_err_with(|| at(&args.workspace))?;
  let manifest = render(&module, &workspace)
    .map_err(|msg| miette!("{msg}"))
    .wrap_err_with(|| at(&args.module))?;
  fs::write(&args.output, manifest)
    .into_diagnostic()
    .wrap_err_with(|| at(&args.output))
}

fn parse_module(ast: &AstModule) -> Result<Module, String> {
  let at = |span: Span, msg: String| format!("{}: {msg}", ast.file_span(span));
  let mut extensions = BTreeMap::new();
  let mut module = Module::default();
  for stmt in top_level_stmts(ast.statement()) {
    match &stmt.node {
      StmtP::Assign(assign) => {
        let AssignTargetP::Identifier(var) = &assign.lhs.node else {
          continue;
        };
        let Some((Callee { object: None, name: "use_extension" }, args)) =
          as_call(&assign.rhs)
        else {
          continue;
        };
        let args = Args::new(args).map_err(|msg| at(stmt.span, msg))?;
        let extension = match (args.positional_str(0), args.positional_str(1)) {
          (Some(RUST_EXTENSION), Some("rust")) => Extension::Rust,
          (Some(CRATE_EXTENSION), Some("crate")) => Extension::Crate,
          _ => continue,
        };
        extensions.insert(var.ident.clone(), extension);
      }
      StmtP::Expression(expr) => {
        let Some((callee, args)) = as_call(expr) else {
          continue;
        };
        let args = Args::new(args).map_err(|msg| at(stmt.span, msg))?;
        apply_call(&mut module, &extensions, callee, &args)
          .map_err(|msg| at(stmt.span, msg))?;
      }
      _ => {}
    }
  }
  Ok(module)
}

/// Records what a top-level call contributes to the workspace.
fn apply_call(
  module: &mut Module,
  extensions: &BTreeMap<String, Extension>,
  callee: Callee,
  args: &Args,
) -> Result<(), String> {
  let Some(object) = callee.object else {
    if callee.name == "module" {
      module.version = args.named_str("version")?;
    }
    return Ok(());
  };
  match (extensions.get(object), callee.name) {
    (Some(Extension::Rust), "toolchain") => {
      if module.rust_version.is_some() {
        return Err("more than one rust.toolchain()".into());
      }
      // Cargo's `rust-version` names one stable release.
      module.rust_version = match args.named_str_list("versions")?.as_slice() {
        [version]
          if version.chars().all(|c| c.is_ascii_digit() || c == '.') =>
        {
          Some(version.clone())
        }
        _ => None,
      };
      Ok(())
    }
    (Some(Extension::Crate), "spec") => {
      module.specs.push(parse_spec(args)?);
      Ok(())
    }
    (Some(Extension::Crate), "from_specs") => Ok(()),
    (Some(Extension::Crate), other) => {
      Err(format!("crate.{other}() has no Cargo translation yet"))
    }
    _ => Ok(()),
  }
}

fn parse_spec(args: &Args) -> Result<Spec, String> {
  if let Some(name) = args.named.keys().find(|name| {
    !["package", "version", "features", "default_features"].contains(name)
  }) {
    return Err(format!(
      "crate.spec({name} = ...) has no Cargo translation yet"
    ));
  }
  let required = |name: &str| {
    args
      .named_str(name)?
      .ok_or_else(|| format!("crate.spec() needs `{name}`"))
  };
  Ok(Spec {
    package: required("package")?,
    version: required("version")?,
    features: args.named_str_list("features")?,
    default_features: args.named_bool("default_features")?.unwrap_or(true),
  })
}

/// A top-level call's callee: `f` or `object.f`.
struct Callee<'a> {
  object: Option<&'a str>,
  name: &'a str,
}

fn as_call(expr: &AstExpr) -> Option<(Callee<'_>, &[AstArgument])> {
  let ExprP::Call(callee, args) = &expr.node else {
    return None;
  };
  let callee = match &callee.node {
    ExprP::Identifier(ident) => Callee { object: None, name: &ident.ident },
    ExprP::Dot(object, name) => match &object.node {
      ExprP::Identifier(object) => Callee {
        object: Some(&object.ident),
        name: &name.node,
      },
      _ => return None,
    },
    _ => return None,
  };
  Some((callee, &args.args))
}

struct Args<'a> {
  positional: Vec<&'a AstExpr>,
  named: BTreeMap<&'a str, &'a AstExpr>,
}

impl<'a> Args<'a> {
  fn new(args: &'a [AstArgument]) -> Result<Self, String> {
    let mut positional = Vec::new();
    let mut named = BTreeMap::new();
    for arg in args {
      match &arg.node {
        ArgumentP::Positional(expr) => positional.push(expr),
        ArgumentP::Named(name, expr) => {
          named.insert(name.node.as_str(), expr);
        }
        ArgumentP::Args(_) | ArgumentP::KwArgs(_) => {
          return Err("*args and **kwargs are not supported".into());
        }
      }
    }
    Ok(Self { positional, named })
  }

  fn positional_str(&self, index: usize) -> Option<&'a str> {
    self.positional.get(index).and_then(|expr| as_str(expr))
  }

  fn named_str(&self, name: &str) -> Result<Option<String>, String> {
    self
      .named
      .get(name)
      .map(|expr| {
        as_str(expr)
          .map(str::to_owned)
          .ok_or_else(|| format!("`{name}` must be a string literal"))
      })
      .transpose()
  }

  fn named_str_list(&self, name: &str) -> Result<Vec<String>, String> {
    let Some(expr) = self.named.get(name) else {
      return Ok(Vec::new());
    };
    let error = || format!("`{name}` must be a list of string literals");
    let ExprP::List(items) = &expr.node else {
      return Err(error());
    };
    items
      .iter()
      .map(|item| as_str(item).map(str::to_owned).ok_or_else(error))
      .collect()
  }

  fn named_bool(&self, name: &str) -> Result<Option<bool>, String> {
    self
      .named
      .get(name)
      .map(|expr| match &expr.node {
        ExprP::Identifier(ident) if ident.ident == "True" => Ok(true),
        ExprP::Identifier(ident) if ident.ident == "False" => Ok(false),
        _ => Err(format!("`{name}` must be True or False")),
      })
      .transpose()
  }
}

fn as_str(expr: &AstExpr) -> Option<&str> {
  match &expr.node {
    ExprP::Literal(AstLiteral::String(s)) => Some(&s.node),
    _ => None,
  }
}

fn render(module: &Module, workspace: &Workspace) -> Result<String, String> {
  let version = module
    .version
    .as_deref()
    .ok_or("module() needs a `version` for the Cargo workspace")?;
  let mut deps = BTreeMap::new();
  for member in &workspace.members {
    if let Some(lib) = &member.lib {
      let mut table = Vec::new();
      if member.package != *lib {
        table.push(format!("package = {}", quote(&member.package)));
      }
      table.push(format!("path = {}", quote(&member.path)));
      table.push(format!("version = {}", quote(version)));
      deps.insert(lib.as_str(), table);
    }
  }
  for name in &workspace.external {
    let spec = module
      .specs
      .iter()
      .find(|spec| spec.package.replace('-', "_") == *name)
      .ok_or_else(|| format!("no crate.spec() for crate `{name}`"))?;
    if deps.contains_key(name.as_str()) {
      return Err(format!(
        "crate `{name}` is both a workspace crate and a crate.spec()"
      ));
    }
    let mut table = Vec::new();
    if spec.package != *name {
      table.push(format!("package = {}", quote(&spec.package)));
    }
    table.push(format!("version = {}", quote(&spec.version)));
    if !spec.default_features {
      table.push("default-features = false".into());
    }
    if !spec.features.is_empty() {
      let features: Vec<String> =
        spec.features.iter().map(|f| quote(f)).collect();
      table.push(format!("features = [{}]", features.join(", ")));
    }
    deps.insert(name.as_str(), table);
  }

  let mut members: Vec<&str> =
    workspace.members.iter().map(|m| m.path.as_str()).collect();
  members.sort_unstable();
  let mut out = vec![
    HEADER.to_owned(),
    String::new(),
    "[workspace]".into(),
    "resolver = \"3\"".into(),
    "members = [".into(),
  ];
  out.extend(members.iter().map(|path| format!("  {},", quote(path))));
  out.extend(["]".into(), String::new(), "[workspace.package]".into()]);
  out.push(format!("version = {}", quote(version)));
  let package_fields = [
    ("rust-version", module.rust_version.as_ref()),
    ("license", workspace.license.as_ref()),
    ("repository", workspace.repository.as_ref()),
  ];
  for (key, value) in package_fields {
    if let Some(value) = value {
      out.push(format!("{key} = {}", quote(value)));
    }
  }
  if !deps.is_empty() {
    out.extend([String::new(), "[workspace.dependencies]".into()]);
    out.extend(
      deps
        .iter()
        .map(|(name, table)| format!("{name} = {{ {} }}", table.join(", "))),
    );
  }
  Ok(out.join("\n") + "\n")
}

/// JSON string syntax is valid TOML basic-string syntax.
fn quote(s: &str) -> String {
  serde_json::to_string(s).expect("strings always serialize")
}

#[cfg(test)]
mod tests {
  use super::*;

  const MODULE: &str = r#"
module(name = "demo", version = "1.2.3")

rust = use_extension("@rules_rust//rust:extensions.bzl", "rust")
rust.toolchain(edition = "2024", versions = ["1.99.1"])

crate = use_extension("@rules_rust//crate_universe:extensions.bzl", "crate")
crate.spec(package = "serde", version = "1", features = ["derive"])
crate.spec(package = "foo-bar", version = "0.2", default_features = False)
crate.spec(package = "unused", version = "9")
crate.from_specs()

crate_dev = use_extension(
    "@rules_rust//crate_universe:extensions.bzl",
    "crate",
    dev_dependency = True,
)
crate_dev.spec(package = "tempfile", version = "3")
"#;

  fn parse(content: &str) -> Result<Module, String> {
    let ast =
      AstModule::parse("MODULE.bazel", content.to_owned(), &Dialect::Standard)
        .unwrap();
    parse_module(&ast)
  }

  fn workspace(external: &[&str]) -> Workspace {
    Workspace {
      members: vec![
        Member {
          path: "app".into(),
          package: "app".into(),
          lib: None,
        },
        Member {
          path: "lib/util".into(),
          package: "demo-util".into(),
          lib: Some("util".into()),
        },
      ],
      external: external.iter().map(|&s| s.to_owned()).collect(),
      license: Some("MIT".into()),
      repository: None,
    }
  }

  #[test]
  fn parses_module() {
    assert_eq!(
      parse(MODULE).unwrap(),
      Module {
        version: Some("1.2.3".into()),
        rust_version: Some("1.99.1".into()),
        specs: vec![
          Spec {
            package: "serde".into(),
            version: "1".into(),
            features: vec!["derive".into()],
            default_features: true,
          },
          Spec {
            package: "foo-bar".into(),
            version: "0.2".into(),
            features: vec![],
            default_features: false,
          },
          Spec {
            package: "unused".into(),
            version: "9".into(),
            features: vec![],
            default_features: true,
          },
          Spec {
            package: "tempfile".into(),
            version: "3".into(),
            features: vec![],
            default_features: true,
          },
        ],
      }
    );
  }

  #[test]
  fn ignores_calls_on_other_extensions() {
    let module = parse(
      r#"
other = use_extension("//:ext.bzl", "crate")
other.spec(package = "x")
other.annotation(crate = "x")
"#,
    )
    .unwrap();
    assert!(module.specs.is_empty());
  }

  #[test]
  fn nightly_toolchain_has_no_rust_version() {
    let module = parse(
      r#"
rust = use_extension("@rules_rust//rust:extensions.bzl", "rust")
rust.toolchain(versions = ["nightly/2026-10-14"])
"#,
    )
    .unwrap();
    assert_eq!(module.rust_version, None);
  }

  #[test]
  fn rejects_untranslated_crate_calls() {
    let err = parse(
      r#"
crate = use_extension("@rules_rust//crate_universe:extensions.bzl", "crate")
crate.annotation(crate = "x")
"#,
    )
    .unwrap_err();
    assert!(
      err.contains("crate.annotation() has no Cargo translation"),
      "{err}"
    );
    assert!(err.starts_with("MODULE.bazel:3:"), "{err}");
  }

  #[test]
  fn rejects_untranslated_spec_attrs() {
    let err = parse(
      r#"
crate = use_extension("@rules_rust//crate_universe:extensions.bzl", "crate")
crate.spec(package = "x", git = "https://example.com/x")
"#,
    )
    .unwrap_err();
    assert!(err.contains("crate.spec(git = ...)"), "{err}");
  }

  #[test]
  fn renders_workspace() {
    let module = parse(MODULE).unwrap();
    let manifest =
      render(&module, &workspace(&["foo_bar", "serde", "tempfile"])).unwrap();
    assert_eq!(
      manifest,
      format!(
        r#"{HEADER}

[workspace]
resolver = "3"
members = [
  "app",
  "lib/util",
]

[workspace.package]
version = "1.2.3"
rust-version = "1.99.1"
license = "MIT"

[workspace.dependencies]
foo_bar = {{ package = "foo-bar", version = "0.2", default-features = false }}
serde = {{ version = "1", features = ["derive"] }}
tempfile = {{ version = "3" }}
util = {{ package = "demo-util", path = "lib/util", version = "1.2.3" }}
"#
      )
    );
  }

  #[test]
  fn rejects_external_without_spec() {
    let module = parse(MODULE).unwrap();
    let err = render(&module, &workspace(&["missing"])).unwrap_err();
    assert_eq!(err, "no crate.spec() for crate `missing`");
  }

  #[test]
  fn rejects_missing_version() {
    let err = render(&Module::default(), &workspace(&[])).unwrap_err();
    assert!(err.contains("needs a `version`"), "{err}");
  }
}
