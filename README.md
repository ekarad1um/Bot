# Bot

A personal agent in one small Rust binary. Talk to it from a terminal, a web page or anything that speaks its WebSocket protocol; it answers on a fast model and hands longer work to coding agents over ACP (Claude Code, Codex, pi, goose, OpenCode). One owner, one conversation, one memory.

## Requirements

- Linux or macOS, and an API key for a model: `bot init` sets up Gemini, and any OpenAI-compatible or Anthropic endpoint can be configured instead.
- To build: Rust 1.96 or newer, and Node 22.12 or newer with npm for the web page.
- For delegated work: an ACP agent, installed and logged in.

## Build

```sh
scripts/web.sh                              # the web page, into webui/dist
cargo build --release --locked -p daemon    # target/release/bot
```

Without Node: `cargo build --release --locked -p daemon --no-default-features`. A static aarch64 Linux build: `scripts/musl.sh`.

## Run

```sh
bot init                                    # creates ~/.bot, or $BOT_HOME; bot init --agent claude picks the agent
export GEMINI_API_KEY=...
bot serve                                   # listens on 127.0.0.1:7878
bot chat                                    # in another terminal
```

The web page is at `http://127.0.0.1:7878/` and asks once for the contents of `~/.bot/secrets/webui.token`. The configuration is `~/.bot/config.toml`; `bot probe` checks that each profile's agent holds its limits.

## Develop

`scripts/ci.sh` runs the checks: the web page's checks and build, format, lints, tests, line budgets and exact dependency pins. It needs `tokei` and `jq`. `scripts/age.sh` checks that every locked crate was released at least 14 days ago.

## License

MIT; see [LICENSE](LICENSE).
