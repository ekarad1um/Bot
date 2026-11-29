//! The `bot` binary.

fn main() -> std::process::ExitCode {
    daemon::cli::run(std::env::args().skip(1).collect())
}
