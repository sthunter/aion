# Developing Aion

Aion is a macOS Rust workspace (`resolver = "3"`, edition 2024) with two crates:
`aion-engine` (library) and `aion-cli` (the `aion` binary). SuperCollider
`3.14.1` is the tested baseline.

For symptom-based fixes and signal caveats, see
[troubleshooting.md](troubleshooting.md). For physical listening, real terminal
rendering, and Digitakt MKI verification, see
[OP-5-checklist.md](../OP-5-checklist.md).

## Architecture and boundaries

### CLI (`crates/cli/src/`)

| File | Responsibility |
| --- | --- |
| `main.rs` | `clap` subcommands (`init`, `check`, `inspect`, `export`, `play`, `analyze`), `--json` handling, exit codes (`0` ok, `1` failure, `2` usage), and live playback event loop. |
| `presentation.rs` | Chooses `Json`, `Plain`, or `Monitor { keys }` once at startup from flags, `TERM`, TTY detection, and foreground status. Never depends on `AION_SILENT`. |
| `signals.rs` | `SIGINT` / `SIGTERM` / `SIGHUP` graceful stop (with a ~1 s grace window before forcing exit on a second signal), `SIGQUIT` immediate `_exit` without a macOS crash report, and `SIGTSTP` / `SIGCONT` job control. |
| `keyboard.rs` | Raw / no-echo `termios` handling for `Space` during interactive pattern loops, foreground polling, and terminal restoration on exit, suspension, or `SIGQUIT`. Single-sound auditions leave terminal settings alone. |

### Engine (`crates/engine/src/`)

| File(s) | Responsibility |
| --- | --- |
| `lib.rs` | Public module exports for `aion-engine`. |
| `config.rs` | Parses `aion.json` (`sc_version`, `headroom_dbfs`, `audio_device`, `midi_device`, `midi_offset_ms`, `sc_path`) with `deny_unknown_fields` and validates `midi_offset_ms` within `-200..=200`. |
| `supercollider.rs` | Resolves `sclang` and `scsynth` in order: `sc_path` in `aion.json`, `AION_SC_DIR`, `PATH`, `/Applications/SuperCollider.app`. Reads versions via `<binary> -v` and warns on pin mismatch. |
| `sclang.rs`, `sclang/compile.scd` | Compiles SuperCollider engines to `.scsyndef` files and extracts parameter specs. |
| `engines.rs`, `engines/cache.rs`, `engines/source.rs` | Engine discovery, source parsing, and SynthDef caching. |
| `js.rs`, `js/api.js`, `js/locate.rs`, `js/read.rs`, `js/tokens.rs` | Embedded `rquickjs` runtime for evaluating sounds, batches, and patterns with source locations. |
| `pattern.rs` | Pattern, track, step, tie, and seed data model (`STEPS_PER_BAR`, parameter limits). |
| `check.rs`, `diagnostic.rs`, `report.rs` | Library validation, inspection types, structured diagnostics, and JSON report envelopes. |
| `export.rs`, `export/bounce.rs`, `render.rs`, `master.rs`, `wav.rs` | Offline `scsynth -N` rendering at 48 kHz, mono/stereo profiles, normalization, dithering, and WAV encoding. |
| `analyze.rs`, `analyze/` | Offline WAV analysis (`loudness.rs`, `onsets.rs`, `spectrum.rs`). Needs no library or SuperCollider. |
| `osc.rs` | OSC message encoding, decoding, bundles, and timestamps. |

### Library template (`crates/engine/src/init.rs`, `crates/engine/src/init/`)

`aion init` writes `aion.json`, `.gitignore`, `patterns/first.js`, four starter
engines (`kick.scd`, `snare.scd`, `hat.scd`, `bass.scd`), and `AGENTS.md` (from
`crates/engine/src/init/library-guide.md`).

Keep the two `AGENTS.md` files distinct:

- Root [`AGENTS.md`](../AGENTS.md) is for contributors developing Aion itself.
- Generated library `AGENTS.md` (`crates/engine/src/init/library-guide.md`)
  covers designing sounds, iterating on patterns, validating, and safe playback
  inside a musician's sound library.

### Playback (`crates/engine/src/`)

