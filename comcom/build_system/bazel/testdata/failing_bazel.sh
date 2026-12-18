#!/bin/sh
# A fake `bazel` for tests that prints to both streams and fails.
echo "fake stdout data"
echo "ERROR: fake bazel failure" >&2
exit 2
