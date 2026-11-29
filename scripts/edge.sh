#!/bin/sh
# scripts/edge.sh [SCENARIOS]: static aarch64 builds of the daemon, of the soak test's measure of its start,
# memory and CPU, of faux-acp and of the eval runner, and the SCENARIOS folder if given, in one directory to copy
# to a board. Runs on Linux aarch64 and prints the directory. On the board, in it, with NAME the folder's name:
#   BOT_EDGE=1 BOT_SOAK_FAUX_ACP=$PWD/faux-acp ./measure --nocapture \
#     --exact the_daemon_starts_within_a_second_and_stays_small_and_cheap
#   GEMINI_API_KEY=... ./evals NAME --arm main --core-trials 1 --max-calls 6 --out results.jsonl
set -eu
# The caller's SCENARIOS, resolved before the cd; a missing one stops the script before the builds.
scenarios=${1:+$(CDPATH= cd -- "$1" && pwd)}
cd "$(dirname "$0")/.."

target=aarch64-unknown-linux-musl
export CC_aarch64_unknown_linux_musl=${CC_aarch64_unknown_linux_musl:-musl-gcc}
bot=$(scripts/musl.sh)
built=$(dirname "$bot")
kit=$(dirname "$built")/edge-kit
cargo build --release --locked --target $target -p evals --bins >&2
# Cargo names a test's binary by a hash; it says where it put it.
measure=$(cargo test --release --locked --target $target -p evals --test soak --no-run 2>&1 |
  sed -n 's/.*Executable tests\/soak.rs (\(.*\))/\1/p')
[ -x "$measure" ] || { echo "cargo did not say where the measure is" >&2; exit 1; }

mkdir -p "$kit"
cp "$bot" "$built/faux-acp" "$built/evals" "$kit/"
cp "$measure" "$kit/measure"
[ -z "$scenarios" ] || cp -R "$scenarios" "$kit/"
echo "$kit"
