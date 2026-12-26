//! Compiling `engines/*.scd` into `.cache/`, and checking the engine contract.
//!
//! An engine is a file that evaluates to a SynthDef with the file's name. It
//! compiles to `.cache/<engine>.scsyndef`, with its parameter specs in
//! `.cache/<engine>.specs.json`.

mod cache;
mod source;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};

use crate::diagnostic::Diagnostic;
use crate::report::Error;
use crate::sclang::{
    COMPILE, Control, Description, GivenSpec, Limits, Lost, Number, RandomClass, RandomUgen, Reply,
    SpecFields, Worker,
};
use crate::supercollider::Installation;
use cache::Cache;

pub const DIRECTORY: &str = "engines";
pub const CACHE_DIRECTORY: &str = ".cache";

/// The warps that SuperCollider has a name for.
const WARPS: [&str; 6] = ["lin", "exp", "amp", "db", "sin", "cos"];

/// Controls that Aion sets itself, so sounds cannot.
pub const RESERVED: [&str; 4] = ["out", "seed", "voice", "gate"];

/// The rules that a compiled engine in the cache was checked against. It is this
/// whole file, so that no change to them can be forgotten.
const RULES: &str = include_str!("engines.rs");

/// How often to start over when the file changes while it compiles.
const ATTEMPTS: u32 = 5;

/// What a parameter accepts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParamSpec {
    /// Can be above `max` for a parameter that runs backwards.
    pub min: f64,
    pub max: f64,
    pub warp: Warp,
    /// The value of the SynthDef's control, which is what plays when a sound
    /// does not set the parameter.
    pub default: f64,
    pub units: String,
}

impl Warp {
    /// `None` for a curve that is not finite and for a warp without a name.
    fn from_sclang(warp: &Number) -> Option<Self> {
        match warp {
            Number::Finite(curve) => Some(Warp::Curve(*curve)),
            Number::Other(name) => WARPS
                .contains(&name.as_str())
                .then(|| Warp::Named(name.clone())),
        }
    }
}

impl ParamSpec {
    pub fn contains(&self, value: f64) -> bool {
        (self.min.min(self.max)..=self.min.max(self.max)).contains(&value)
    }
}

/// How a parameter's range is spread out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Warp {
    /// As SuperCollider calls it: `lin`, `exp`, `amp`, `db`, `sin` or `cos`.
    Named(String),
    /// The curvature of an exponential segment.
    Curve(f64),
}

/// By parameter name.
pub type Specs = BTreeMap<String, ParamSpec>;

/// The specs of an engine, and its SynthDef.
type Compiled = (Specs, Vec<u8>);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Compiled,
    /// The cache was up to date.
    Unchanged,
    /// The cache still holds the last version that compiled, if there was one.
    Failed,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Engine {
    pub name: String,
    pub status: Status,
    /// Matches the source file, so `None` if that does not compile.
    pub specs: Option<Specs>,
    /// The compiled SynthDef that belongs to the specs. The file in the cache
    /// may be from another version by now, if another process replaced it.
    pub synthdef: Option<Vec<u8>>,
}

/// The state of every engine, sorted by name.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Build {
    pub engines: Vec<Engine>,
    pub diagnostics: Vec<Diagnostic>,
}

/// Compiles the engines of one library, keeping `sclang` running in between.
/// Dropping it stops `sclang`.
pub struct Compiler {
    root: PathBuf,
    sclang_version: String,
    worker: Worker,
    limits: Limits,
}

impl Compiler {
    /// `sclang` starts when there is something to compile.
    pub fn new(library_root: &Path, installation: &Installation, limits: Limits) -> Self {
        Self {
            root: library_root.to_owned(),
            sclang_version: installation.sclang_version.clone(),
            worker: Worker::new(&installation.binaries.sclang, limits),
            limits,
        }
    }

    /// Setting `stop` makes a build fail soon, also one that runs.
    pub(crate) fn stop_with(&mut self, stop: Arc<AtomicBool>) {
        self.worker.stop_with(stop);
    }

    /// The process ID of `sclang` while it runs.
    pub fn sclang_pid(&self) -> Option<u32> {
        self.worker.pid()
    }

    /// Compiles the engines that changed. Problems in an engine are
    /// diagnostics; an error means that nothing can be compiled.
    pub fn build(&mut self) -> Result<Build, Error> {
        let mut build = Build::default();
        let files = engine_files(&self.root)?;
        for file in files {
            let (engine, diagnostics) = self.build_file(&file)?;
            build.engines.extend(engine);
            build.diagnostics.extend(diagnostics);
        }
        Ok(build)
    }

