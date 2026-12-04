"""Generates and checks in Cargo manifests and Cargo.lock from Bazel's targets.

Each crate's BUILD file calls `cargo_package()`, and the root BUILD file calls
`cargo_workspace()`. `bazel run` on the workspace target rewrites every
manifest and the lock. `bazel test //...` fails when a checked-in file is
stale.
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
        "publish": "Whether the package is published to crates.io.",
        "lib": "Crate name of the package's library, or None.",
        "internal": "Crate names of the workspace crates the package uses.",
        "external": "Crate names of the external crates the package uses.",
        "manifest": "Generated Cargo.toml, or None.",
        "resolved": "depset of `(name, version)` for every crates.io crate Bazel resolved, transitively.",
    },
)

_ResolvedCratesInfo = provider(
    doc = "crates.io crates in a target's transitive deps.",
    fields = {"crates": "depset of `(name, version)`, with Cargo package names."},
)

def _resolved_crates_aspect_impl(target, ctx):
    direct = []

    # crate_universe tags its targets with the Cargo package name.
    if target.label.repo_name:
        for tag in getattr(ctx.rule.attr, "tags", []):
            if tag.startswith("crate-name="):
                direct.append((tag.removeprefix("crate-name="), ctx.rule.attr.version))
    transitive = [
        dep[_ResolvedCratesInfo].crates
        for attr_name in ("deps", "proc_macro_deps", "crate")
        for dep in _as_list(getattr(ctx.rule.attr, attr_name, None))
        if _ResolvedCratesInfo in dep
    ]
    return [_ResolvedCratesInfo(crates = depset(direct, transitive = transitive))]

def _as_list(value):
    if value == None:
        return []
    return value if type(value) == "list" else [value]

_resolved_crates_aspect = aspect(
    implementation = _resolved_crates_aspect_impl,
    attr_aspects = ["deps", "proc_macro_deps", "crate"],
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

def _relative_path(file, package):
    """Returns the path to a source file from a package's directory."""
    if not file.is_source or file.owner.repo_name:
        fail("{}: the readme must be a source file in this repository".format(file.owner))
    return "../" * len(package.split("/")) + file.short_path

def _cargo_package_gen_impl(ctx):
    if not ctx.attr.crates:
        return [_CargoPackageInfo(
            path = None,
            package = None,
            publish = False,
            lib = None,
            internal = [],
            external = [],
            manifest = None,
            resolved = depset(),
        )]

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
    ] + (
        # crates.io requires a description, so a package without one stays
        # unpublished.
        ["description = {}".format(json.encode(ctx.attr.description))] if ctx.attr.description else []
    ) + [
        "license.workspace = true",
        "repository.workspace = true",
    ] + (
        ["readme = {}".format(json.encode(_relative_path(ctx.file.readme, package)))] if ctx.file.readme else []
    ) + ([] if ctx.attr.description else ["publish = false"]) + [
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
            publish = bool(ctx.attr.description),
            lib = lib,
            internal = sorted([name for name, dep in all_deps.items() if not dep.owner.repo_name]),
            external = sorted([name for name, dep in all_deps.items() if dep.owner.repo_name]),
            manifest = manifest,
            resolved = depset(transitive = [
                target[_ResolvedCratesInfo].crates
                for target in ctx.attr.crates + ctx.attr.tests
            ]),
        ),
    ]

_cargo_package_gen = rule(
    implementation = _cargo_package_gen_impl,
    attrs = {
        "crates": attr.label_list(
            providers = [CrateInfo],
            aspects = [_resolved_crates_aspect],
        ),
        "description": attr.string(),
        "package_name": attr.string(mandatory = True),
        "readme": attr.label(allow_single_file = True),
        "tests": attr.label_list(
            providers = [CrateInfo],
            aspects = [_resolved_crates_aspect],
        ),
    },
)

def _cargo_package_impl(name, visibility, manifest, package_name, description, readme):  # buildifier: disable=unused-variable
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
        description = description,
        readme = readme,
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
        "description": attr.string(configurable = False),
        "manifest": attr.label(mandatory = True, configurable = False),
        "package_name": attr.string(configurable = False),
        "readme": attr.label(configurable = False),
    },
)

def cargo_package(package_name = None, description = None, readme = None, **kwargs):
    """Generates the Cargo.toml for the Rust crates in the current package.

    Defines `cargo`, which updates the manifest, and `cargo_test`, which checks
    it. A legacy macro, so that `Cargo.toml` resolves in the calling package.

    Args:
      package_name: Cargo package name. Defaults to the package path with `/`
        and `_` replaced by `-`.
      description: Summary shown on crates.io. crates.io requires one, so a
        package without a description is marked `publish = false`.
      readme: Markdown file crates.io shows on the package's page, such as
        `"//:README.md"`. cargo copies it into the published crate.
      **kwargs: Passed to the underlying macro.
    """

    if native.repo_name():
        return
    _cargo_package(
        name = "cargo",
        manifest = "Cargo.toml",
        package_name = package_name,
        description = description,
        readme = readme,
        **kwargs
    )

