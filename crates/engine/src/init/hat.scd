// Hi-hat: six square waves that clash, plus noise, keeping only the highs.
(
SynthDef(\hat, { |out = 0, amp = 0.5, seed = 0, voice = 0, gate = 1,
	freq = 320, noise = 0.4, lowCut = 7000, decay = 0.08|
	var metal, hiss, sig;

	// Gives this voice noise of its own, whatever else plays, and makes it the
	// same every time for the same seed.
	RandID.ir(voice);
	RandSeed.ir(1, seed);

	// 1. Metal: six square waves at ratios that never line up, which sounds like
	//    struck metal. Try: other ratios, or a freq of 200 for a trashier hat.
	metal = Mix.ar(Pulse.ar(freq * [1, 1.48, 1.8, 2.55, 2.63, 3.9])) / 3;

	// 2. Noise: blends white noise into the metal.
	//    Try: noise 0 for a pure metallic ping, 1 for a soft "tss".
	hiss = WhiteNoise.ar;
	sig = (metal * (1 - noise)) + (hiss * noise);

	// 3. High-pass filter: removes everything below lowCut, leaving the sizzle.
	//    Try: lowCut 3000 for a heavier hat, 11000 for a thin tick.
	sig = HPF.ar(HPF.ar(sig, lowCut), lowCut);

	// 4. Amplitude envelope: closed or open. The voice ends with it.
	//    Try: decay 0.04 for a closed hat, 0.6 for an open one.
	sig = sig * EnvGen.ar(Env.perc(0.001, decay), doneAction: 2);

	// 5. Gate: fades out in 5 ms and ends the voice when gate goes to 0.
	sig = sig * EnvGen.ar(Env.asr(0, 1, 0.005), gate, doneAction: 2);

	// 6. Output: the level, copied to left and right.
	Out.ar(out, (sig * amp) ! 2);
}, metadata: (specs: (
	freq: [100, 800, \exp, 0, 320, "Hz"],
	noise: [0, 1, \lin, 0, 0.4],
	lowCut: [2000, 12000, \exp, 0, 7000, "Hz"],
	decay: [0.01, 1.5, \exp, 0, 0.08, "s"]
)))
)
