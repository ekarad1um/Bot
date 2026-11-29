#!/bin/sh
# Every registry dependency of every crate is pinned to an exact version.
set -eu
cd "$(dirname "$0")/.."

deps=$(cargo metadata --format-version 1 --no-deps --locked |
  jq -r '.packages[].dependencies[] | select(.source != null) | "\(.name) \(.req)"' | sort -u)

status=0
echo "$deps" | while read -r name req; do
  case "$req" in
    =*) ;;
    *) echo "deps: $name is \"$req\"; pin an exact version in [workspace.dependencies]"; exit 1 ;;
  esac
done || status=1
[ $status -eq 0 ] && echo "deps: $(echo "$deps" | wc -l | tr -d ' ') direct dependencies, all pinned"
exit $status
