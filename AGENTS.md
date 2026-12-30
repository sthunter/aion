# AGENTS.md (Aion development)

This file covers developing the Aion repository. It is separate from the
generated `AGENTS.md` that `aion init` writes inside a sound library
([`crates/engine/src/init/library-guide.md`](crates/engine/src/init/library-guide.md)).

Aion is a two-crate Rust workspace (`aion-engine`, `aion-cli`, edition 2024)
targeting macOS, with SuperCollider `3.14.1` as the tested baseline.

## Where to look

- [docs/development.md](docs/development.md) — crate and module boundaries (CLI,
  engine, library template, playback, terminal), checkout vs installed binary,
  focused checks, test dependencies, and timing-sensitive isolation.
- [docs/troubleshooting.md](docs/troubleshooting.md) — symptom-based checks,
  safe session-scoped recovery, and `Ctrl-C` / `Ctrl-Z` / `Ctrl-\` caveats.
- [OP-5-checklist.md](OP-5-checklist.md) — manual listening, terminal display,
  and Digitakt MKI checks (also `shogen show OP-5`).

## Working rules

- Run `shogen status` first if Shogen tracks this checkout.
- Keep tests and manual experiments in disposable directories (`mktemp -d` or
  `tempfile::TempDir`). Do not modify user libraries or `~/.config/aion/`; use
  `XDG_CONFIG_HOME` when testing themes.
- Never trigger audible playback or real MIDI in automation. `AION_SILENT=1`
  mutes audio after the limiter, **still opens the audio device**, and **still
  sends MIDI**. Use `aion check` or `aion export <file.js> --pattern` for
  device-free checks.
- Build and run the checkout binary explicitly instead of assuming `aion` on
  `PATH` matches this tree:

  ```sh
  cargo build --locked -p aion-cli --bin aion
  ./target/debug/aion --version
  ```

- Prefer focused checks while iterating, and run timing-sensitive suites in
  isolation (see [docs/development.md](docs/development.md#running-checks)).
- Baseline verification commands:

  ```sh
  cargo fmt --check
  cargo clippy --all-targets --locked -- -D warnings
  cargo test --locked -p aion-cli --bin aion monitor
  cargo test --locked -p aion-engine --lib timeline
  cargo test --locked -p aion-cli --test terminal
  ```

- Preserve existing behavior in
  [`crates/engine/src/init/library-guide.md`](crates/engine/src/init/library-guide.md)
  unless intentionally updating the generated library guide.
- Keep agent-focused instructions out of musician-facing docs and CLI help.
