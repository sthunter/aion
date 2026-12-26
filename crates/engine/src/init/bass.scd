// Bass: a bright saw wave and a sub-octave, shaped by a closing filter.
(
SynthDef(\bass, { |out = 0, amp = 0.6, seed = 0, voice = 0, gate = 1,
	freq = 55, sub = 0.5, cutoff = 200, envAmount = 3, res = 0.4, decay = 0.5,
	drive = 1.5|
	var saw, low, sweep, sig;

	// Every engine gives its voice randomness of its own and seeds it, though
	// this one uses no noise yet.
	RandID.ir(voice);
	RandSeed.ir(1, seed);

	// 1. Saw oscillator: every harmonic, the raw material for the filter.
	//    Try: Pulse.ar(freq, 0.3) for a hollower, woodier tone.
	saw = Saw.ar(freq);

	// 2. Sub oscillator: a sine one octave down, mixed in for weight.
	//    Try: sub 0 for a lean bass, 1 for one you feel more than hear.
	low = SinOsc.ar(freq * 0.5) * sub;
	sig = (saw + low) * 0.5;

	// 3. Filter envelope: opens the filter at the start, then closes it.
	//    Try: replace 0.5 with 0.1 for a short "pluck".
	sweep = EnvGen.ar(Env.perc(0.002, decay * 0.5));

	// 4. Resonant low-pass filter: starts envAmount octaves above cutoff. res
	//    boosts the frequencies at the edge. Try: res 0.8 for an acid squelch.
	sig = RLPF.ar(sig, (cutoff * (2 ** (sweep * envAmount))).clip(20, 18000), 1 - res);

	// 5. Drive: squashes the peaks, for warmth and grit.
	//    Try: drive 6 for a growl.
	sig = (sig * drive).tanh / drive.tanh;

	// 6. Amplitude envelope: how long the note lasts. The voice ends with it.
	//    Try: decay 0.15 for stabs, 2 for long notes.
	sig = sig * EnvGen.ar(Env.perc(0.003, decay), doneAction: 2);

	// 7. Gate: fades out in 5 ms and ends the voice when gate goes to 0.
	sig = sig * EnvGen.ar(Env.asr(0, 1, 0.005), gate, doneAction: 2);

	// 8. Output: the level, copied to left and right.
	Out.ar(out, (sig * amp) ! 2);
}, metadata: (specs: (
	freq: [25, 500, \exp, 0, 55, "Hz"],
	sub: [0, 1, \lin, 0, 0.5],
	cutoff: [40, 5000, \exp, 0, 200, "Hz"],
	envAmount: [0, 6, \lin, 0, 3, "oct"],
	res: [0, 0.9, \lin, 0, 0.4],
	decay: [0.05, 3, \exp, 0, 0.5, "s"],
	drive: [1, 10, \exp, 0, 1.5]
)))
)
