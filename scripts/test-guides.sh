#!/bin/sh
# Verify the documented musician guides against a freshly built Aion and a
# disposable library. Never plays audio or sends MIDI, and never touches
# ~/aion-op5 or any existing library.
set -eu

repo_root="$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)"
cd "$repo_root"

cargo build --locked -p aion-cli
if [ -n "${CARGO_TARGET_DIR:-}" ]; then
  aion_bin="$CARGO_TARGET_DIR/debug/aion"
else
  aion_bin="$repo_root/target/debug/aion"
fi

if [ ! -x "$aion_bin" ]; then
  echo "error: built binary not found at $aion_bin" >&2
  exit 1
fi

tmp="$(mktemp -d "${TMPDIR:-/tmp}/aion-guides.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT

lib="$tmp/lib"
"$aion_bin" init "$lib"

# Extract every <!-- file: ... --> fenced JS block from the two guides into the
# temporary library, preserving document order.
python3 - "$repo_root" "$lib" <<'PY'
import pathlib
import re
import sys

repo = pathlib.Path(sys.argv[1])
lib = pathlib.Path(sys.argv[2])

docs = [
    repo / "docs" / "making-music.md",
    repo / "docs" / "digitakt.md",
]

pattern = re.compile(
    r"<!--\s*file:\s*([^\s]+)\s*-->\s*\n```js\n(.*?)```",
    re.DOTALL,
)

written = []
for doc in docs:
    text = doc.read_text(encoding="utf-8")
    matches = list(pattern.finditer(text))
    if not matches:
        sys.exit(f"error: no <!-- file: ... --> JS blocks found in {doc}")
    for match in matches:
        rel, body = match.group(1), match.group(2)
        target = lib / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(body, encoding="utf-8")
        written.append(f"{doc.name} -> {rel}")

print("Extracted guide examples:")
for entry in written:
    print(f"  {entry}")
PY

cd "$lib"

# 1. Check every engine and documented JS example (including imports and Digitakt pattern).
"$aion_bin" check

# 2. Inspect a documented sound and confirm the Digitakt example has MIDI on channel 3
#    without running `aion play`.
"$aion_bin" inspect --json > "$tmp/inspect.json"
python3 - "$tmp/inspect.json" <<'PY'
import json
import sys

data = json.load(open(sys.argv[1], encoding="utf-8"))
assert data["ok"], f"inspect failed: {data}"
files = {entry["file"]: entry for entry in data["result"]["files"]}

# Confirm documented sounds exist.
assert "patterns/first.js" in files, "missing patterns/first.js"
first_sounds = {s["name"] for s in files["patterns/first.js"]["sounds"]}
assert "kick" in first_sounds, f"missing kick in patterns/first.js: {first_sounds}"

assert "patterns/favorites.js" in files, "missing patterns/favorites.js"
fav_sounds = {s["name"] for s in files["patterns/favorites.js"]["sounds"]}
assert "warmKick" in fav_sounds, f"missing warmKick in patterns/favorites.js: {fav_sounds}"

assert "patterns/explore-kick.js" in files, "missing patterns/explore-kick.js"
explore_batches = {b["name"]: len(b["sounds"]) for b in files["patterns/explore-kick.js"]["batches"]}
assert explore_batches.get("kicks") == 8, f"unexpected kicks batch: {explore_batches}"

assert "patterns/narrow-kick.js" in files, "missing patterns/narrow-kick.js"
narrow_batches = {b["name"]: len(b["sounds"]) for b in files["patterns/narrow-kick.js"]["batches"]}
assert narrow_batches.get("kicksNarrow") == 6, f"unexpected kicksNarrow batch: {narrow_batches}"

assert "patterns/second.js" in files, "missing patterns/second.js"
assert files["patterns/second.js"]["pattern"] is not None, "patterns/second.js has no pattern"

# Confirm the Digitakt example contains MIDI on channel 3 without playing it.
assert "patterns/digitakt.js" in files, "missing patterns/digitakt.js"
dt_pattern = files["patterns/digitakt.js"]["pattern"]
assert dt_pattern is not None, "patterns/digitakt.js has no pattern"
midi_tracks = [t for t in dt_pattern["tracks"] if "midi" in t]
assert any(t["midi"]["channel"] == 3 for t in midi_tracks), (
    f"expected MIDI track on channel 3 in patterns/digitakt.js, got {midi_tracks}"
)
# Verify step 1 overrides note to 72 (one octave up from default 60).
ch3 = next(t for t in midi_tracks if t["midi"]["channel"] == 3)
assert ch3["steps"][0] == {"note": 72}, f"expected step 1 note 72, got {ch3['steps'][0]}"

print("Verified inspect output: kick, warmKick, batches, second.js, and Digitakt MIDI channel 3 (step 1 note 72).")
PY

# 3. Export a mono WAV and analyze it.
"$aion_bin" export patterns/first.js --sound kick
"$aion_bin" analyze exports/kick.wav --json > "$tmp/analyze.json"
python3 - "$tmp/analyze.json" <<'PY'
import json
import sys

data = json.load(open(sys.argv[1], encoding="utf-8"))
assert data["ok"], f"analyze failed: {data}"
result = data["result"]
assert result["sample_rate"] == 48000, f"expected 48000 Hz, got {result['sample_rate']}"
assert result["channels"] == 1, f"expected mono (1 channel), got {result['channels']}"
assert result["bits"] == 16, f"expected 16-bit, got {result['bits']}"
assert result["peak_dbfs"] is not None, "expected non-silent export"
print(
    f"Verified mono export analysis: {result['sample_rate']} Hz, "
    f"{result['bits']}-bit, {result['channels']} ch, "
    f"peak {result['peak_dbfs']:.2f} dBFS, duration {result['duration']:.3f} s."
)
PY

# 4. Smoke-test the library maintenance diff workflow against a second fresh library.
"$aion_bin" init "$tmp/fresh"
diff -u "$lib/AGENTS.md" "$tmp/fresh/AGENTS.md"

echo "ok: all guide checks passed"
