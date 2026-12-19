#!/usr/bin/env bash
# Prints the notes of one release: the body of its section in CHANGELOG.md,
# the lines after "## <version>" up to the next "## " heading, without the
# blank lines around them. Fails when the section is missing or empty, so a
# version is never released without notes.
#
# Usage: bash scripts/release-notes.sh <version>
set -euo pipefail

if [ "$#" -ne 1 ]; then
  echo "usage: bash scripts/release-notes.sh <version>" >&2
  exit 2
fi
version="$1"
changelog="$(dirname "$0")/../CHANGELOG.md"

notes=$(awk -v heading="## $version" '
  index($0, "## ") == 1 {
    if (found) exit
    if ($0 == heading || index($0, heading " ") == 1) { found = 1; next }
  }
  found { print }
' "$changelog" | sed -e '/./,$!d')
# The command substitution has dropped the trailing blank lines.

if [ -z "$notes" ]; then
  echo "CHANGELOG.md has no notes under \"## $version\"" >&2
  exit 1
fi
printf '%s\n' "$notes"
