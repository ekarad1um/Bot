#!/bin/sh
# The WebUI: its packages as locked, its types, its tests, its build into webui/dist, and the size of what
# ships against a 150 KB gzipped budget.
set -eu
cd "$(dirname "$0")/../webui"

# npm notes what it installed in node_modules/.package-lock.json; install again only when asked for more.
installed=node_modules/.package-lock.json
if ! [ "$installed" -nt package-lock.json ] || ! [ "$installed" -nt package.json ]; then
  # No package's install script runs: none here needs one, and one is where a bad release would start.
  npm ci --ignore-scripts --no-audit --no-fund
fi
npm run --silent check
npm run --silent test
npm run --silent build

size=0
for file in $(find dist -type f); do
  size=$((size + $(gzip -9 -c "$file" | wc -c)))
done
mark=ok
status=0
if [ "$size" -gt 150000 ]; then
  mark=OVER
  status=1
fi
printf '%-8s %6d / %6d  %s (bytes gzipped)\n' bundle "$size" 150000 "$mark"
exit $status