    /// Like [`Compiler::build`] for one engine, given from the library root.
    /// There is no engine if the file cannot have one because of its name.
    pub(crate) fn build_file(
        &mut self,
        file: &Path,
    ) -> Result<(Option<Engine>, Vec<Diagnostic>), Error> {
        let name = match engine_name(file) {
            Ok(name) => name,
            Err(diagnostic) => return Ok((None, vec![diagnostic])),
        };
        let root = self.root.canonicalize().map_err(|e| {
            Error::new(
                "library_unreadable",
                format!("could not open {}: {e}", self.root.display()),
            )
        })?;
        let cache = Cache::open(&root)?;
        let engine = |status, specs, synthdef| Engine {
            name: name.clone(),
            status,
            specs,
            synthdef,
        };
        Ok(match self.compile(&root, file, &name, &cache)? {
            Ok((status, (specs, synthdef))) => (
                Some(engine(status, Some(specs), Some(synthdef))),
                Vec::new(),
            ),
            Err(diagnostics) => (Some(engine(Status::Failed, None, None)), diagnostics),
        })
    }

    /// `file` is relative to `root`, which must be absolute because `sclang`
    /// can have another working directory.
    fn compile(
        &mut self,
        root: &Path,
        file: &Path,
        name: &str,
        cache: &Cache,
    ) -> Result<Result<(Status, Compiled), Vec<Diagnostic>>, Error> {
        let path = root.join(file);
        let problem = |message: String| vec![Diagnostic::error(message).in_file(file)];
        let mut source = match std::fs::read(&path) {
            Ok(source) => source,
            Err(e) => return Ok(Err(problem(format!("could not read the file: {e}")))),
        };

        for _ in 0..ATTEMPTS {
            let key = cache::key(&[
                env!("CARGO_PKG_VERSION").as_bytes(),
                COMPILE.as_bytes(),
                RULES.as_bytes(),
                self.sclang_version.as_bytes(),
                &source,
            ]);
            if let Some(compiled) = cache.load(name, &key)? {
                return Ok(Ok((Status::Unchanged, compiled)));
            }

            let def = cache.temporary(name, "scsyndef")?;
            let answer = self.worker.compile(&path, def.path())?;

            // `sclang` read the file by itself, so make sure that it got this
            // version. But another one could take as long again.
            match std::fs::read(&path) {
                _ if matches!(answer, Err(Lost::TimedOut)) => {}
                Ok(now) if now == source => {}
                Ok(now) => {
                    source = now;
                    continue;
                }
                Err(e) => return Ok(Err(problem(format!("could not read the file: {e}")))),
            }
            let text = String::from_utf8_lossy(&source);
            let specs = match answer {
                Ok((reply, posted)) => check_reply(reply, &posted, file, name, &text),
                Err(Lost::TimedOut) => Err(problem(format!(
                    "stopped compiling after {} seconds; look for a loop that never ends",
                    self.limits.compile.as_secs_f64()
                ))),
                Err(Lost::Quit) => Err(problem(
                    "sclang quit while compiling this file; look for code that exits or crashes it"
                        .to_owned(),
                )),
                Err(Lost::Stopped) => {
                    return Err(Error::new("internal", format!("stopped compiling {name}")));
                }
            };
            return match specs {
                Ok(specs) => {
                    let synthdef = cache.store(name, &key, def, &specs)?;
                    Ok(Ok((Status::Compiled, (specs, synthdef))))
                }
                Err(diagnostics) => Ok(Err(diagnostics)),
            };
        }
        Ok(Err(problem(
            "the file kept changing while it was compiled; try again".to_owned(),
        )))
    }
}

/// Where the compiled SynthDef of an engine is.
pub(crate) fn synthdef_path(root: &Path, engine: &str) -> PathBuf {
    let file = format!("{engine}.scsyndef");
    root.join(CACHE_DIRECTORY).join(file)
}

/// The path of each engine from the library root, sorted.
pub(crate) fn engine_files(root: &Path) -> Result<Vec<PathBuf>, Error> {
    let directory = root.join(DIRECTORY);
    let unreadable = |e: std::io::Error| {
        Error::new(
            "library_unreadable",
            format!("could not list {}: {e}", directory.display()),
        )
    };
    let entries = match std::fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(unreadable(e)),
    };
    let mut files = Vec::new();
    for entry in entries {
        let name = PathBuf::from(entry.map_err(unreadable)?.file_name());
        let hidden = name.as_os_str().as_encoded_bytes().starts_with(b".");
        if !hidden && name.extension().is_some_and(|e| e == "scd") {
            files.push(Path::new(DIRECTORY).join(name));
        }
    }
    files.sort();
    Ok(files)
}

