# `comcom`

`comcom` is a utility for generating [`compile_commands.json`](https://clang.llvm.org/docs/JSONCompilationDatabase.html)
files. compile-commands databases store information about how to build C and C++
projects. Having such a database is invaluable for use with language servers or
static analysis tools such as `bronto-refactor`, `clang-tidy`, or `iwyu`.

## Installation

`comcom` can be installed from [crates.io](https://crates.io/crates/comcom-cli)
with cargo, or built from source with either bazel or cargo.

### With bazel

You will need a working bazel installation that is at least as new as the
version listed in our [.bazelversion](./.bazelversion).

```
git clone https://github.com/brontosource/comcom.git --depth=1
cd comcom
bazel build -c opt //comcom/bin:comcom
```

The binary is then at `bazel-bin/comcom/bin/comcom`.

### With cargo

You will need a Rust toolchain at least as new as the `rust-version` in our
[Cargo.toml](./Cargo.toml). The crate is named `comcom-cli`; it installs a binary
named `comcom`.

```
cargo install --locked comcom-cli
```

To build the latest unreleased source instead:

```
cargo install --locked --git https://github.com/brontosource/comcom.git comcom-cli
```

The binary is then in cargo's bin directory, `~/.cargo/bin` by default.

## Usage

The easiest way to use `comcom` is to run the command `comcom` with no arguments at
your project's root. The build system will be automatically detected and a
`compile_commands.json` file will be written in the same directory.

`comcom` detects Bazel, CMake, Make, Meson and Ninja projects. Name the build
system to pick one yourself, e.g. `comcom meson <build-dir>`, which takes a
configured Meson build directory wherever it is.

For full usage information, run `comcom --help`.

## Why another tool?

There are already several existing generators out there, and many build systems
do this for you automatically. If you use a single build system that already
supports compile-commands generation (e.g., CMake), it may be simpler to use that. 
However, we have use cases significantly broader than this.

### Uniformity across build systems

BrontoSource operates on its clients' source code across a wide variety of build
systems. We need a mechanism to automate the understanding of our clients' code
without significant human intervention. `comcom` provides a mechanism by which we
can reliably build compile-commands databases with a uniform tool.

### Usage restrictions on other tools

Two commonly used utilities for generating compile-commands are `bear` and
`hedron_compile_commands`. Both of these tools have restrictive licenses.
We believe that both BrontoSource and the broader open-source community
would benefit from a tool with a permissive license.

## Maintainers

[docs/releasing.md](docs/releasing.md) describes how to cut a release and the
one-time setup for publishing to crates.io and the Bazel Central Registry.
