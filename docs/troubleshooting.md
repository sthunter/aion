# Troubleshooting Aion

Quick index of common failures, how to check them, how to recover only the
affected session, and what to expect once fixed.

For contributor architecture and test setup, see
[development.md](development.md). For manual listening and Digitakt checks, see
[OP-5-checklist.md](../OP-5-checklist.md).

## Jump table

- [Missing SuperCollider](#missing-supercollider)
- [Mismatched SuperCollider version](#mismatched-supercollider-version)
- [Silent audio](#silent-audio)
- [Unplugged headphones or disappeared audio device](#unplugged-headphones-or-disappeared-audio-device)
- [Missing `Mix` strip](#missing-mix-strip)
- [Clipping warning](#clipping-warning)
- [Unavailable MIDI port or CoreMIDI refusal](#unavailable-midi-port-or-coremidi-refusal)
- [Stuck notes](#stuck-notes)
- [Leftover `scsynth` process](#leftover-scsynth-process)
- [Terminal echo or line editing broken](#terminal-echo-or-line-editing-broken)
- [`Ctrl-C`, `Ctrl-Z`, and `Ctrl-\` caveats](#ctrl-c-ctrl-z-and-ctrl--caveats)

---

## Missing SuperCollider

**Symptom:** `aion init`, `check`, `export`, or `play` exits `1` with error code
`sc_not_found`, `sc_version_unreadable`, or `sclang_failed`.

**Check:** Aion looks for executable `sclang` and `scsynth` binaries in order:
1. `sc_path` in `aion.json` (relative paths are resolved from the library root)
2. `AION_SC_DIR` environment variable
3. `PATH`
4. `/Applications/SuperCollider.app` (`Contents/MacOS/sclang` and
   `Contents/Resources/scsynth`)

Because Aion checks each location in order, a missing `sc_path` or `AION_SC_DIR`
still falls through to `PATH` and `/Applications/SuperCollider.app` if they are
present.

Verify both binaries run and print a version:

```sh
/Applications/SuperCollider.app/Contents/MacOS/sclang -v
/Applications/SuperCollider.app/Contents/Resources/scsynth -v
```

If using a custom location, check `echo "$AION_SC_DIR"` and the `sc_path` field
in `aion.json`.

**Recovery:**
- Install SuperCollider (`brew install --cask supercollider`), or
- Point `AION_SC_DIR` or `sc_path` in `aion.json` at the `.app` bundle or
  directory containing executable `sclang` and `scsynth` binaries.
- If `sc_version_unreadable` reports a permission or launch failure on a newly
  installed app, run the binary once or reinstall SuperCollider.
- If `sclang_failed` says `sclang` quit while starting, launch SuperCollider
  once yourself to confirm it starts cleanly and its extensions compile (and
  check that your environment allows `sclang` to access its user support files).

**Expected result:** `aion check` runs cleanly and compiles changed engines
without `sc_not_found`, `sc_version_unreadable`, or `sclang_failed`.

---

## Mismatched SuperCollider version

**Symptom:** A warning on `aion.json` says `sclang` or `scsynth` at `<path>` is
version `<found>`, but the library pins `sc_version <pinned>; exports may not
be byte-identical`.

**Check:** Compare `sc_version` in `aion.json` with the output of `sclang -v`
and `scsynth -v` from the resolved installation.

**Recovery:**
- This is a warning, not an error. To match the library's tested baseline,
  install or point `AION_SC_DIR` / `sc_path` to the pinned version (`3.14.1` is
  Aion's tested baseline).
- Only update `sc_version` in `aion.json` when you intentionally want to move
  the library to the installed version and accept that exports may differ.

**Expected result:** The version warning disappears when both binaries match
`sc_version` in `aion.json`.

---

## Silent audio

**Symptom:** `aion play` runs and the playhead moves, but nothing is heard.

**Check:**
1. Look at the status line below the grid. If it says `Muted`, `AION_SILENT` is
   set (to anything non-empty other than `0`). Remember the `Mix` strip still
   moves while muted because levels are measured before muting.
2. Check the startup line to confirm which output device Aion opened (or
   whether it fell back to the macOS default output).
3. Check macOS output volume, mute state, and whether the pattern contains only
   MIDI tracks (MIDI-only patterns produce no Aion audio and show no `Mix`
   strip).
4. Check if `aion play` exited with `audio_device_not_found`, which prints the
   exact available output device names.

**Recovery:**
- Unset `AION_SILENT` (or pass `AION_SILENT=0`) when you want audible playback.
- Set `--device "<exact name>"` or update `audio_device` in `aion.json`, or
  remove `audio_device` to use the macOS default output.
- Confirm the chosen output is unmuted and turned up to a comfortable level.

**Expected result:** Status no longer says `Muted`, the startup line names the
intended output device, and audio plays in time with the playhead.

---

## Unplugged headphones or disappeared audio device

**Symptom:** Audio stops or fails on launch with `scsynth_failed`,
`audio_rate`, or `audio_device_not_found` after unplugging headphones or a USB
audio interface.

**Check:** Re-check macOS Sound output settings. When `scsynth` crashes or
loses its device, Aion's supervisor retries starting it up to 3 times (0 ms,
500 ms, and 2 s apart) before reporting failure.

**Recovery:**
1. Reconnect the headphones/interface (or switch to another output).
2. If `audio_device` in `aion.json` pins the disconnected device, either
   reconnect it, pass `--device "<available name>"`, or remove `audio_device`
   to use the default output.
3. Stop the failed or stalled run with `Ctrl-C` and restart `aion play`.

**Expected result:** `scsynth` boots with a valid sample rate and the startup
line reports the connected output device.

---

## Missing `Mix` strip

**Symptom:** `aion play` runs, but no `Mix` Braille/ASCII strip appears below
the grid.

**Check:** Verify which of these applies (from `presentation.rs`, `monitor.rs`,
and `strip.rs`):
- Output mode is not the interactive monitor: `--json`, `--plain`, `--once`, or
  playing a batch always omit the strip.
- Non-interactive terminal: stdin or stdout is piped/redirected, `aion` is in
  the background, or `TERM` is unset, `dumb`, or `unknown`.
- Single-sound audition: `aion play ... --sound <name>` labels the strip with
  the sound name instead of `Mix`.
- MIDI-only pattern: there are no Aion audio tracks to meter (`has_sounds` is
  false).
- Terminal too small: compact mode triggers at width `<= 32` or height `<= 6`;
  the strip is also hidden when tracks fill all available rows or when width
  cannot fit `10` label columns + `40` strip cells + the span suffix (e.g.
  `   2 s`, total 56 columns minimum).
- Startup / waiting for first report: no strip renders before the first level
  report arrives.

*(If the strip appears using `.`, `:`, `*`, and `#` instead of Braille dots,
your locale is non-UTF-8 or Chinese/Japanese/Korean — that is intentional to
avoid double-width glyph drift.)*

**Recovery:**
- Run `aion play <file.js>` in a foreground interactive terminal without
  `--plain`, `--json`, or `--once`.
- Enlarge the pane (at least 56 columns wide and tall enough for the header,
  playhead, tracks, `Mix`, and status line).
- Make sure the pattern has at least one Aion synth track.

**Expected result:** A 40-cell `Mix` strip appears below the tracks and moves
from right to left as sounds play (including while muted with `AION_SILENT=1`).

---

## Clipping warning

**Symptom:** A pink `Clipping  <N.N> dB too loud, lower amp` line appears below
the grid (while the `Mix` strip itself does not look pinned at the top).

**Check:** The safety-bus limiter (`CEILING` at `-1 dBFS`, `0.891_250_9`) runs
*before* the `Mix` strip measurement, so strip height never shows clipping.
Even when each sound's `amp` is `<= 1.0`, overlapping hits can push the sum
past `-1 dBFS`.

**Recovery:**
- Lower `amp` on the offending sounds in the `.js` file (values above `1.0` are
  rejected during validation).
- Remove unintended duplicate tracks or simultaneous loud hits.

**Expected result:** The `Clipping` warning stops appearing during the bar.

---

## Unavailable MIDI port or CoreMIDI refusal

**Symptom:** `aion play` fails with `no_midi_port` (listing available ports or
`none are available`), `midi_not_ready`, or a message stating CoreMIDI refused
to say which ports there are (e.g. error `-304` or `-2`).

**Check:**
1. Confirm the pattern actually contains a `midi(...)` track (for example, the
   test pattern in [OP-5-checklist.md](../OP-5-checklist.md)), then list
   visible ports without sending MIDI:

   ```sh
   aion play <file-with-midi.js> --midi "?"
   ```

2. For a Digitakt over USB, confirm:
   - `SYSTEM > USB CONFIG`: `USB MIDI` or `USB AUDIO/MIDI`
   - `MIDI CONFIG > PORT CONFIG`: `INPUT FROM` = `USB` or `MIDI+USB`,
     `RECEIVE NOTES` = on
   - `MIDI CONFIG > SYNC`: `CLOCK RECEIVE` = on, `TRANSPORT RECEIVE` = on
   - `MIDI CONFIG > CHANNELS`: `TRACK 1–8` = channels `1–8`
3. If CoreMIDI refused a client in this process (`-304` / `-2`), note open
   issue `T-62`: retrying within the same process can stay refused even when a
   brand-new process succeeds immediately.

**Recovery:**
- Set `midi_device` in `aion.json` or pass `--midi "<exact port name>"` matching
  the printed list.
- If CoreMIDI refused the client or returned `midi_not_ready`, stop `aion` with
  `Ctrl-C` and run `aion play` again.
- Reconnect the USB cable if the port is still missing.

**Expected result:** `aion play` opens the exact MIDI destination without
`no_midi_port` or CoreMIDI refusal errors.

---

## Stuck notes

**Symptom:** A synth voice or external MIDI note keeps sounding after
suspending, exiting, or disconnecting.

**Check:**
- Was `Ctrl-Z` pressed while playing (not `Paused`)? Because `scsynth` runs in
  its own process group, `Ctrl-Z` suspends `aion` without stopping voices or
  sending MIDI note-offs / Stop (`T-65`).
- With a positive `midi_offset_ms`, was `Ctrl-Z` pressed before that many
  milliseconds passed after `Paused`?
- Was `aion` stopped abruptly with `Ctrl-\` (`T-63`) or `kill -9`?
- On external hardware, did a sequencer ignore MIDI `Continue` after a pause?

**Recovery:**
- If `aion` is suspended in your shell: run `fg`, press `Space`, wait until it
  shows `Paused` (plus `midi_offset_ms` ms if positive), then press `Ctrl-C`.
- If a leftover `scsynth` from this session is still holding a synth voice, see
  [Leftover `scsynth` process](#leftover-scsynth-process).
- On a Digitakt or other hardware synth with a hanging note, press Stop on the
  device.

**Expected result:** Voices stop cleanly and no notes remain held.

---

## Leftover `scsynth` process

**Symptom:** Sound continues or audio resources stay held after `aion` exited
abruptly (most commonly after `Ctrl-\`, tracked as `T-63`, or if the watchdog
was killed).

**Check:** Inspect only `scsynth` processes and match the one belonging to your
affected terminal session (`tty`, `ppid`, and Aion's flags `-B 127.0.0.1 -i 0 -o 2 -m 262144 -r 8192 -s 1 -D 0 -R 0`):

```sh
ps -axo pid,ppid,pgid,tty,command | grep '[s]csynth'
```

**Recovery:**
- **Do not** run `killall scsynth` or `pkill scsynth` — that can kill
  SuperCollider IDE sessions or another Aion playback session.
- Terminate **only** the specific PID belonging to the stuck session:

  ```sh
  kill <pid>
  ```

- If that PID is still running after a couple of seconds, escalate for that PID
  only:

  ```sh
  kill -9 <pid>
  ```

**Expected result:** Re-running `ps -axo pid,ppid,pgid,tty,command | grep '[s]csynth'`
no longer shows that PID, and audio stops. Other SuperCollider or Aion
sessions are untouched.

---

## Terminal echo or line editing broken

**Symptom:** After `aion play` crashes or is killed with `kill -9`, characters
you type do not appear (no echo), or keys behave strangely in that shell pane.

**Check:** Confirm the problem is limited to the terminal tab/pane where
`aion play` ran. Normally `aion` restores `termios` settings on exit, `Ctrl-C`,
`Ctrl-Z`, `Ctrl-\`, and errors; only `kill -9` or an uncatchable crash skips
restoration.

**Recovery:** In the affected terminal pane only (typing blindly if echo is
off), run:

```sh
stty sane
```

Press Enter. If the display itself is still garbled, run `reset`.

**Expected result:** Typed commands echo normally, Enter submits lines, and
scrollback behaves as expected.

---

## `Ctrl-C`, `Ctrl-Z`, and `Ctrl-\` caveats

| Key | Signal | Terminal restored? | Audio / MIDI behavior | Guidance |
| --- | --- | --- | --- | --- |
| `Ctrl-C` | `SIGINT` | Yes | Graceful stop: sends MIDI note-offs + Stop (within ~1 s patience window), frees voices, quits `scsynth`. A second signal after >1 s forces immediate `_exit` (watchdog kills `scsynth`). | **Preferred way to stop.** |
| `Ctrl-Z` | `SIGTSTP` | Yes | Suspends `aion` only; `scsynth` keeps running in its own process group and no MIDI note-off / Stop is sent (`T-65`). Wait `midi_offset_ms` after `Paused` if positive. During `--sound`, trace span can show a gap after `fg` (`#578`). | Press `Space`, wait for `Paused` (+ `midi_offset_ms`), then `Ctrl-Z`. Resume with `fg`. |
| `Ctrl-\` | `SIGQUIT` | Yes | `signals.rs` calls `_exit(131)` without a macOS crash report, **but** `process.rs`'s watchdog does not trap `QUIT` (`T-63`), so `scsynth` can be left running and MIDI Stop/note-offs are skipped. | **Avoid.** Use `Ctrl-C`. If used, check for a leftover `scsynth` PID and kill only that PID. |
