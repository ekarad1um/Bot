#!/bin/sh
# Line budgets: Rust code lines in each crate's src/, without blanks, comments or tests.rs files, and the
# WebUI's lines. Code over budget fails; simplify it, do not raise the budget.
set -eu
cd "$(dirname "$0")/.."

count() {
  tokei "crates/$1/src" --exclude tests.rs --types Rust --output json | jq '.Rust.code // 0'
}

status=0
total=0
for entry in llm:1183 agent:548 tools:984 acp:648 daemon:6137; do
  crate=${entry%%:*}
  budget=${entry#*:}
  lines=$(count "$crate")
  total=$((total + lines))
  mark=ok
  if [ "$lines" -gt "$budget" ]; then
    mark=OVER
    status=1
  fi
  printf '%-8s %5d / %5d  %s\n' "$crate" "$lines" "$budget" "$mark"
done
mark=ok
if [ "$total" -gt 9500 ]; then
  mark=OVER
  status=1
fi
printf '%-8s %5d / %5d  %s (hard cap)\n' total "$total" 9500 "$mark"
printf '%-8s %5d          outside the budget\n' evals "$(count evals)"

# The WebUI's budget: webui/src without the generated protocol types, the tests and the measures, none of which
# the embedded build holds.
web=$(tokei webui/src --exclude protocol.ts --exclude '*.test.ts' --exclude measure.ts --types TypeScript,Svelte,CSS --output json | jq '.Total.code // 0')
mark=ok
if [ "$web" -gt 1605 ]; then
  mark=OVER
  status=1
fi
printf '%-8s %5d / %5d  %s\n' webui "$web" 1605 "$mark"
exit $status
