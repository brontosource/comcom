#!/bin/sh
# A fake `bazel` for tests: answers `info workspace` on stdout, with progress
# on stderr like Bazel's.
echo "Loading: fake progress" >&2
echo "/fake/workspace"
