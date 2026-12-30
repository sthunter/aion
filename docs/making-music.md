# Making music with Aion

This guide walks through shaping a sound, editing a groove live, exploring a
batch of variations, exporting and analyzing a sample, keeping your library in
Git, sharing files with someone else, and maintaining an older library after
updating Aion.

Everything here runs on macOS with SuperCollider 3.14.1 (Aion's tested
baseline) and your editor and terminal.

## 1. Create and check a library

Start in a new or empty directory:

```sh
aion init my-sounds
cd my-sounds
aion check
```

`aion init` writes four starter engines (`kick`, `snare`, `hat`, and `bass` in
`engines/`), one starter pattern (`patterns/first.js`), `.gitignore`,
`AGENTS.md`, and `aion.json`:

```text
my-sounds/
  aion.json          pinned SuperCollider version and optional settings
  engines/*.scd      synth definitions (SuperCollider)
  patterns/*.js      sounds, batches, and patterns (JavaScript)
  AGENTS.md          reference for the library format and commands
  .gitignore         ignores .cache/ and exports/
  .cache/            compiled engines (created by check, safe to delete)
  exports/           rendered WAV files (created by export)
```

`aion.json` records `"sc_version": "3.14.1"` (or whichever SuperCollider
version was detected when you ran `init`). Pinning the version keeps your
library predictable if you upgrade SuperCollider later: Aion warns or refuses
when versions mismatch unexpectedly instead of silently changing how a sound
renders.

Now start the starter pattern. Set a comfortable volume first:

```sh
aion play patterns/first.js
```

In a terminal, Aion shows one bar of the pattern, a moving marker (`▾`), and a
`Mix` level strip below it.

- Press **Space** to pause and resume on the next step.
- Press **Ctrl-C** to stop.

Keep `aion play` running in one terminal and open `patterns/first.js` in your
editor.

## 2. Shape the kick and move a hit

Here is what `patterns/first.js` looks like right after `init`:

```js
// A one bar pattern with the four starter engines. Change a number, then run
// `aion check`. While `aion play patterns/first.js` runs, you hear each save.

// sound(engine, params, options): params not given here use the engine's default.
export const kick = sound("kick", { decay: 0.35, amp: 0.55 })
export const snare = sound("snare")
export const hat = sound("hat", { amp: 0.35 })
export const bass = sound("bass", { freq: 55, cutoff: 250, amp: 0.35 }, { duration: 0.2 })

// Each character is a 16th note: "x" is a hit and "." a rest. Spaces only make
// the beats easier to see.
export default pattern({ bpm: 120, swing: 54 }, [
  kick.play("x... .... x.x. ...."),
  snare.play(".... x... .... x..."),
  hat.play("x.x. x.x. x.x. x.xx"),
  // An array sets params for single hits: {} hits as is, null is a rest.
  bass.play([
    null, null, {}, null, null, null, {}, null,
    null, null, { freq: 65.4 }, null, null, null, { freq: 82.4 }, null,
  ]),
])
```

The JavaScript in this file uses four small pieces:

- `export const kick = sound("kick", { decay: 0.35, amp: 0.55 })` creates a
  named sound and makes it visible to `export` and other files. The first
  argument is the engine filename (`engines/kick.scd`). The second is a JavaScript
  object (`{ key: value }`) overriding selected engine parameters; any parameter
  you leave out uses the engine's default.
- The optional third object in `bass` sets sound options rather than synth
  parameters: `{ duration: 0.2 }` releases the bass gate after 0.2 seconds.
- `export default pattern({ bpm: 120, swing: 54 }, [ ... ])` exports the
  file's main pattern. The square brackets `[ ... ]` hold a list of tracks.
- `kick.play("x... .... x.x. ....")` turns a string of 16th notes into a track:
  `x` is a hit, `.` is a rest, and spaces are ignored so beats stay readable.
  `bass.play([...])` uses an array instead so individual steps can pass
  override objects like `{ freq: 65.4 }`; `{}` plays the sound unchanged and
  `null` is a rest.

### Change the kick's decay and listen to the tail

With `aion play patterns/first.js` still running, change `decay: 0.35` to
`decay: 0.8` in `patterns/first.js` and save:

