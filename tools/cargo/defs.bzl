"""Generates and checks in Cargo manifests from Bazel's Rust targets.

Each crate's BUILD file calls `cargo_package()`, and the root BUILD file calls
`cargo_workspace()`. `bazel run` on the workspace target rewrites every
manifest. `bazel test //...` fails when a checked-in manifest is stale.
"""

load("@bazel_lib//lib:write_source_files.bzl", "write_source_file", "write_source_files")
load("@rules_rust//rust:rust_common.bzl", "CrateInfo")

_HEADER = "# @generated from Bazel BUILD files by //tools/cargo. Do not edit."

# Unsupported attributes; translating them is left until a crate needs one.
_UNSUPPORTED_ATTRS = ["aliases", "crate_features", "rustc_flags"]

_CargoPackageInfo = provider(
    doc = "A package's entry in the Cargo workspace.",
    fields = {
        "path": "Package directory, or None for a package without Rust crates.",
        "package": "Cargo package name.",
        "lib": "Crate name of the package's library, or None.",
        "internal": "Crate names of the workspace crates the package uses.",
        "external": "Crate names of the external crates the package uses.",
    },
)

def _rust_deps(info):
    """Returns the CrateInfo of each direct dependency of a crate."""
    deps = []
    for dep in info.deps.to_list() + info.proc_macro_deps.to_list():
        if not dep.crate_info:
            fail("{}: only Rust dependencies translate to Cargo".format(info.owner))
        deps.append(dep.crate_info)
    return deps

def _crate_root(info, package):
    """Returns a crate's root source file relative to its package."""
    root = info.root
    prefix = package + "/"
    if not root.is_source or not root.short_path.startswith(prefix):
        fail("{}: crate root {} must be a source file in its package".format(info.owner, root.short_path))
    return root.short_path.removeprefix(prefix)

def _dep_lines(section, deps):
    if not deps:
        return []
    return ["", "[{}]".format(section)] + ["{}.workspace = true".format(name) for name in sorted(deps)]

def _cargo_package_gen_impl(ctx):
    if not ctx.attr.crates:
        return [_CargoPackageInfo(path = None, package = None, lib = None, internal = [], external = [])]

    package = ctx.label.package
    lib = None
    targets = []
    deps = {}
    edition = None
    for crate in ctx.attr.crates:
        info = crate[CrateInfo]
        if edition and info.edition != edition:
            fail("{}: every crate in a Cargo package needs the same edition".format(info.owner))
        edition = info.edition
        if info.type == "bin":
            table = "[[bin]]"
        else:
            table = "[lib]"
            if lib:
                fail("{}: a Cargo package may only hold one library; split this Bazel package".format(info.owner))
            lib = info.name
        targets.extend([
            "",
            table,
            "name = {}".format(json.encode(info.name)),
            "path = {}".format(json.encode(_crate_root(info, package))),
        ])
        for dep in _rust_deps(info):
            deps[dep.name] = dep

    dev_deps = {}
    for test in ctx.attr.tests:
        for dep in _rust_deps(test[CrateInfo]):
            if dep.name not in deps:
                dev_deps[dep.name] = dep

    # A package's binaries and tests reach its own library without declaring it.
    deps.pop(lib, None)
    dev_deps.pop(lib, None)

    lines = [
        _HEADER,
        "",
        "[package]",
        "name = {}".format(json.encode(ctx.attr.package_name)),
        "version.workspace = true",
        "edition = {}".format(json.encode(edition)),
        "rust-version.workspace = true",
        "license.workspace = true",
        "repository.workspace = true",
        "publish = false",
        "autobins = false",
        "autoexamples = false",
        "autotests = false",
        "autobenches = false",
    ] + targets + _dep_lines("dependencies", deps) + _dep_lines("dev-dependencies", dev_deps)

    manifest = ctx.actions.declare_file(ctx.label.name + ".toml")
    ctx.actions.write(manifest, "\n".join(lines) + "\n")

    all_deps = dict(deps)
    all_deps.update(dev_deps)
    return [
        DefaultInfo(files = depset([manifest])),
        _CargoPackageInfo(
            path = package,
            package = ctx.attr.package_name,
            lib = lib,
            internal = sorted([name for name, dep in all_deps.items() if not dep.owner.repo_name]),
            external = sorted([name for name, dep in all_deps.items() if dep.owner.repo_name]),
        ),
    ]

_cargo_package_gen = rule(
    implementation = _cargo_package_gen_impl,
    attrs = {
        "crates": attr.label_list(providers = [CrateInfo]),
        "package_name": attr.string(mandatory = True),
        "tests": attr.label_list(providers = [CrateInfo]),
    },
)

