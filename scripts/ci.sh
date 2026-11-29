#!/bin/sh
# The checks: the WebUI, format, lints, tests, line budgets and exact pins. The release-age check
# (scripts/age.sh) needs network and runs on its own, as does the static build (scripts/musl.sh).
set -eu
cd "$(dirname "$0")/.."

# The WebUI first, since the daemon embeds its build; BOT_WEBUI=kept takes the build that is there.
[ "${BOT_WEBUI:-}" = kept ] || scripts/web.sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
# The headless build, without the WebUI.
cargo clippy -p daemon --no-default-features --lib --bins --locked -- -D warnings
cargo test --workspace --locked
scripts/budget.sh
scripts/deps.sh