```js
export const kick = sound("kick", { decay: 0.8, amp: 0.55 })
```

Parameter changes take effect immediately — listen for the kick's low tail
blooming underneath the snare and hat instead of stopping tight. If you save a
typo (such as changing an `x` to `?`), Aion prints `file:line: message` and
keeps playing the last valid pattern until you fix it.

To hear the kick tail by itself, stop the loop with Ctrl-C and audition the
single sound:

```sh
aion play patterns/first.js --sound kick
```

The level strip holds the kick's shape on screen after the sound ends. Change
`decay` back to `0.35`, save, and watch the sound replay with a shorter tail.
Let each audition finish before saving again so the end of the previous kick
does not overlap the start of the next trace.

### Move a hit and hear the next bar

Start the full pattern again (`aion play patterns/first.js`), move the kick's
second hit one 16th earlier or later, and save:

<!-- file: patterns/first.js -->
```js
export const kick = sound("kick", { decay: 0.8, amp: 0.55 })
export const snare = sound("snare")
export const hat = sound("hat", { amp: 0.35 })
export const bass = sound("bass", { freq: 55, cutoff: 250, amp: 0.35 }, { duration: 0.2 })

export default pattern({ bpm: 120, swing: 54 }, [
  kick.play("x... .... .x.. ...."),
  snare.play(".... x... .... x..."),
  hat.play("x.x. x.x. x.x. x.xx"),
  bass.play([
    null, null, {}, null, null, null, {}, null,
    null, null, { freq: 65.4 }, null, null, null, { freq: 82.4 }, null,
  ]),
])
```

Because you changed the steps rather than only a parameter value, Aion displays
`Reload pending` and keeps playing the old steps until the start of the next
bar (or the bar after if you saved in the last quarter of a second). Listen for
the kick shifting onto the upbeat right after beat 3, in time with the groove.

## 3. Check a groove and audition sounds

Run `check` and `inspect` in a second terminal at any time — neither opens the
audio device:

```sh
aion check
aion inspect
```

- `aion check` compiles changed engines and verifies every sound, batch, and
  pattern against each engine's allowed parameter ranges.
- `aion inspect` prints every engine's parameter specs (`min` to `max`, curve,
  and default) followed by the resolved values of every sound, batch, and
  pattern in your `.js` files.

When you want to check how a single sound behaves without looping the groove:

```sh
aion play patterns/first.js --sound kick --once
```

By default, `aion play` uses `--preview digitakt`: mono, where a new hit cuts
off the previous hit on the same track (matching the Digitakt's monophonic
tracks). Pass `--preview stereo` to hear stereo with overlapping tails.

## 4. Explore a seeded batch, narrow it, and name a favorite

Instead of guessing numbers one edit at a time, you can generate a reproducible
batch of variations, audition them, narrow the ranges around the ones you like,
and copy the winner into a named sound.

### Start wide

Save this as `patterns/explore-kick.js`:

<!-- file: patterns/explore-kick.js -->
```js
// Seeded generator: the same seed always produces the same sequence of numbers.
const random = rng(1)

// Linear range for parameters like sweep.
const between = (low, high) => low + random() * (high - low)

// Exponential range for frequencies and times, giving low values room to breathe.
const spread = (low, high) => low * (high / low) ** random()

// Builds an array of 8 kick variations, named kicks-1 through kicks-8.
export const kicks = Array.from({ length: 8 }, () =>
  sound("kick", {
    freq: spread(35, 90),
    sweep: between(1, 8),
    decay: spread(0.1, 1.2),
    drive: spread(1, 6),
    amp: 0.55,
  }),
)
```

Here is the JavaScript doing the work:

- `const random = rng(1)` uses Aion's built-in seeded random number generator.
  Every time you call `random()`, it returns a number between `0` and `1`.
  Changing `1` to `2` gives a fresh set of variations; keeping `1` guarantees
  that `kicks-3` is identical tomorrow.
- `const between = (low, high) => ...` is an arrow function: a short way to
  write a reusable helper. Calling `between(1, 8)` returns a number picked
  evenly between `1` and `8`.