| File(s) | Responsibility |
| --- | --- |
| `play.rs`, `reload.rs` | Orchestrates live playback, live reload on save, and keeping the last valid pattern or sound playing when a save fails. |
| `timeline.rs` | Transport state (`Playing`, `Pausing`, `Paused`, `Resuming`), bar/step scheduling, and resume position. |
| `live.rs`, `live/bus.rs`, `live/server.rs`, `live/master.scd`, `live/master.scsyndef` | Supervises `scsynth` behind the `aion-master` safety bus (`CEILING` at `-1 dBFS` / `0.891_250_9`, `/aion/levels` and `/aion/loudest` every 50 ms, `AION_SILENT=1` muting after the limiter, restarts up to 3 times on crash). `server.rs` launches `scsynth` in its own process group. |
| `process.rs` | `Guarded` child wrapper with a `/bin/sh` watchdog that kills `scsynth` when its stdin closes, and `Scratch` temp directories. |
| `meter.rs` | Coarse 40-column RMS envelope (50 ms intervals, 2 s rolling window for `Mix` or expanding span for a single sound). |
| `midi.rs` | CoreMIDI port watcher thread, scheduled notes, clock, Start, Continue, and Stop, with `midi_offset_ms` applied. |

### Terminal monitor (`crates/cli/src/monitor.rs`, `crates/cli/src/monitor/`)

| File | Responsibility |
| --- | --- |
| `monitor.rs` | Pure frame renderer: takes `View` / `Audition`, `Size`, and `Style` and produces terminal lines. No clock, environment, or I/O calls. |
| `monitor/live.rs` | Live monitor state (`Desk`, `Monitor`), clipping tracking per bar, reload/pending status, and frame pacing. |
| `monitor/strip.rs` | Braille (UTF-8, non-CJK) or ASCII (`.`, `:`, `*`, `#`) level strip. `Mix` thresholds: `-60, -26, -17, -10` dBFS; single sound: `-60, -45, -30, -15` dBFS. Blank cells are spaces (not U+2800). |
| `monitor/theme.rs` | Reads optional `theme.json` from `$XDG_CONFIG_HOME/aion/` (if absolute) or `~/.config/aion/`. Never creates the file; ignored in `--plain`, `--json`, and pipes. |

## Checkout vs installed binary

Do not assume bare `aion` on `PATH` is built from this checkout. Check with
`which aion` and `aion --version`.

Build the checkout binary with locked dependencies:

```sh
cargo build --locked -p aion-cli --bin aion
```

Run it from a disposable library directory without touching your installed copy:

```sh
tmp=$(mktemp -d)
./target/debug/aion init "$tmp/lib"
cd "$tmp/lib"
/path/to/checkout/target/debug/aion check
```

Or run via Cargo:

```sh
cargo run --locked -p aion-cli --bin aion -- --help
```

To replace your installed Cargo binary intentionally:

```sh
cargo install --path crates/cli
```

Integration tests under `crates/cli/tests/` always invoke
`env!("CARGO_BIN_EXE_aion")`, never the binary on `PATH`.

## Safety rules for local testing

- Always use disposable directories (`mktemp -d` or `tempfile::TempDir`). Do not
  run experiments inside a real music library.
- Set `XDG_CONFIG_HOME` to a temp directory when testing `theme.json` so
  `~/.config/aion/` is untouched.
- `AION_SILENT=1` only mutes audio output after the safety-bus limiter. It
  **still opens the audio device** and **still sends MIDI notes, clock, Start,
  Continue, and Stop**.
- Use `aion check` or `aion export <file.js> --pattern` when you want zero audio
  device and zero MIDI interaction.

## Running checks

### Prerequisites

- macOS with a Rust toolchain (`cargo`, `rustc`).
- SuperCollider (`3.14.1` baseline) for tests marked **SC** below. If installed
  outside `/Applications/SuperCollider.app` or `PATH`, pass `AION_SC_DIR=/path/to/dir`.
- `/bin/dash` (present on macOS) for pseudo-terminal tests in `terminal.rs` and
  `keyboard::tests`.

### Standard commands

| Check | Command |
| --- | --- |
| Formatting | `cargo fmt --check` |
| Lint | `cargo clippy --all-targets --locked -- -D warnings` |
| Monitor unit tests | `cargo test --locked -p aion-cli --bin aion monitor` |
| Timeline unit tests | `cargo test --locked -p aion-engine --lib timeline` |
| Terminal integration tests | `cargo test --locked -p aion-cli --test terminal` |
| Full workspace | `cargo test --locked --workspace` |

### Test dependency matrix

