# aion
Design sounds and make music with code — a macOS synth engine, pattern player,
and Digitakt sample exporter.

Sounds and patterns are plain-text JavaScript files, and the synths that make
them ("engines") are SuperCollider files. Edit a number, hear the change as soon
as you save, and export the sounds worth keeping as 48 kHz WAVs for a Digitakt
or DAW. Everything lives in plain text you can keep in Git.

## Hear a first groove

Aion starts every library with four engines (`kick`, `snare`, `hat`, `bass`)
and a one-bar pattern in `patterns/first.js`:

```js
export const kick = sound("kick", { decay: 0.35, amp: 0.55 })
export const snare = sound("snare")
export const hat = sound("hat", { amp: 0.35 })
export const bass = sound("bass", { freq: 55, cutoff: 250, amp: 0.35 }, { duration: 0.2 })

export default pattern({ bpm: 120, swing: 54 }, [
  kick.play("x... .... x.x. ...."),
  snare.play(".... x... .... x..."),
  hat.play("x.x. x.x. x.x. x.xx"),
  bass.play([
    null, null, {}, null, null, null, {}, null,
    null, null, { freq: 65.4 }, null, null, null, { freq: 82.4 }, null,
  ]),
])
```

Once Aion and SuperCollider are [installed](#install), create a library, check
it, and play the pattern:

```sh
aion init my-sounds
cd my-sounds
aion check
aion play patterns/first.js
```

With `aion play` running, change `decay: 0.35` to `decay: 0.8` in
`patterns/first.js` and save — the longer kick tail is heard right away. Move
a step and save to hear the new rhythm start on the next bar. If you save a
typo, Aion reports `file:line: message` and keeps playing the last valid sound.

In a second terminal, export the kick as a 48 kHz, 16-bit mono WAV in
`exports/kick.wav` while the pattern keeps looping:

```sh
aion export patterns/first.js --sound kick
```

Press **Space** in the player terminal to pause and resume, or **Ctrl-C** to
stop.

## Guides

- [Making music with Aion](docs/making-music.md) — shape a sound, edit a
  groove live, explore and narrow a seeded batch, export and analyze a WAV,
  keep your library in Git, share patterns with their dependencies, and
  maintain an older library.
- [Playing and loading a Digitakt MKI](docs/digitakt.md) — configure OS 1.54
  menus over USB, test timing and pause/resume/Continue, and transfer exported
  WAVs with Elektron Transfer.
- [Troubleshooting Aion](docs/troubleshooting.md) — symptom-based checks and
  recovery for SuperCollider, audio, missing `Mix` strip, clipping, MIDI,
  stuck notes, leftover `scsynth`, terminal echo, and signal caveats.
- [Developing Aion](docs/development.md) — module boundaries, checkout vs.
  installed binary, test suite and dependency matrix, and the release checklist.

## Install

Aion runs on macOS (Apple Silicon and Intel).

> **Availability:** The `curl` installer and the Homebrew tap
> (`sthunter/homebrew-tap`) are wired up in the repository and tested in CI,
> but **are not live yet** until the first GitHub Release (`v0.1.0`) is
> published and the tap repository is populated. Until then, use the
> [source install](#from-source-with-cargo-available-now).

### SuperCollider (required for making music)

SuperCollider is a separate prerequisite and is not bundled with Aion. The
tested baseline is **3.14.1**:

```sh
brew install --cask supercollider
```

You can also download it from <https://supercollider.github.io>.

Aion looks for `sclang` and `scsynth` in this order: `sc_path` in `aion.json`,
`AION_SC_DIR`, `PATH`, and `/Applications/SuperCollider.app`. When you run
`aion init`, Aion records the detected version in `aion.json` (`sc_version`);
if a different version is found later, Aion warns you so changes in how a sound
renders are never a surprise (missing or unreadable SuperCollider is an error).

### With `curl` (pending `v0.1.0` release)

No `sudo`, no Rust toolchain, and no edits to your shell startup files. The
installer downloads the native macOS archive for your CPU, checks its SHA-256
digest before extracting, verifies `--version`, and installs to
`~/.local/bin/aion` atomically.

Run directly:

```sh
curl --fail --silent --show-error --location \
  --proto '=https' --tlsv1.2 \
  https://github.com/sthunter/aion/releases/latest/download/install.sh | sh
```

Or download and inspect the script before running it:

```sh
curl --fail --silent --show-error --location \
  --proto '=https' --tlsv1.2 \
  --output install.sh \
  https://github.com/sthunter/aion/releases/latest/download/install.sh
less install.sh
sh install.sh
rm install.sh
```

Run `sh install.sh --help` to see a summary of what the downloaded script does.

- **Upgrade:** run the same install command again. It replaces
  `~/.local/bin/aion` atomically and prints
  `Updated aion <old> -> aion <new> at ~/.local/bin/aion`.
- **Uninstall:** `rm -f ~/.local/bin/aion`

### With Homebrew (pending `v0.1.0` release and tap)

- **Install:**
  ```sh
  brew install sthunter/tap/aion
  ```
  (Or `brew tap sthunter/tap && brew install aion`.)
- **Upgrade:**
  ```sh
  brew update
  brew upgrade sthunter/tap/aion
  ```
- **Uninstall:**
  ```sh
  brew uninstall aion
  brew untap sthunter/tap
  ```

### From source with Cargo (available now)

Requires a Rust toolchain (`cargo`, `rustc`). Useful for contributors or before
the first release is live:

- **Install:**
  ```sh
  cargo install --locked --path crates/cli
  ```
- **Upgrade:** pull the latest revision and re-run
  `cargo install --locked --path crates/cli` (add `--force` if reinstalling the
  same version).
- **Uninstall:**
  ```sh
  cargo uninstall aion-cli
  ```

None of the uninstall commands remove your sound libraries, `~/.config/aion/`,
or SuperCollider.

### Check `PATH` and verify

Confirm which `aion` binary runs and check for duplicates if you have installed
through more than one route:

```sh
which -a aion
aion --version
```

The `curl` installer automatically notes if an existing Cargo, Homebrew, or
other `aion` binary sits earlier on your `PATH`. If `~/.local/bin` is not on
your `PATH`, add this line to `~/.zshrc` and open a new terminal:

```sh
export PATH="$HOME/.local/bin:$PATH"
```

To verify the install end to end without playing audio or sending MIDI, run
`aion init` in a temporary folder and run `aion check` inside it:

```sh
tmp="$(mktemp -d)"
aion init "$tmp/lib"
(cd "$tmp/lib" && aion check)
rm -rf "$tmp"
```

## Commands

Apart from `init`, run these from the folder that holds `aion.json`; `analyze`
needs no library.

| Command | What it does |
| --- | --- |
| `aion init <dir>` | Make a new library in a new or empty directory |
| `aion check` | Compile changed engines and check every sound and pattern |
| `aion inspect` | List the engines' parameters, and what each `.js` file holds |
| `aion export <file.js>` | Render the file's sounds to `exports/`; `--sound <name>` for one sound or batch, `--profile stereo` for 24-bit stereo |
| `aion export <file.js> --pattern` | Render the pattern to one WAV; `--cycles <n>`, `--tail-wrap` for a loop |
| `aion play <file.js>` | Loop the pattern until Ctrl-C; `--sound <name>`, `--once`, `--plain`, `--preview stereo`, `--device <name>`, `--midi <name>` |
| `aion analyze <file.wav>` | Measure a WAV: levels, loudness, brightness, onsets and more |

Only `play` uses the audio device, and the other commands work while it runs.
Playback follows the sample rate of the selected output (including a 44.1 kHz
AirPlay output); sound and pattern exports always use 48 kHz. Set
`AION_SILENT=1` to mute audio output after the limiter — **warning:
`AION_SILENT=1` still opens the audio device and still sends MIDI notes, clock,
Start, Continue, and Stop.** Use `aion check` or
`aion export <file.js> --pattern` when you want zero audio device and zero MIDI
activity.

### The grid

In a terminal, `aion play patterns/first.js` shows one bar of the pattern below
the shell's own output, and follows it:

```text
relay.js    126 BPM    swing 54%    bar 1/4    loop 3
                              ▾
01 kick   • · · ·   • · · ·   • · · ·   • · · ·
02 snare  · · · ·   • · · ·   · · · ·   • · · ·
Mix       ⣿⣷⣦⡀⣸⣷⣦⣄⣿⣷⣦⡀⣸⣷⣦⣄⣿⣷⣦⡀   2 s
Playing   Space pause    Ctrl-C stop
```

Each group of four steps is a beat. A bold `•` marks a hit, a dim `·` a rest,
and `─` a continued note. The ASCII equivalents are `x`, `.` and `-`. The gaps
shrink in narrow panes so the whole bar stays visible.

| Key | What it does |
| --- | --- |
| Space | Pause, then resume on the next step |
| Ctrl-C | Stop |
| Ctrl-Z | Suspend `aion`, as with any program; `fg` brings it back |

Keys work without Enter while `aion` runs in the foreground. Aion schedules
sounds a little ahead. During `Pausing`, the marker follows any steps already
scheduled. At `Paused`, it stays on the last step reached, even if it was a
rest. Press Space again and the marker advances when the next step plays.

If you save during a pause, new parameters take effect on resume. Changing
the steps shows the new grid without a marker until playback starts at bar 1.

Ctrl-Z stops `aion` but not what is sounding. A synth voice or MIDI note that is
held at that moment goes on until `fg`, and a MIDI device gets no Stop. To avoid
that, press Space first, and Ctrl-Z once it says `Paused`. With a positive
`midi_offset_ms`, wait that much longer, as MIDI notes and Stop are sent later by
that.

The marker above the grid (`▾`, or `v` in ASCII) follows Aion's clock. That is what
Space acts on. What you hear comes later, by the delay of the output. That is
little for built-in speakers, but AirPlay or Bluetooth can go on sounding for a
moment after it says `Paused`, and be as late when it goes on. Aion does not know
that delay and does not make up for it. After you save new steps, it says
`Reload pending` and keeps the old ones until the bar in which the new ones
start. After a mistake, the full message is printed above the grid, and a line
below it says what is wrong until that is mended. Ctrl-C takes the grid away and
leaves the messages and one line about the end.

It is an ordinary part of the terminal's text: you can scroll back, and a slow
terminal skips frames without holding up the beat. While it shows, the terminal
does not show what you type. Aion puts its settings back when it ends or is
suspended, also after an error. Only a program that is killed with `kill -9` or
crashes cannot do that; `stty sane` then does.

If Aion cannot read keys from the terminal, you get the line log that `--plain`
asks for, with Ctrl-C and without Space.

### The level strip

`Mix`, below the grid, is how loud Aion's own sounds were together in the last
two seconds, with now at the right. It is always as wide. A pause freezes it, and
it starts afresh when the pattern goes on. If the terminal has no room for it,
it goes before the grid and the keys do. A pattern of nothing but MIDI tracks has
none.

`aion play patterns/first.js --sound kick` shows the same strip for one sound,
from its start on:

```text
kick: kick { amp: 0.55, decay: 0.35 }, seed 0
kick      ⣿⣷⣦⣄                   2 s
Ended     Ctrl-C stop
```

It stays when the sound has ended, so you can compare it with the next one, which
replaces it when you save. A save with a mistake leaves it as it is. A sound of
more than two seconds is shown in 4 seconds, 8 seconds and so on, as the number
at the right says. A batch and `--once` print the line log and have no strip.

- Each cell holds two columns of 50 ms, the left one first. A column is the RMS
  level of the louder channel in that time, which is no peak. Shorter details
  than that, and single cycles of a wave, cannot be seen.
- `Mix` shows one, two, three or four dots from -60, -26, -17 and -10 dBFS.
  These steps make changes in a busy mix easier to see. A single sound uses
  -60, -45, -30 and -15 dBFS so you can follow its decay. Both leave silence,
  levels below -60 dBFS and missing measurements blank.
- It is measured inside Aion, after the limiter and before `AION_SILENT` mutes
  the output. So it also moves when nothing is heard, and then the line below it
  says `Muted`. It knows nothing of a Digitakt or other MIDI device (and
  `AION_SILENT` does not mute MIDI), of the volume of the Mac, or of the delay
  of the output.
- Its height does not tell of clipping, as the limiter comes first. The word
  `Clipping` does, with how much it was too loud.
- Without a UTF-8 locale, and in Chinese, Japanese and Korean ones, where
  terminals can draw such symbols two cells wide, each cell is one of `.`, `:`,
  `*` and `#` for the louder of its columns. `--plain` shows no strip at all.

With `--sound`, Aion reads no keys and leaves the terminal's settings alone. What
you type is for the shell once Aion has ended, and until then the terminal shows
it in the strip.

### Colors

The interactive player has one palette for all your libraries. To change it,
make `theme.json` in `$XDG_CONFIG_HOME/aion/` if that variable holds an absolute
path, otherwise in `~/.config/aion/`. Aion never makes it. This is the built-in
palette:

```json
{
  "playhead": "#76B8FF",
  "visualizer": "#C0B5FF",
  "error": "#FF91C9",
  "success": "#60E5B9"
}
```

| Role | What it colors |
| --- | --- |
| `playhead` | The marker and the current step of each track |
| `visualizer` | The level strip |
| `error` | Failures and clipping |
| `success` | A save that was loaded |

Give only the roles you want to change, each as `#RRGGBB`. The file is read
when `aion play` starts, so start it again after an edit. To go back to the
built-in colors, delete the file, or one line of it for one role. If it cannot
be read, or holds anything else, you get one warning and the built-in colors,
and it plays on.

A terminal with true color (`COLORTERM=truecolor` or `24bit`) shows these exact
colors, and others show the closest of their 256 or 16. Ordinary text and the
background stay those of your terminal. `NO_COLOR` turns the colors off, and
what they mark is still shown in text. `--plain`, `--json` and pipes never read
the file.

## Playing a Digitakt over USB

A pattern can trigger the Digitakt's own samples alongside Aion's sounds. Save
this self-contained example as `patterns/digitakt.js` (see
[docs/digitakt.md](docs/digitakt.md) for the full walkthrough, audio routing,
Continue test, and Elektron Transfer instructions):

```js
export const kick = sound("kick", { decay: 0.35, amp: 0.55 })
export const hat = sound("hat", { amp: 0.25 })

// Digitakt audio track 3 uses MIDI channel 3 by default.
const dt = midi(3)

export default pattern({ bpm: 100 }, [
  kick.play("x... .... .... ...."),
  hat.play("..x. ..x. ..x. ..x."),
  // Beat 1 plays note 72 (one octave above the default 60).
  dt.play([
    { note: 72 }, null, null, null, {}, null, null, null,
    {}, null, null, null, {}, null, null, null,
  ]),
])
```

`midi(3)` targets audio track 3 of the Digitakt. The menu names below are from
the Digitakt User Manual for OS 1.54.

1. Connect the Digitakt to the Mac with a USB cable, protect your current
   project, and select an empty pattern (for example `A01`).
2. On the Digitakt, press [SETTINGS] and set:

   | Menu | Setting |
   | --- | --- |
   | SYSTEM > USB CONFIG | USB MIDI, or USB AUDIO/MIDI to use its audio over USB too |
   | MIDI CONFIG > PORT CONFIG | INPUT FROM: USB or MIDI+USB; RECEIVE NOTES: on |
   | MIDI CONFIG > SYNC | CLOCK RECEIVE: on; TRANSPORT RECEIVE: on |
   | MIDI CONFIG > CHANNELS | TRACK 1–8: channels 1–8, which is the default |

3. List the available CoreMIDI destination ports using a pattern that contains
   a MIDI track:

   ```sh
   aion play patterns/digitakt.js --midi "?"
   ```

4. Put the port name in `aion.json`, or pass it with `--midi` each time:

   ```json
   {
     "sc_version": "3.14.1",
     "midi_device": "Elektron Digitakt"
   }
   ```

5. Run `aion play patterns/digitakt.js`.

Notes: `60` is the default and plays a sample at its original pitch with `TUNE`
at `0` (what the Digitakt calls C5). It plays notes `12` to `84`, so `48` is an
octave lower and `72` an octave higher.

If the Digitakt hits before or after Aion's sounds, set `midi_offset_ms` in
`aion.json` from `-200` to `200`: a positive value sends all MIDI later, and a
negative value sends it earlier. Restart `aion play` after changing it.

When a pattern is paused with Space, Aion ends its notes, sends MIDI Stop and
stops sending clock. On resume for the same pattern, Aion sends Continue and the
next clock pulse. It sends Start only when playing from the beginning (for
example after saving new steps during a pause). MIDI devices do not answer these
messages, so Aion cannot tell whether one was followed.

## Scripting and JSON output

Every command accepts `--json`. Every command except `play` prints one JSON
line:

```json
{"ok": true, "result": {}, "diagnostics": []}
{"ok": false, "error": {"code": "check_failed", "message": "found 1 problem"}, "diagnostics": [{"file": "engines/kick.scd", "line": 16, "message": "Variable 'pitchy' not defined.", "severity": "error"}]}
```

An export in which only some sounds fail includes both `result` and `error`.
`aion play --json` prints one JSON object per line as events happen, each with
a `type` (including errors and help). The `AGENTS.md` file written inside each
library lists every field and event type.

`aion play` selects its output mode once at startup, and `AION_SILENT` has no
effect on that choice:

- `--json` prints JSON lines, overriding every other mode.
- Otherwise `--plain` prints an ordinary line log, even in a terminal. You also
  get a line log with `--once`, with a batch, when `TERM` is unset, `dumb`, or
  `unknown`, and unless stdin and stdout are both a terminal running `aion` in
  the foreground.
- Otherwise a pattern shows the grid with Space to pause (falling back to the
  line log if keys cannot be read), and `--sound` shows the single-sound level
  strip without reading input.
- Level strips appear only in a terminal. Line logs and JSON lines read no
  input, leave terminal settings alone, and emit no control codes.

For scripts and automated checks, start with `aion check --json`, which opens no
audio device and sends no MIDI. To audition one sound silently and exit when it
finishes:

```sh
AION_SILENT=1 aion play patterns/first.js --sound kick --once --json
```

A pattern loop, and a sound without `--once`, run until stopped with Ctrl-C or
`SIGTERM`. `AION_SILENT=1` only mutes audio after the limiter — the audio device
is still opened, and MIDI notes, clock, Start, Continue, and Stop are still
sent. To check a pattern without any device, use `aion check` or
`aion export <file.js> --pattern`. `--json` is not permission to trigger
external hardware. Only the terminal grid can be paused; scripts stop a pattern
and start it again.

| Exit code | Meaning |
| --- | --- |
| 0 | Succeeded; `play` ended by itself or was stopped with Ctrl-C |
| 1 | Failed |
| 2 | Invalid command line (`usage`) |

## Contributing and releases

See [docs/development.md](docs/development.md) for crate boundaries, building
and testing from a checkout, the test dependency matrix, and the
[release checklist](docs/development.md#releasing). For runtime problems and
signal caveats, see [docs/troubleshooting.md](docs/troubleshooting.md).