def _cargo_workspace_gen_impl(ctx):
    members = []
    libs = {}
    internal = {}
    external = {}
    resolved = []
    publishable = {}
    published = []

    # Lock inputs by their path in the workspace.
    files = {f.short_path: f for f in ctx.files.srcs}
    for target in ctx.attr.members:
        info = target[_CargoPackageInfo]
        resolved.append(info.resolved)
        if not info.path:
            continue
        members.append(struct(path = info.path, package = info.package, lib = info.lib))
        files[info.path + "/Cargo.toml"] = info.manifest
        if info.lib:
            if info.lib in libs:
                fail("crate `{}` is defined in both {} and {}".format(info.lib, libs[info.lib], info.path))
            libs[info.lib] = info.path
            publishable[info.lib] = info.publish
        if info.publish:
            published.append(info)
        for name in info.internal:
            internal[name] = info.path
        for name in info.external:
            external[name] = True

    for name, user in internal.items():
        if name not in libs:
            fail("{} uses crate `{}`, which is outside the Cargo workspace".format(user, name))

    # crates.io rejects a crate whose dependencies, dev-dependencies included,
    # aren't on crates.io, so catch that here rather than when publishing.
    for info in published:
        for name in info.internal:
            if not publishable[name]:
                fail("{} is published to crates.io but uses crate `{}`, which is not; give `cargo_package()` in {} a description".format(
                    info.path,
                    name,
                    libs[name],
                ))

    # A direct dependency without a version means the aspect missed
    # crate_universe's targets, which would leave the lock unpinned unnoticed.
    pins = sorted(depset(transitive = resolved).to_list())
    pinned = {name.replace("-", "_"): True for name, _ in pins}
    for name in external:
        if name not in pinned:
            fail("crate `{}` has no version from crate_universe's `crate-name=` tag".format(name))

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
    files["Cargo.toml"] = manifest

    spec = ctx.actions.declare_file(ctx.label.name + ".lock.json")
    ctx.actions.write(spec, json.encode(struct(
        files = {path: f.path for path, f in files.items()},
        resolved = pins,
    )))
    toolchain = ctx.toolchains["@rules_rust//rust:toolchain_type"]
    lock = ctx.actions.declare_file(ctx.label.name + ".lock")
    ctx.actions.run(
        executable = ctx.executable._locker,
        arguments = [spec.path, lock.path],
        inputs = depset([spec] + files.values(), transitive = [toolchain.all_files]),
        outputs = [lock],
        env = {"CARGO": toolchain.cargo.path, "RUSTC": toolchain.rustc.path},
        # Keeps PATH and any --action_env, such as a proxy, for cargo.
        use_default_shell_env = True,
        # cargo reads the crates.io index.
        execution_requirements = {"requires-network": "1"},
        mnemonic = "CargoLock",
        progress_message = "Generating %{output}",
    )
    return [
        DefaultInfo(files = depset([manifest])),
        OutputGroupInfo(lock = depset([lock])),
    ]

_cargo_workspace_gen = rule(
    implementation = _cargo_workspace_gen_impl,
    attrs = {
        "license": attr.string(),
        "members": attr.label_list(providers = [_CargoPackageInfo]),
        "module": attr.label(allow_single_file = True, mandatory = True),
        "repository": attr.string(),
        "srcs": attr.label_list(
            allow_files = True,
            doc = "Checked-in files cargo reads besides the manifests.",
        ),
        "_generator": attr.label(
            default = Label("//tools/cargo:cargo_gen"),
            executable = True,
            cfg = "exec",
        ),
        "_locker": attr.label(
            default = Label("//tools/cargo:cargo_lock"),
            executable = True,
            cfg = "exec",
        ),
    },
    toolchains = ["@rules_rust//rust:toolchain_type"],
)

def cargo_workspace(name, include = ["**"], exclude = [], license = None, repository = None):
    """Generates the root Cargo.toml and Cargo.lock and updates every manifest.

    Belongs in the root BUILD file, beside MODULE.bazel. Every subpackage
    matched by `include` and `exclude` must call `cargo_package()`; a missing
    call fails at loading time.

    Cargo.lock comes from the generated manifests and the checked-in lock, with
    every crate both builds use pinned to Bazel's version. Generating it runs
    the toolchain's cargo, which needs network access.

    Args:
      name: Target that updates Cargo.lock and every manifest.
      include: Subpackage globs, as for `subpackages()`.
      exclude: Subpackage globs to leave out, as for `subpackages()`.
      license: SPDX license expression for every package.
      repository: Repository URL for every package.
    """
    if native.package_name():
        fail("cargo_workspace() belongs in the root BUILD file")

    if native.repo_name():
        return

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
        # A glob, unlike a label, tolerates a missing file, so a deleted
        # Cargo.lock regenerates and the config stays optional.
        #
        # Cargo also reads `.cargo/config.toml` in the workspace's ancestor
        # directories. Those lie outside Bazel's view, so the lock ignores them.
        srcs = native.glob(["Cargo.lock", ".cargo/config.toml"], allow_empty = True),
        testonly = True,
    )
    native.filegroup(
        name = name + "_lock_gen",
        srcs = [":{}_gen".format(name)],
        output_group = "lock",
        testonly = True,
    )
    write_source_files(
        name = name,
        files = {
            "Cargo.lock": ":{}_lock_gen".format(name),
            "Cargo.toml": ":{}_gen".format(name),
        },
        additional_update_targets = ["//{}:cargo".format(p) for p in packages],
        testonly = True,
    )