fn engine_name(file: &Path) -> Result<String, Diagnostic> {
    file.file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|name| !name.contains(char::is_control))
        .map(str::to_owned)
        .ok_or_else(|| {
            Diagnostic::error("the file name must be valid UTF-8 without control characters")
                .in_file(file)
        })
}

/// The specs of an engine that keeps the contract, or everything wrong with it.
fn check_reply(
    reply: Reply,
    posted: &str,
    file: &Path,
    name: &str,
    source: &str,
) -> Result<Specs, Vec<Diagnostic>> {
    let at = |message: String, line: Option<u32>| {
        let diagnostic = Diagnostic::error(message).in_file(file);
        match line {
            Some(line) => diagnostic.at_line(line),
            None => diagnostic,
        }
    };
    match reply {
        Reply::Ok(description) => check_contract(description, name).map_err(|problems| {
            let line = source::only_line_of(source, "SynthDef");
            problems.into_iter().map(|p| at(p, line)).collect()
        }),
        Reply::Syntax => {
            let (message, line) = source::syntax_error(posted, source);
            Err(vec![at(message, line)])
        }
        Reply::Failed { message, selector } => {
            let line = selector.and_then(|selector| source::only_line_of(source, &selector));
            let message = message.trim().trim_start_matches("ERROR: ").to_owned();
            Err(vec![at(message, line)])
        }
        Reply::NoSynthdef { found } => Err(vec![at(
            format!(
                "the file must end with a SynthDef, but its value is of class {found}; write \
                 SynthDef(\\{name}, {{ ... }}) as the last expression"
            ),
            None,
        )]),
    }
}

fn check_contract(description: Description, name: &str) -> Result<Specs, Vec<String>> {
    let mut problems = Vec::new();
    if description.name != name {
        problems.push(format!(
            "the SynthDef is called {:?}, but the file is {name}.scd; give both the same name",
            description.name
        ));
    }

    let has = |name: &str| description.controls.iter().any(|c| c.name == name);
    for (control, purpose) in [
        ("out", "the bus to play to"),
        ("amp", "the level of a sound"),
        ("seed", "the seed for RandSeed.ir"),
        (
            "voice",
            "which keeps the noise of overlapping voices apart; add voice = 0 to the arguments, \
             and RandID.ir(voice); on a line before RandSeed.ir(1, seed);",
        ),
        ("gate", "which ends a sound when it goes to 0"),
    ] {
        if !has(control) {
            problems.push(format!("there is no control {control:?}, {purpose}"));
        }
    }
    if has("out") {
        check_outputs(&description, &mut problems);
    }
    let mut random = description.random.iter();
    if has("seed") && !random.any(|ugen| ugen.class == RandomClass::RandSeed && ugen.fed) {
        problems.push(
            "the seed control does not feed RandSeed.ir, so noise would differ each time; add \
             RandSeed.ir(1, seed)"
                .to_owned(),
        );
    }
    if has("voice") {
        // An engine from before `voice` was reserved can have a parameter of that
        // name. It had to have a spec.
        if description.specs.iter().any(|spec| spec == "voice") {
            problems.push(
                "metadata has a spec for \"voice\", but Aion sets voice itself, to another number \
                 for each voice; if the engine has a parameter of that name, rename it and its \
                 spec, otherwise remove the spec; then have voice = 0 in the arguments, only for \
                 RandID.ir(voice); on a line before RandSeed.ir(1, seed);"
                    .to_owned(),
            );
        } else {
            problems.extend(check_generator(&description.random));
        }
    }

    let mut specs = Specs::new();
    for control in &description.controls {
        if RESERVED.contains(&control.name.as_str()) {
            continue;
        }
        match check_control(control) {
            Ok(spec) => {
                specs.insert(control.name.clone(), spec);
            }
            Err(problem) => problems.push(problem),
        }
    }
    for spec in description.specs.iter().filter(|spec| !has(spec)) {
        problems.push(format!(
            "metadata has a spec for {spec:?}, but there is no such control"
        ));
    }

    if problems.is_empty() {
        Ok(specs)
    } else {
        Err(problems)
    }
}

