// Evaluates one engine file, writes its SynthDef to defPath, and posts the
// marker followed by a line of JSON that describes the SynthDef. Rust sends
// this whole function for every compile, so sclang keeps nothing of it, and
// decides from the description whether the engine keeps the contract.
{ |path, defPath, marker|
	var quote = { |text|
		"\"" ++ text.asString.collectAs({ |char|
			var code = char.ascii;
			case
			{ (code >= 0) and: { code < 32 } } { " " }
			{ (char == $\\) or: { char == $" } } { "\\" ++ char }
			{ char.asString }
		}, Array).join ++ "\""
	};
	// JSON has no infinity, so that and anything else that is not a finite
	// number is sent as text.
	var number = { |value|
		if (value.isNumber and: { value.isKindOf(Complex).not } and: { value.isNaN.not }
			and: { value.abs < inf }) { value.asFloat.asCompileString } { quote.(value) }
	};
	var object = { |pairs|
		"{" ++ pairs.clump(2).collect { |pair| quote.(pair[0]) ++ ":" ++ pair[1] }.join(",") ++ "}"
	};
	var list = { |items| "[" ++ items.asArray.join(",") ++ "]" };

	var describeSpec = { |given|
		var spec = try { given.asSpec };
		if (spec.isKindOf(ControlSpec)) {
			// Nil for a warp class without a name.
			var warp = spec.warp.asSpecifier ? spec.warp.class.name;
			object.([
				\min, number.(spec.minval),
				\max, number.(spec.maxval),
				\warp, if (warp.isNumber) { number.(warp) } {
					// Both of these have two names.
					quote.((linear: \lin, exponential: \exp)[warp] ? warp)
				},
				\units, quote.(spec.units)
			])
		} { "\"invalid\"" }
	};

	// Whether a UGen input is the control called name.
	var isControl = { |def, input, name|
		var control = def.allControlNames.detect { |each| each.name == name };
		control.notNil and: { input.isKindOf(OutputProxy) }
		and: { input.source.class.isControlUGen }
		and: { (input.source.specialIndex + input.outputIndex) == control.index }
	};
	// Whether the control called name is anywhere upstream of a UGen input.
	var dependsOn = { |def, input, name|
		var seen = IdentitySet.new;
		var visit = { |each|
			isControl.(def, each, name) or: {
				var ugen = if (each.isKindOf(OutputProxy)) { each.source } { each };
				ugen.isKindOf(UGen) and: { seen.includes(ugen).not } and: {
					seen.add(ugen);
					ugen.inputs.asArray.any(visit)
				}
			}
		};
		visit.(input)
	};

	var describe = { |def|
		var specs = def.metadata.tryPerform(\at, \specs);
		var controls = def.allControlNames.asArray.reject { |each| each.rate == \noncontrol };
		specs = if (specs.isKindOf(Dictionary)) { specs } { () };
		object.([
			\status, quote.(\ok),
			\name, quote.(def.name),
			\controls, list.(controls.collect { |control|
				var spec = specs[control.name];
				object.([
					\name, quote.(control.name),
					\channels, control.defaultValue.asArray.size,
					\default, number.(control.defaultValue),
					\spec, if (spec.isNil) { "null" } { describeSpec.(spec) }
				])
			}),
			\specs, list.(specs.keys.asArray.collect(quote)),
			\outputs, list.(def.children.select { |ugen|
				ugen.isKindOf(AbstractOut) and: { ugen.writesToBus }
			}.collect { |ugen|
				object.([
					\ugen, quote.(ugen.class.name),
					\audio, ugen.rate == \audio,
					\channels, ugen.numAudioChannels,
					\to_out, isControl.(def, ugen.inputs[0], \out)
				])
			}),
			// The children are in the order in which they run.
			\random, list.(def.children.select { |ugen|
				ugen.isKindOf(RandID) or: { ugen.isKindOf(RandSeed) }
			}.collect { |ugen|
				object.([
					\class, quote.(ugen.class.name),
					\fed, ugen.rate == \scalar and: {
						if (ugen.isKindOf(RandID)) {
							isControl.(def, ugen.inputs[0], \voice)
						} {
							// It sets the seed only when its trigger is above 0.
							(ugen.inputs[0].isNumber.not or: { ugen.inputs[0] > 0 })
							and: { dependsOn.(def, ugen.inputs[1], \seed) }
						}
					}
				])
			})
		])
	};

	// Whether the engine's own code, rather than the class library, sent the
	// message that was not understood.
	var sentByEngine = { |error|
		var frame = error.protectedBacktrace, def;
		while {
			frame.notNil and: {
				def = frame.functionDef;
				(def.isKindOf(Method) and: { def.name == \doesNotUnderstand }).not
			}
		} { frame = frame.caller };
		def = frame !? { frame.caller !? { frame.caller.functionDef } };
		while { def.notNil and: { def.isKindOf(Method).not } and: { def.context.notNil } } {
			def = def.context
		};
		def.notNil and: { def.isKindOf(Method).not }
	};
	var failed = { |message, selector|
		object.([
			\status, quote.(\failed),
			\message, quote.(message),
			\selector, if (selector.isNil) { "null" } { quote.(selector) }
		])
	};
	var describeError = { |error|
		case
		{ error.isKindOf(DoesNotUnderstandError) } {
			failed.(
				"message '%' not understood by %".format(
					error.selector,
					if (error.receiver.isNil) { "nil" } {
						if (error.receiver.isKindOf(Class)) { error.receiver.name } {
							"an instance of " ++ error.receiver.class.name
						}
					}
				),
				if (sentByEngine.(error)) { error.selector }
			)
		}
		{ error.isKindOf(Exception) } { failed.(error.errorString) }
		{ failed.("threw " ++ error.asString) }
	};

	var knownSpecs = Spec.specs.copy;
	var interpreter = thisProcess.interpreter;
	// The variables a to z. sclang sets some when it starts, such as s.
	var variables = (97..122).collect { |code| code.asAscii.asSymbol };
	var values = variables.collect { |name| interpreter.perform(name) };
	var server = Server.default;
	var options = server.options.copy;
	var executingPath = thisProcess.nowExecutingPath;
	var reply = try {
		var function = interpreter.compileFile(path);
		if (function.isNil) {
			// sclang has posted what is wrong and where.
			object.([\status, quote.(\syntax)])
		} {
			var result;
			// Engines that pick random numbers as they are built must come out
			// the same every time.
			thisThread.randSeed = 0;
			thisProcess.nowExecutingPath = path;
			result = Environment.new.use { function.value };
			if (result.isKindOf(SynthDef)) {
				var file = File(defPath, "wb");
				if (file.isOpen) {
					protect { [result].writeDef(file) } { file.close };
					describe.(result)
				} { failed.("could not write " ++ defPath) }
			} {
				object.([\status, quote.(\no_synthdef), \found, quote.(result.class.name)])
			}
		}
	} { |error| describeError.(error) };

	// Put back what the engine could have changed, so that the next one
	// compiles as it would in a new sclang.
	thisProcess.nowExecutingPath = executingPath;
	// Before the variables, because it also sets s.
	Server.default = server;
	server.options = options;
	variables.do { |name, index| interpreter.perform(name.asSetter, values[index]) };
	Spec.specs = knownSpecs;
	TempoClock.all.do { |clock| clock.clear };
	SystemClock.clear;
	AppClock.clear;

	Post << "\n" << marker << reply << "\n";
}