| Target / suite | Needs SC | Needs PTY / terminal | Needs virtual MIDI | Timing-sensitive |
| --- | --- | --- | --- | --- |
| `cargo test --locked -p aion-cli --bin aion monitor` | No | No | No | No |
| `cargo test --locked -p aion-cli --bin aion presentation` | No | No | No | No |
| `cargo test --locked -p aion-cli --bin aion keyboard` | No | Spawns its own PTY (`dash`) | No | Yes |
| `cargo test --locked -p aion-cli --bin aion signals` | Yes (`AION_SILENT=1`) | No | Creates virtual port | Yes |
| `cargo test --locked -p aion-engine --lib timeline` | No | No | No | No |
| `cargo test --locked -p aion-engine --lib midi::refused` | Yes (`AION_SILENT=1`) | No | Creates virtual port | Yes (self-isolates per process) |
| `crates/engine/tests/config.rs`, `js_patterns.rs`, `report.rs`, `supercollider.rs` | No (mock executables) | No | No | No |
| `crates/engine/tests/analyze.rs`, `sclang_worker.rs`, `sound_export.rs`, `pattern_export.rs` | Yes (offline `-N`; one live muted test in `pattern_export.rs`) | No | No | Low |
| `crates/engine/tests/live_server.rs`, `live_reload.rs`, `playback.rs` | Yes (`AION_SILENT=1`) | No | No | Yes |
| `crates/engine/tests/midi_out.rs` | Yes (`AION_SILENT=1`) | No | Creates virtual port | Yes |
| `crates/cli/tests/cli.rs`, `analyze.rs` | No | No | No | No |
| `crates/cli/tests/check.rs`, `export.rs`, `init.rs` | Yes (offline `-N`; muted `play` in `init.rs`) | No | No | Low |
| `crates/cli/tests/play.rs`, `e2e.rs` | Yes (`AION_SILENT=1`) | No | `e2e.rs` creates virtual port | Yes |
| `crates/cli/tests/terminal.rs` | Yes (`AION_SILENT=1`) | Spawns its own PTY (`dash`) | No | Yes |

### Running timing-sensitive suites in isolation

Tests that drive live `scsynth`, CoreMIDI virtual ports, `SIGTSTP`/`SIGINT`, or
pseudo-terminals can contend for CPU, audio buffers, or CoreMIDI clients when
run alongside the rest of the workspace.

Run them one target at a time, with `--test-threads=1` when diagnosing flakes:

```sh
cargo test --locked -p aion-engine --test playback -- --test-threads=1
cargo test --locked -p aion-engine --test live_reload -- --test-threads=1
cargo test --locked -p aion-engine --test midi_out -- --test-threads=1
cargo test --locked -p aion-engine --lib midi::refused -- --test-threads=1
cargo test --locked -p aion-cli --bin aion keyboard -- --test-threads=1
cargo test --locked -p aion-cli --bin aion signals -- --test-threads=1
cargo test --locked -p aion-cli --test terminal -- --test-threads=1
```

Note that `keyboard::tests::watches_until_a_signal`,
`signals::tests::pauses_until_a_signal`, and
`midi::refused::a_port_for_another_process` are helper entry points spawned by
other tests in their own binary; do not run them directly.

## Known issues and physical checks

Automated tests stay muted, use virtual MIDI destinations, and drive `dash`
pseudo-terminals. They cannot verify audible output, speaker/AirPlay/Bluetooth
delay, real Digitakt clock/Continue/Start behavior, or font rendering across
terminal apps. Use [OP-5-checklist.md](../OP-5-checklist.md) for those checks.

Known open issues tracked in Shogen (relevant when working on playback, signals,
or troubleshooting):

- `T-62`: CoreMIDI can refuse a client (`-304` or `-2`) for the lifetime of one
  process; restarting Aion clears it.
- `T-63`: `Ctrl-\` (`SIGQUIT`) kills the `process.rs` watchdog before it sees
  EOF, which can leave `scsynth` running.
- `T-65`: `Ctrl-Z` suspends `aion` without stopping held `scsynth` voices or
  sending MIDI note-offs / Stop first.
- `#578`: After `Ctrl-Z` and `fg` during a `--sound` audition, the held trace
  span can show a false gap until the next audition.
- OP-5 minor display notes: cursor flicker over filename/swing in some
  terminals, and truncated `Playing last valid pattern` text at 80 and 132
  columns.