/// What is wrong with how an engine that has the `voice` control chooses its
/// random generator.
fn check_generator(random: &[RandomUgen]) -> Option<String> {
    let is_id = |ugen: &RandomUgen| ugen.class == RandomClass::RandID;
    let Some(last) = random.iter().rposition(is_id) else {
        return Some(
            "the voice control does not feed RandID.ir, so overlapping voices would change each \
             other's noise; add RandID.ir(voice); on a line before RandSeed.ir(1, seed);"
                .to_owned(),
        );
    };
    if random.iter().any(|ugen| is_id(ugen) && !ugen.fed) {
        return Some(
            "there is a RandID that is not RandID.ir(voice), so this could change the noise of \
             other voices; have only RandID.ir(voice); on a line before RandSeed.ir(1, seed);"
                .to_owned(),
        );
    }
    // A seed that comes first goes to a generator that others use.
    random[..last].iter().any(|ugen| !is_id(ugen)).then(|| {
        "RandID.ir comes after RandSeed.ir, so this would change the noise of other voices; \
             put RandID.ir(voice); on a line before RandSeed.ir(1, seed);"
            .to_owned()
    })
}

fn check_outputs(description: &Description, problems: &mut Vec<String>) {
    if description.outputs.is_empty() {
        problems.push("there is no output; add Out.ar(out, ...) with two channels".to_owned());
    }
    for output in &description.outputs {
        let ugen = &output.ugen;
        if !output.to_out {
            problems.push(format!(
                "{ugen} does not write to the bus in the out control; use {ugen}.ar(out, ...)"
            ));
        }
        if !output.audio {
            problems.push(format!(
                "{ugen} writes a control signal; use {ugen}.ar to write audio"
            ));
        } else if output.channels != 2 {
            problems.push(format!(
                "the output must be stereo, but {ugen} writes {} channel{}",
                output.channels,
                if output.channels == 1 { "" } else { "s" }
            ));
        }
    }
}

fn check_control(control: &Control) -> Result<ParamSpec, String> {
    let name = &control.name;
    if control.channels != 1 {
        return Err(format!(
            "control {name:?} is an array of {} values, but a parameter is a single number",
            control.channels
        ));
    }
    let Number::Finite(default) = control.default else {
        return Err(format!(
            "the default of control {name:?} is {}, but it must be a finite number",
            control.default
        ));
    };
    let spec = match &control.spec {
        Some(GivenSpec::Valid(fields)) => check_spec(name, default, fields)?,
        // The contract asks for a spec for every control but this one.
        None if name == "amp" => ParamSpec {
            min: 0.0,
            max: 1.0,
            warp: Warp::Named("amp".to_owned()),
            default,
            units: String::new(),
        },
        None => {
            return Err(format!(
                "control {name:?} has no spec; add one to the SynthDef, as in \
                 metadata: (specs: ({name}: [0, 1, \\lin, 0, {default}]))"
            ));
        }
        Some(GivenSpec::Invalid(_)) => {
            return Err(format!(
                "the spec of control {name:?} is not valid; write it as \
                 [min, max, warp, step, default, units]"
            ));
        }
    };
    if !spec.contains(default) {
        return Err(format!(
            "the default of control {name:?} is {default}, outside its range of {} to {}",
            spec.min, spec.max
        ));
    }
    Ok(spec)
}

fn check_spec(name: &str, default: f64, fields: &SpecFields) -> Result<ParamSpec, String> {
    let SpecFields {
        min,
        max,
        warp,
        units,
    } = fields;
    let known_warp = Warp::from_sclang(warp);
    let (Number::Finite(low), Number::Finite(high)) = (min, max) else {
        // Shows how to write the spec, keeping the parts that are fine.
        let end = |number: &Number, name: &str| match number {
            Number::Finite(number) => number.to_string(),
            Number::Other(_) => name.to_owned(),
        };
        let warp = match known_warp {
            Some(Warp::Named(warp)) => format!("\\{warp}"),
            Some(Warp::Curve(curve)) => curve.to_string(),
            None => "warp".to_owned(),
        };
        return Err(format!(
            "the spec of control {name:?} goes from {min} to {max}, but both ends must be finite \
             numbers; write it as [{}, {}, {warp}, 0, {default}, {units:?}]",
            end(min, "min"),
            end(max, "max"),
        ));
    };
    let Some(warp) = known_warp else {
        return Err(format!(
            "the spec of control {name:?} has the warp {warp}; use a finite number for a curve, \
             or one of \\{}",
            WARPS.join(", \\")
        ));
    };
    Ok(ParamSpec {
        min: *low,
        max: *high,
        warp,
        default,
        units: units.clone(),
    })
}
