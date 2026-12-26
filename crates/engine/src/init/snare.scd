// Snare: two low tones for the drum head, and filtered noise for the wires.
(
SynthDef(\snare, { |out = 0, amp = 0.7, seed = 0, voice = 0, gate = 1,
	freq = 180, decay = 0.25, snares = 0.6, lowCut = 1500, highCut = 9000|
	var head, wires, sig;

	// Gives this voice noise of its own, whatever else plays, and makes it the
	// same every time for the same seed.
	RandID.ir(voice);
	RandSeed.ir(1, seed);

	// 1. Head: two sines that are not in tune with each other, like a drum skin.
	//    Try: a freq of 120 for a fat snare, 300 for a tight, high one.
	head = (SinOsc.ar(freq) + SinOsc.ar(freq * 1.59)) * 0.5;

	// 2. Head envelope: the tone dies in half the time of the noise.
	//    Try: replace 0.5 with 1 to make the tone ring longer.
	head = head * EnvGen.ar(Env.perc(0.001, decay * 0.5));

	// 3. Wires: white noise, with the lows cut below lowCut and the highs above
	//    highCut. Try: PinkNoise.ar for a darker, softer rattle.
	wires = LPF.ar(HPF.ar(WhiteNoise.ar, lowCut), highCut);

	// 4. Wire envelope: how long the snare sizzles. The voice ends with it.
	//    Try: decay 0.1 for a dry hit, 0.6 for a splashy one.
	wires = wires * EnvGen.ar(Env.perc(0.001, decay), doneAction: 2);

	// 5. Mix: snares at 0 is all tone (like a tom), at 1 is all noise.
	sig = (head * (1 - snares)) + (wires * snares);

	// 6. Gate: fades out in 5 ms and ends the voice when gate goes to 0.
	sig = sig * EnvGen.ar(Env.asr(0, 1, 0.005), gate, doneAction: 2);

	// 7. Output: the level, copied to left and right.
	Out.ar(out, (sig * amp) ! 2);
}, metadata: (specs: (
	freq: [80, 400, \exp, 0, 180, "Hz"],
	decay: [0.05, 1, \exp, 0, 0.25, "s"],
	snares: [0, 1, \lin, 0, 0.6],
	lowCut: [200, 5000, \exp, 0, 1500, "Hz"],
	highCut: [3000, 18000, \exp, 0, 9000, "Hz"]
)))
)