- `spread(35, 90)` uses exponentiation (`**`) so low frequencies (like 35–55 Hz)
  get as many candidates as high ones (like 60–90 Hz). The same applies to
  decay times.
- `Array.from({ length: 8 }, () => sound(...))` runs the arrow function 8 times
  and collects the results into an array. Exporting an array creates a batch
  whose sounds are named `kicks-1` through `kicks-8`.

Check the batch and print its exact generated numbers:

```sh
aion check
aion inspect
```

Audition the whole batch once, or replay a single candidate while tuning:

```sh
aion play patterns/explore-kick.js --sound kicks --once
aion play patterns/explore-kick.js --sound kicks-3
```

### Narrow around what you liked

Suppose `kicks-2` and `kicks-6` stood out, and both had a warm pitch around
45–55 Hz, a medium sweep, a decay around 0.3–0.5 seconds, and modest drive.
Create a tighter batch with a new seed (`rng(2)`) in `patterns/narrow-kick.js`:

<!-- file: patterns/narrow-kick.js -->
```js
const random = rng(2)
const between = (low, high) => low + random() * (high - low)
const spread = (low, high) => low * (high / low) ** random()

export const kicksNarrow = Array.from({ length: 6 }, () =>
  sound("kick", {
    freq: spread(45, 55),
    sweep: between(3, 4),
    decay: spread(0.3, 0.5),
    drive: 2,
    amp: 0.55,
  }),
)
```

Notice `drive: 2` is now fixed while the remaining parameters move within narrow
ranges. Run `aion check`, `aion inspect`, and audition `--sound kicksNarrow --once`.

### Name the favorite

When you pick a winner (say, from the values printed by `aion inspect`), copy
its numbers into a named sound in a file like `patterns/favorites.js`:

<!-- file: patterns/favorites.js -->
```js
// Favorite kick chosen from the narrowed batch.
export const warmKick = sound("kick", {
  freq: 48,
  sweep: 3.4,
  decay: 0.42,
  drive: 2,
  amp: 0.55,
})
```

You can now export `warmKick` directly or import it into any pattern.

## 5. Export and analyze a sample

Exporting renders offline at 48 kHz and makes no sound — safe to run while
`aion play` is looping:

```sh
aion export patterns/first.js --sound kick
aion analyze exports/kick.wav
```

You can also export a whole batch (`--sound kicksNarrow`), every sound in a file
(omit `--sound`), or the pattern itself (`--pattern`, optionally with
`--cycles 2` and `--tail-wrap` for a seamless loop whose tail wraps back onto
the start):

```sh
aion export patterns/first.js --pattern --cycles 2 --tail-wrap
```

### Reading `aion analyze`

`aion analyze` measures any 16-bit, 24-bit, or 32-bit float WAV (mono or
stereo):

- `peak`: largest sample in dBFS. Exports are normalized to `headroom_dbfs` in
  `aion.json` (`-0.5` dBFS by default), so look at `rendered_peak_dbfs` in the
  `aion export` output to see how loud the engine itself rendered.
- `rms`: average level. Higher relative to `peak` means denser or more
  compressed energy.
- `loudness`: integrated loudness in LUFS (`none` if the sound is shorter than
  0.4 seconds or too quiet).
- `spectral centroid`: power-weighted mean frequency in Hz — higher is brighter.
- `onsets (s)`: timestamps where energy jumps up cleanly.
- `dc offset`: average sample value; should sit close to `0.00000`.
- `tail`: seconds from the peak until the sound drops 60 dB below it.
- `mono loss`: dB of power lost when averaging left and right to mono (`none`
  for a mono file). `0` means identical channels; `3` means unrelated stereo;
  `120` means the channels cancel out completely.

### Mono vs. stereo

| Profile | Flag | Format | Hits in pattern export |
| --- | --- | --- | --- |
| `digitakt-1` (default) | *(none)* or `--profile digitakt-1` | 48 kHz, 16-bit mono | New hit cuts off previous hit on the same track |
| `stereo` | `--profile stereo` | 48 kHz, 24-bit stereo | Hits ring over each other (up to 10 s after release) |

To check stereo width or mono compatibility on a custom engine, export with
`--profile stereo` and inspect `mono loss`:

```sh
aion export patterns/first.js --sound kick --profile stereo
aion analyze exports/kick.wav
```

