// The globals that library files use: sound, midi, pattern and rng. The value of this
// script is the function that reads a file's exports back out for Rust.
(() => {
  "use strict";

  const STEPS_PER_BAR = 16;
  const MAX_BARS = 256;
  // Keep names and events to a sensible number. Rust limits their size.
  const MAX_CYCLE_STEPS = 65536; // Summed over all tracks.
  const MAX_SOUNDS = 10000;

  // What each sound, track and pattern holds. Keeping it here rather than on
  // the object means that only this script can make one.
  const made = new WeakMap();

  const make = (kind, data, methods) => {
    const object = Object.freeze({ ...methods });
    made.set(object, { kind, data });
    return object;
  };

  const dataOf = (value, kind) => {
    const entry = made.get(value);
    return entry?.kind === kind ? entry.data : undefined;
  };

  const show = (value) => {
    if (typeof value === "string") {
      return JSON.stringify(value.length > 40 ? value.slice(0, 40) + "..." : value);
    }
    if (typeof value === "function") return "a function";
    if (Array.isArray(value)) return "an array";
    if (typeof value === "object" && value !== null) {
      return made.has(value) ? `a ${made.get(value).kind}` : "an object";
    }
    return String(value);
  };

  const isPlainObject = (value) => {
    if (typeof value !== "object" || value === null || made.has(value)) return false;
    const prototype = Object.getPrototypeOf(value);
    return prototype === Object.prototype || prototype === null;
  };

  const pitchHz = (note, where) => {
    const match = /^([A-G])([#b]?)(-?[0-9]+)$/.exec(note);
    if (!match) {
      throw new TypeError(`${where}: invalid note ${show(note)}; try F1, F#1 or Gb1`);
    }
    const [, letter, accidental, octave] = match;
    const semitone = { C: 0, D: 2, E: 4, F: 5, G: 7, A: 9, B: 11 }[letter];
    const offset = accidental === "#" ? 1 : accidental === "b" ? -1 : 0;
    const hz = 440 * 2 ** ((Number(octave) - 4) + (semitone + offset - 9) / 12);
    if (!Number.isFinite(hz) || hz <= 0) {
      throw new TypeError(`${where}: note ${show(note)} is outside the frequency range`);
    }
    return hz;
  };

  // A third entry marks a converted pitch for validation against engine specs.
  const readParams = (params, where) => {
    if (!isPlainObject(params)) {
      throw new TypeError(`${where} must be an object of numbers, got ${show(params)}`);
    }
    const entries = Object.entries(params);
    for (const entry of entries) {
      const [name, value] = entry;
      if (name === "note" && typeof value === "string") {
        if (entries.some(([key]) => key === "freq")) {
          throw new TypeError(`${where}: use either note or freq, not both`);
        }
        entry[0] = "freq";
        entry[1] = pitchHz(value, where);
        entry.push(true);
        continue;
      }
      if (!Number.isFinite(value)) {
        throw new TypeError(`${where}: ${name} must be a finite number, got ${show(value)}`);
      }
    }
    return entries;
  };

  const readOptions = (options, where, known) => {
    if (!isPlainObject(options)) {
      throw new TypeError(`${where} must be an object, got ${show(options)}`);
    }
    for (const name of Object.keys(options)) {
      if (!known.includes(name)) {
        throw new TypeError(`${where}: unknown option ${name}; use ${known.join(", ")}`);
      }
    }
    return options;
  };

  const readNumber = (value, where, min, max) => {
    if (!Number.isFinite(value) || value < min || value > max) {
      throw new TypeError(`${where} must be a number from ${min} to ${max}, got ${show(value)}`);
    }
    return value;
  };

  const readWhole = (value, where, min, max) => {
    if (!Number.isInteger(value) || value < min || value > max) {
      throw new TypeError(
        `${where} must be a whole number from ${min} to ${max}, got ${show(value)}`,
      );
    }
    return value;
  };

  const readSeed = (value, where) => {
    if (!Number.isSafeInteger(value)) {
      throw new TypeError(`${where} must be a whole number, got ${show(value)}`);
    }
    return value;
  };

  const readDuration = (duration, where) => {
    if (!(Number.isFinite(duration) && duration > 0)) {
      throw new TypeError(
        `${where} must be a number of seconds above 0, got ${show(duration)}`,
      );
    }
  };

  const readHit = (hit, where) => {
    const entries = readParams(hit, where);
    for (const [name, value] of entries) {
      // Only compiled engine specs can distinguish a native duration control.
      if (name === "gate") readDuration(value, `${where}: gate`);
    }
    return entries;
  };

  const readSymbols = (symbols) => {
    if (!isPlainObject(symbols)) {
      throw new TypeError(`play(): symbols must be an object, got ${show(symbols)}`);
    }
    const hits = new Map();
    for (const [key, hit] of Object.entries(symbols)) {
      const where = `play(): symbol ${show(key)}`;
      if ([...key].length !== 1) {
        throw new TypeError(`${where}: use exactly one character per key`);
      }
      if ("x.|-".includes(key) || key.trim() === "") {
        throw new TypeError(`${where} is reserved; choose another character`);
      }
      hits.set(key, readHit(hit, where));
    }
    return hits;
  };

  const readStepString = (text, hits, ties, sound) => {
    let canTie = false;
    const steps = [];
    for (const [index, character] of [...text].entries()) {
      if (character === "|" || character.trim() === "") continue;
      if (character === "-" && sound) {
        if (!canTie) {
          throw new SyntaxError(`play(): tie at step ${steps.length + 1} must follow a hit or tie`);
        }
        ties.push(steps.length);
        steps.push(null);
        continue;
      }
      canTie = character !== ".";
      if (character === "x") steps.push([]);
      else if (character === ".") steps.push(null);
      else if (hits?.has(character)) steps.push(hits.get(character));
      else {
        throw new SyntaxError(
          `play(): unknown step character ${show(character)} at position ${index + 1}; ` +
            (hits ? "add it to the symbol dictionary" : 'use "x" for a hit and "." for a rest'),
        );
      }
    }
    return steps;
  };

  const readStepArray = (array, readStep) => {
    const steps = [];
    for (let i = 0; i < array.length; i++) {
      const step = array[i];
      if (step !== null && !isPlainObject(step)) {
        throw new TypeError(
          `play(): step ${i + 1} must be null for a rest or an object for a hit, ` +
            `got ${show(step)}`,
        );
      }
      steps.push(step === null ? null : readStep(step, `play(): step ${i + 1}`));
    }
    return steps;
  };

  // What a step of a MIDI track can set.
  const readMidiStep = (step, where) => {
    const { note, velocity } = readOptions(step, where, ["note", "velocity"]);
    if (note !== undefined) readWhole(note, `${where}: note`, 0, 127);
    // In MIDI, a velocity of 0 ends a note.
    if (velocity !== undefined) readWhole(velocity, `${where}: velocity`, 1, 127);
    return Object.entries({ note, velocity }).filter(([, value]) => value !== undefined);
  };

  // Rust finds the line of the call in this.
  const { Error } = globalThis;
  const callStack = () => {
    const { stack } = new Error();
    return typeof stack === "string" ? stack : "";
  };

  // Makes the play method of what a track can play.
  const player = (instrument, readStep) => (written, symbols) => {
    if (symbols !== undefined && (!instrument.sound || typeof written !== "string")) {
      throw new TypeError("play(): a symbol dictionary requires a sound and a step string");
    }
    const ties = [];
    let steps;
    if (typeof written === "string") {
      const hits = symbols === undefined ? undefined : readSymbols(symbols);
      steps = readStepString(written, hits, ties, instrument.sound);
    } else if (Array.isArray(written)) steps = readStepArray(written, readStep);
    else {
      throw new TypeError(`play(): steps must be a string or an array, got ${show(written)}`);
    }
    if (steps.length === 0) throw new RangeError("play(): there are no steps");
    return make("track", { ...instrument, steps, ties, stack: callStack() });
  };

  // Lets Rust copy a sound once, however often it is used.
  let soundCount = 0;

  const sound = (engine, params = {}, options = {}) => {
    if (typeof engine !== "string" || engine === "") {
      throw new TypeError(`sound(): the engine must be a name, got ${show(engine)}`);
    }
    const entries = readParams(params, "sound(): params");
    const { duration, seed = 0, vary = false } = readOptions(options, "sound(): options", [
      "duration",
      "seed",
      "vary",
    ]);
    if (duration !== undefined) readDuration(duration, "sound(): duration");
    readSeed(seed, "sound(): seed");
    if (typeof vary !== "boolean") {
      throw new TypeError(`sound(): vary must be true or false, got ${show(vary)}`);
    }

    const data = {
      id: soundCount++,
      engine,
      params: entries,
      duration,
      seed,
      vary,
      stack: callStack(),
    };
    return make("sound", data, { play: player({ sound: data }, readHit) });
  };

  const midi = (channel, options = {}) => {
    readWhole(channel, "midi(): the channel", 1, 16);
    const { note = 60 } = readOptions(options, "midi(): options", ["note"]);
    readWhole(note, "midi(): note", 0, 127);
    const data = { channel, note };
    return make("MIDI voice", data, { play: player({ midi: data }, readMidiStep) });
  };

  const pattern = (options, tracks) => {
    const {
      bpm,
      bars = 1,
      swing = 50,
      seed = 0,
    } = readOptions(options, "pattern(): options", ["bpm", "bars", "swing", "seed"]);
    readNumber(bpm, "pattern(): bpm", 1, 1000);
    if (!Number.isInteger(bars) || bars < 1 || bars > MAX_BARS) {
      throw new TypeError(
        `pattern(): bars must be a whole number from 1 to ${MAX_BARS}, got ${show(bars)}`,
      );
    }
    readNumber(swing, "pattern(): swing", 50, 80);
    readSeed(seed, "pattern(): seed");

    if (!Array.isArray(tracks)) {
      throw new TypeError(`pattern(): tracks must be an array, got ${show(tracks)}`);
    }
    const length = bars * STEPS_PER_BAR;
    if (tracks.length * length > MAX_CYCLE_STEPS) {
      throw new RangeError(
        `pattern(): too large; bars * ${STEPS_PER_BAR} * tracks can be at most ${MAX_CYCLE_STEPS}`,
      );
    }
    const read = [];
    for (let i = 0; i < tracks.length; i++) {
      const track = dataOf(tracks[i], "track");
      if (track === undefined) {
        throw new TypeError(
          `pattern(): track ${i + 1} must be the result of .play(steps) on a sound or MIDI voice, ` +
            `got ${show(tracks[i])}`,
        );
      }
      if (track.steps.length > length) {
        const needed = Math.ceil(track.steps.length / STEPS_PER_BAR);
        throw new RangeError(
          `pattern(): track ${i + 1} has ${track.steps.length} steps but the pattern has ` +
            `${length}; set bars to ${needed} or shorten the track`,
        );
      }
      read.push(track);
    }
    return make("pattern", { bpm, bars, swing, seed, tracks: read });
  };

  // The sfc32 generator. Returns a function giving numbers from 0 up to 1.
  const generator = (seed) => {
    let a = seed | 0;
    let b = Math.floor(seed / 2 ** 32) | 0;
    let c = 0x9e3779b9 | 0;
    let counter = 1;
    const next = () => {
      const result = (((a + b) | 0) + counter) | 0;
      counter = (counter + 1) | 0;
      a = b ^ (b >>> 9);
      b = (c + (c << 3)) | 0;
      c = (c << 21) | (c >>> 11);
      c = (c + result) | 0;
      return result >>> 0;
    };
    // Similar seeds start out with similar numbers.
    for (let i = 0; i < 16; i++) next();
    return () => ((next() >>> 5) * 2 ** 26 + (next() >>> 6)) / 2 ** 53;
  };

  const rng = (seed) => generator(readSeed(seed, "rng(): seed"));

  for (const [name, value] of Object.entries({ sound, midi, pattern, rng })) {
    Object.defineProperty(globalThis, name, { value });
  }
  Math.random = generator(0);

  // Nothing in the stack of these errors points at the file, so they name the
  // export instead.
  const badExport = (name, message) =>
    Object.assign(new TypeError(message), { exportName: name });

  return (exports) => {
    const sounds = [];
    const batches = [];
    let count = 0;
    const add = (name, value) => {
      const data = dataOf(value, "sound");
      if (data !== undefined && ++count > MAX_SOUNDS) {
        throw badExport(name, `a file can export at most ${MAX_SOUNDS} sounds`);
      }
      return data;
    };

    for (const name of Object.keys(exports)) {
      const value = exports[name];
      if (name === "default") continue;
      const isBatch = Array.isArray(value);
      const data = add(name, value);
      if (!isBatch && data === undefined) continue;
      if (!/^[\p{ID_Start}$_][\p{ID_Continue}$]*$/u.test(name)) {
        throw badExport(name, `the export name ${show(name)} can't be used to name a sound`);
      }
      if (!isBatch) {
        sounds.push({ name, sound: data });
        continue;
      }
      const batch = [];
      for (let i = 0; i < value.length; i++) {
        const entry = add(name, value[i]);
        if (entry === undefined) {
          throw badExport(
            name,
            `${name}[${i}] is ${show(value[i])}, but an exported array can only hold sounds`,
          );
        }
        batch.push({ name: `${name}-${i + 1}`, sound: entry });
      }
      batches.push({ name, sounds: batch });
    }

    let main;
    if (Object.hasOwn(exports, "default")) {
      main = dataOf(exports.default, "pattern");
      if (main === undefined) {
        throw badExport(
          "default",
          `the default export must be a pattern, got ${show(exports.default)}`,
        );
      }
    }
    return { sounds, batches, pattern: main };
  };
})();