def _cargo_package_impl(name, visibility, manifest, package_name):  # buildifier: disable=unused-variable
    crates = []
    tests = []
    for rule in native.existing_rules().values():
        kind = rule["kind"]
        label = "//{}:{}".format(native.package_name(), rule["name"])
        if kind in ("rust_library", "rust_binary"):
            crates.append(":" + rule["name"])
        elif kind == "rust_test":
            if not rule.get("crate"):
                fail("{}: only rust_test targets with `crate` translate to Cargo".format(label))
            tests.append(":" + rule["name"])
        elif kind.startswith("rust_") or kind == "cargo_build_script":
            fail("{}: {} has no Cargo translation yet".format(label, kind))
        else:
            continue
        for attr_name in _UNSUPPORTED_ATTRS:
            if rule.get(attr_name):
                fail("{}: `{}` has no Cargo translation yet".format(label, attr_name))

    # cargo_workspace references both targets in every member package.
    public = ["//visibility:public"]
    _cargo_package_gen(
        name = name + "_gen",
        crates = crates,
        tests = tests,
        package_name = package_name or native.package_name().replace("/", "-").replace("_", "-"),
        testonly = True,
        visibility = public,
    )
    if crates:
        write_source_file(
            name = name,
            in_file = ":{}_gen".format(name),
            out_file = manifest,
            # The default check calls glob(), which symbolic macros may not.
            check_that_out_file_exists = False,
            testonly = True,
            visibility = public,
        )
    else:
        write_source_files(name = name, testonly = True, visibility = public)

_cargo_package = macro(
    implementation = _cargo_package_impl,
    # Runs after the rest of the BUILD file, so it sees every Rust target.
    finalizer = True,
    attrs = {
        "manifest": attr.label(mandatory = True, configurable = False),
        "package_name": attr.string(configurable = False),
    },
)

def cargo_package(package_name = None, **kwargs):
    """Generates the Cargo.toml for the Rust crates in the current package.

    Defines `cargo`, which updates the manifest, and `cargo_test`, which checks
    it. A legacy macro, so that `Cargo.toml` resolves in the calling package.

    Args:
      package_name: Cargo package name. Defaults to the package path with `/`
        and `_` replaced by `-`.
      **kwargs: Passed to the underlying macro.
    """
    _cargo_package(name = "cargo", manifest = "Cargo.toml", package_name = package_name, **kwargs)

def _cargo_workspace_gen_impl(ctx):
    members = []
    libs = {}
    internal = {}
    external = {}
    for target in ctx.attr.members:
        info = target[_CargoPackageInfo]
        if not info.path:
            continue
        members.append(struct(path = info.path, package = info.package, lib = info.lib))
        if info.lib:
            if info.lib in libs:
                fail("crate `{}` is defined in both {} and {}".format(info.lib, libs[info.lib], info.path))
            libs[info.lib] = info.path
        for name in info.internal:
            internal[name] = info.path
        for name in info.external:
            external[name] = True

    for name, user in internal.items():
        if name not in libs:
            fail("{} uses crate `{}`, which is outside the Cargo workspace".format(user, name))

    description = ctx.actions.declare_file(ctx.label.name + ".json")
    ctx.actions.write(description, json.encode(struct(
        members = members,
        external = sorted(external),
        license = ctx.attr.license or None,
        repository = ctx.attr.repository or None,
    )))
    manifest = ctx.actions.declare_file(ctx.label.name + ".toml")
    ctx.actions.run(
        executable = ctx.executable._generator,
        arguments = [ctx.file.module.path, description.path, manifest.path],
        inputs = [ctx.file.module, description],
        outputs = [manifest],
        mnemonic = "CargoWorkspace",
        progress_message = "Generating Cargo workspace %{output}",
    )
    return [DefaultInfo(files = depset([manifest]))]

_cargo_workspace_gen = rule(
    implementation = _cargo_workspace_gen_impl,
    attrs = {
        "license": attr.string(),
        "members": attr.label_list(providers = [_CargoPackageInfo]),
        "module": attr.label(allow_single_file = True, mandatory = True),
        "repository": attr.string(),
        "_generator": attr.label(
            default = Label("//tools/cargo:cargo_gen"),
            executable = True,
            cfg = "exec",
        ),
    },
)

def cargo_workspace(name, include = ["**"], exclude = [], license = None, repository = None):
    """Generates the root Cargo.toml and updates every member manifest.

    Belongs in the root BUILD file, beside MODULE.bazel. Every subpackage
    matched by `include` and `exclude` must call `cargo_package()`; a missing
    call fails at loading time.

    Args:
      name: Target that updates every manifest.
      include: Subpackage globs, as for `subpackages()`.
      exclude: Subpackage globs to leave out, as for `subpackages()`.
      license: SPDX license expression for every package.
      repository: Repository URL for every package.
    """
    if native.package_name():
        fail("cargo_workspace() belongs in the root BUILD file")

    # subpackages() reports the `bazel-<workspace>` symlink despite
    # .bazelignore and ignore_directories().
    packages = [
        p
        for p in native.subpackages(include = include, exclude = exclude, allow_empty = True)
        if not p.startswith("bazel-")
    ]
    _cargo_workspace_gen(
        name = name + "_gen",
        members = ["//{}:cargo_gen".format(p) for p in packages],
        module = "MODULE.bazel",
        license = license,
        repository = repository,
        testonly = True,
    )
    write_source_files(
        name = name,
        files = {"Cargo.toml": ":{}_gen".format(name)},
        additional_update_targets = ["//{}:cargo".format(p) for p in packages],
        testonly = True,
    )
