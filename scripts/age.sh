#!/bin/sh
# Every crate in Cargo.lock was released at least 14 days ago. Needs network; asks crates.io at most once a
# second, as its data access policy requests.
set -eu
cd "$(dirname "$0")/.."

cutoff=$(date -u -v-14d +%Y-%m-%d 2>/dev/null || date -u -d '14 days ago' +%Y-%m-%d)
status=0
for crate in $(awk '/^name = /{n=$3} /^version = /{v=$3} /^source = "registry/{gsub(/"/,"",n); gsub(/"/,"",v); print n "@" v}' Cargo.lock); do
  name=${crate%@*}
  version=${crate#*@}
  released=$(curl -fsS -A 'bot-ci-age-check' "https://crates.io/api/v1/crates/$name/$version" | jq -r '.version.created_at[0:10]')
  if [ "$released" \> "$cutoff" ]; then
    echo "age: $name $version was released on $released, after $cutoff; pin an older version"
    status=1
  fi
  sleep 1
done
[ $status -eq 0 ] && echo "age: every locked crate was released on or before $cutoff"
exit $status
