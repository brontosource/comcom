# Releasing comcom

Each release publishes comcom in two places:

- **crates.io**: every crate in the Cargo workspace, so that
  `cargo install comcom-cli` works.
- **The Bazel Central Registry (BCR)**: the `comcom` Bazel module, so that other
  modules can `bazel_dep(name = "comcom", ...)`.

Pushing a semver version tag does both through
[`release.yml`](../.github/workflows/release.yml).

## Cutting a release

1. Set the new version in `MODULE.bazel`'s `module()` call. It is the only
   place the version is written by hand: the Cargo manifests are generated
   from it.
2. Regenerate the Cargo files:

   ```bash
   bazel run //:cargo
   ```

   CI's diff tests fail if the checked-in `Cargo.toml` and `Cargo.lock` files
   don't match what this generates.
3. Merge the change to `main` and wait for CI to pass.
4. Tag the merged commit with the bare version. There should be no `v` prefix. That is,
   "1.2.3" rather than "v1.2.3". Then, push the tag:

   ```bash
   git tag 0.2.0 <commit on main>
   ```

   ```bash
   git push origin 0.2.0
   ```

The release workflow then:

1. Checks that the tag is on `main` and matches the version of every
   published crate.
2. Publishes the crates to crates.io.
3. Opens a pull request against
   [bazelbuild/bazel-central-registry](https://github.com/bazelbuild/bazel-central-registry)
   adding the new version, built from the templates in [`.bcr`](../.bcr). The
   BCR's CI builds the module on the platforms
   [`.bcr/presubmit.yml`](../.bcr/presubmit.yml) lists, and one of the
   module's maintainers approves it (see [the BCR](#the-bcr) below). The BCR's
   bot merges it once it is approved and its checks pass.

If the crates.io publish fails, the BCR step doesn't run. If the BCR step fails
on its own, rerun it from the **Publish to BCR** workflow's **Run workflow**
button on the Actions tab, giving the tag. A retry reads the `.bcr` templates
as they were at the tag; if the templates were the problem, fix them on `main`
and give `main` as the templates ref.

## One-time setup

### crates.io

The workflow publishes with
[trusted publishing](https://crates.io/docs/trusted-publishing): GitHub
Actions proves to crates.io which repository and workflow it is running, so we
don't need any API tokens stored in the repository. Trusted publishing only
applies to crates that already exist on crates.io, so each crate needs a first
version published by hand:

1. Sign in to crates.io and create an API token with the `publish-new` and
   `publish-update` scopes.
2. From a checkout of the release's tag, publish the workspace with that
   token in the `CARGO_REGISTRY_TOKEN` environment variable. `--workspace`
   publishes the crates in dependency order:

   ```bash
   bazel run @rules_rust//tools/upstream_wrapper:cargo -- publish --workspace --locked
   ```

3. On each crate's page on crates.io, go to **Settings → Trusted Publishing**
   and add a GitHub publisher with owner `brontosource`, repository `comcom`
   and workflow `release.yml`. Leave the environment empty.
4. Add a BrontoSource GitHub team as an owner of each crate, so that the crate
   doesn't belong to one person's account:

   ```bash
   cargo owner --add github:brontosource:<team> <crate>
   ```

5. Delete the API token.

A crate added to the workspace later needs the same first publish before the
next release tag. Otherwise the workflow's publish stops at that crate.

### The BCR

The [Publish to BCR](../.github/workflows/publish_bcr.yml) workflow uses
[publish-to-bcr](https://github.com/bazel-contrib/publish-to-bcr). It pushes
the new entry to a branch of a fork of the registry, then opens a pull request
from that branch. It needs:

1. **A fork of the registry**: fork
   [bazelbuild/bazel-central-registry](https://github.com/bazelbuild/bazel-central-registry)
   into the `brontosource` organization, keeping the name
   `bazel-central-registry`. The workflow's `registry_fork` input names it.
2. **A token to push to the fork and open the pull request**: create a
   [classic personal access token](https://docs.github.com/en/authentication/keeping-your-account-and-data-secure/managing-your-personal-access-tokens#creating-a-personal-access-token-classic)
   with the `repo` and `workflow` scopes. Fine-grained tokens can't open pull
   requests against public repositories their owner doesn't own. The token's account
   must be able to push to the fork, and the pull requests are opened as that
   account, so use a machine account belonging to BrontoSource rather than a
   person's.
3. **The secret**: save the token as the `BCR_PUBLISH_TOKEN` secret under the
   repository's **Settings → Secrets and variables → Actions**.

When the token expires, create a new one and replace the secret. A publish
that fails for an expired token can be rerun once it is replaced.

The GitHub accounts in
[`.bcr/metadata.template.json`](../.bcr/metadata.template.json) are the module's
maintainers. The BCR's bot @-pings them on each new version's pull request,
and a maintainer approves it with an ordinary GitHub review. The BCR accepts
only individual usernames there, not teams. A maintainer can't approve a pull
request they opened, which is another reason the token belongs to a machine
account. The workflow opens its pull requests ready for review, since only
their author could take them out of draft.

The first version adds a new module, which a BCR maintainer approves.

To add or remove a maintainer, edit the template; the change applies from the
next release. Look up an account's numeric ID, which the BCR uses in case the
username changes, with `gh api users/<username> --jq .id`.

## Changing crate dependencies

The `crate.spec` calls in `MODULE.bazel` resolve to the versions pinned in
`crates.Cargo.lock` and `crates.lock.json`. Modules that depend on comcom can't
resolve crates themselves, so these lockfiles ship with every release. After
adding, removing or changing a `crate.spec`, update them and the Cargo files:

```bash
CARGO_BAZEL_REPIN=1 bazel mod deps
```

```bash
bazel run //:cargo
```

Dev dependencies, declared with `dev_dependency = True`, aren't published, so
they have no lockfile.