### Export overwrites and file naming

- Every export replaces `exports/<sound>.wav` (or `exports/<file>-pattern.wav`)
  atomically. Exporting with `--profile stereo` overwrites the mono file with
  the same name; exporting again with the default profile replaces it back with
  mono.
- Aion refuses names that collide on disk by case or Unicode normalization (such
  as `hit` and `Hit`, or `ß` and `ss` on macOS). To change the capitalization of
  a sound, delete the old `.wav` in `exports/` before exporting again.
- Exports trim trailing silence below -60 dBFS, stopping at most 10 seconds
  after release (or after start if the sound has no `duration`).

## 6. What belongs in Git

`aion init` creates a `.gitignore` containing:

```text
.cache/
exports/
```

Commit the plain-text source of your music:

- `aion.json` (your pinned SuperCollider version and device settings)
- `engines/*.scd` (your synth definitions)
- `patterns/*.js` (your sounds, batches, and patterns)
- `AGENTS.md` (library guide and any local notes you keep)
- `.gitignore`

Leave `.cache/` and `exports/` out of Git — both are rebuilt from your sources
by `aion check` and `aion export`.

```sh
git init
git add .gitignore aion.json AGENTS.md engines patterns
git commit -m "Start Aion library"
```

## 7. Share engines and patterns

A pattern file can reuse sounds from another file using a relative `import`.
Save this as `patterns/second.js`:

<!-- file: patterns/second.js -->
```js
import { hat } from "./first.js"
import { warmKick } from "./favorites.js"

export const openHat = sound("hat", { decay: 0.45, amp: 0.3 }, { seed: 3, vary: true })

export default pattern({ bpm: 124, bars: 2, swing: 56 }, [
  warmKick.play("x... .... x... ..x."),
  hat.play("..x. ..x. ..x. ..x."),
  openHat.play(".... ...x"),
])
```

Here is the JavaScript:

- `import { hat } from "./first.js"` loads the exported `hat` sound from
  `patterns/first.js`. The `./` means "in the same folder as this file."
- `import { warmKick } from "./favorites.js"` loads the favorite kick you saved
  earlier.
- `{ seed: 3, vary: true }` gives `openHat` its own noise seed and changes the
  noise each time the pattern cycles.
- `bars: 2` makes a two-bar cycle. Because `openHat.play(".... ...x")` has only
  8 steps (half a bar), it repeats every half bar across both bars.

When you share `patterns/second.js` with another musician or copy it into
another library, include **every dependency it reaches**:

- `patterns/second.js` itself
- every `.js` file it imports (`patterns/first.js` and `patterns/favorites.js`)
- every engine those files use (`engines/kick.scd`, `engines/hat.scd`, and, if
  you copied `patterns/first.js` untouched, `engines/snare.scd` and
  `engines/bass.scd` as well)

If the recipient uses a different SuperCollider version, check `sc_version` in
their `aion.json` and run `aion check` after copying the files in.

## 8. Library maintenance

Aion never modifies existing libraries when you upgrade the CLI. To see what
changed in the starter template, generate a fresh temporary library, compare it
against yours, and merge only what you want:

```sh
tmp="$(mktemp -d)"
aion init "$tmp/fresh"
diff -ru "$tmp/fresh" . --exclude=.git --exclude=.cache --exclude=exports
```

For a single file (such as a starter engine you never modified):

```sh
diff -u engines/kick.scd "$tmp/fresh/engines/kick.scd"
```

When merging changes:

- **Keep your sounds and patterns.** Only update starter files you actually
  want changed.
- **Keep your version pin and device settings in `aion.json`.** Don't replace
  `aion.json` wholesale — preserve `sc_version`, `audio_device`, `midi_device`,
  `midi_offset_ms`, and `headroom_dbfs` unless you intentionally want to change
  them (for instance after upgrading SuperCollider).
- **Keep your local instructions.** If you added personal conventions or notes
  to `AGENTS.md`, follow the "Updating this guide" steps inside your library's
  `AGENTS.md` to compare and merge changes without losing them.

After merging, verify the library and remove the temporary folder:

```sh
aion check
rm -rf "$tmp"
```
