#!/bin/sh
# A fake `ninja` for tests, run as `fake_ninja.sh -C <build-dir> ...` (or with
# just `--version`). It answers `-t compdb`, `-t targets` and `-t inputs` with
# the contents of compdb.json, targets and inputs in <build-dir>, and appends
# the arguments of any build to <build-dir>/builds, one build per line.
if [ "$1" = "--version" ]; then
  echo 1.13.2
  exit 0
fi
dir="$2"
shift 2
case "$1 $2" in
  "-t compdb") exec cat "$dir/compdb.json" ;;
  "-t targets") exec cat "$dir/targets" ;;
  "-t inputs") exec cat "$dir/inputs" ;;
esac
echo "$*" >> "$dir/builds"
