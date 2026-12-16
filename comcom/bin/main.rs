use std::process::ExitCode;

use miette::Result;

mod bazel;
mod cli;
mod cmake;
mod common;
mod make;
mod meson;
mod ninja;
mod trace;

fn main() -> ExitCode {
  initialize_miette();
  let cli = cli::Cli::parse_or_exit();

  match run(cli) {
    Ok(()) => ExitCode::SUCCESS,
    Err(e) => {
      eprintln!("{e:?}");
      ExitCode::from(1)
    }
  }
}

fn run(cli: cli::Cli) -> Result<()> {
  let cmd = match cli.cmd {
    Some(cmd) => cmd,
    None => cli::Cmd::detect(&common::current_dir()?, cli.common)?,
  };
  let (build_system, common, backup) = match &cmd {
    cli::Cmd::Bazel(args) => (args.build_system()?, &args.common, false),
    cli::Cmd::Cmake(args) => (args.build_system()?, &args.common, false),
    cli::Cmd::Make(args) => (args.build_system()?, &args.common, false),
    cli::Cmd::Meson(args) => (args.build_system()?, &args.common, false),
    cli::Cmd::Ninja(args) => (args.build_system()?, &args.common, false),
    // Traced builds record only the compilations that were run. If a build
    // system doesn't run a compilation because it was already cached, we may
    // miss pre-existing compilations. As such, we don't want to delete
    // an existing output file. Doing so with a caching build system would
    // mean that runing `comcom` twice would result in an empty
    // `compile_commands.json` file.
    cli::Cmd::Trace(args) => (args.build_system()?, &args.common, true),
  };

  // Read changed files before generating, so a bad `--changed` fails before any
  // resources are spent on build runs.
  let db = match common.changed_files(std::io::stdin().lock())? {
    Some(changed_files) => build_system.generate()?.depends_on(changed_files),
    None => build_system.generate()?,
  };

  if backup {
    common.finish_with_backup(db)
  } else {
    common.finish(db)
  }
}

fn initialize_miette() {
  // Errors print as miette's graphical reports. Long lines are left whole so
  // the paths and commands in them can be copied.
  miette::set_hook(Box::new(|_| {
    Box::new(miette::MietteHandlerOpts::new().wrap_lines(false).build())
  }))
  .expect("the report handler is set once");
}
