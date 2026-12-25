//! Evaluating library `.js` files into sounds and patterns.
//!
//! Each evaluation gets a fresh QuickJS engine with no clock, network or file
//! access other than importing `.js` files inside the library. `js/api.js`
//! defines the globals the files use.

mod locate;
mod read;
mod tokens;

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use rquickjs::context::{EvalOptions, intrinsic};
use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::module::Declared;
use rquickjs::promise::PromiseState;
use rquickjs::{Context, Ctx, Exception, Function, Module, Object, Persistent, Runtime, Value};

use crate::diagnostic::Diagnostic;
use crate::pattern::{Origin, Pattern, Sound};
use crate::report::Error;
use locate::{Location, Sources};
use read::Reader;

const API: &str = include_str!("js/api.js");
const API_NAME: &str = "aion:api";

/// How deep JavaScript calls may nest, in bytes of stack.
const JS_STACK: usize = 1 << 20;
/// Leaves room above [`JS_STACK`] for engine internals and Rust.
const THREAD_STACK: usize = 8 << 20;

/// Extra time for the engine to stop by itself once its time is up.
const STOP_GRACE: Duration = Duration::from_secs(1);

/// How often to look whether the result is still wanted.
const TICK: Duration = Duration::from_millis(20);

/// Everything the engine offers except `Date`, `performance` and `WeakRef`,
/// which would make results depend on the clock or on garbage collection.
type Intrinsics = (
    intrinsic::Eval,
    intrinsic::RegExpCompiler,
    intrinsic::RegExp,
    intrinsic::Json,
    intrinsic::Proxy,
    intrinsic::MapSet,
    intrinsic::TypedArrays,
    intrinsic::Promise,
);

/// What a file exports.
#[derive(Debug, Clone, PartialEq)]
pub struct Evaluation {
    /// Sounds exported on their own, sorted by name.
    pub sounds: Vec<NamedSound>,
    /// Exported arrays of sounds, sorted by name.
    pub batches: Vec<Batch>,
    /// The default export.
    pub pattern: Option<Pattern>,
    sources: Sources,
}

impl Evaluation {
    /// The line of the call that `origin` stands for, in the file it names.
    /// `function` is the name of what was called.
    pub fn line(&self, origin: &Origin, function: &str) -> u32 {
        self.sources
            .get(&*origin.file)
            .and_then(|source| {
                locate::call_line(source, origin.line, origin.column, Some(function))
            })
            .unwrap_or(origin.line)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NamedSound {
    pub name: String,
    pub sound: Sound,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Batch {
    pub name: String,
    /// Named by position from 1: `kicks-1`, `kicks-2` and so on.
    pub sounds: Vec<NamedSound>,
}

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub time: Duration,
    /// Bytes the JavaScript engine may allocate. The copy of its results may
    /// take about as much again.
    pub memory: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            time: Duration::from_secs(2),
            memory: 64 << 20,
        }
    }
}

/// Evaluates `file`, given relative to the library root or as an absolute path
/// inside it. Diagnostics name files relative to the root.
pub fn evaluate(library_root: &Path, file: &Path) -> Result<Evaluation, Error> {
    evaluate_with(library_root, file, Limits::default())
}

pub fn evaluate_with(
    library_root: &Path,
    file: &Path,
    limits: Limits,
) -> Result<Evaluation, Error> {
    let stop = AtomicBool::new(false);
    evaluate_watched(library_root, file, limits, Arc::new(|_| ()), &stop)
}

/// Told the path of each file that an evaluation needs, just before it looks
/// for the file. The same path can come more than once.
pub(crate) type OnFile = Arc<dyn Fn(PathBuf) + Send + Sync>;

/// Like [`evaluate_with`]. `on_file` learns of `file` and of every import, even
/// if there is no such file. Setting `stop` gives up, with any error.
pub(crate) fn evaluate_watched(
    library_root: &Path,
    file: &Path,
    limits: Limits,
    on_file: OnFile,
    stop: &AtomicBool,
) -> Result<Evaluation, Error> {
    let unreadable = |message: String| {
        Error::new(
            "js_unreadable",
            format!("could not read {}: {message}", file.display()),
        )
        .with_diagnostic(Diagnostic::error(message).in_file(file))
    };
    on_file(library_root.join(file));
    let root = library_root
        .canonicalize()
        .map_err(|e| unreadable(e.to_string()))?;
    let name = library_name(&root, &root.join(file)).map_err(unreadable)?;
    let source =
        std::fs::read_to_string(root.join(&name)).map_err(|e| unreadable(e.to_string()))?;

    // A few built-in functions can run for hours without checking the time
    // limit. A separate thread lets this function return regardless; such a
    // thread is left behind. It also gives the engine a stack of known size.
    let (sender, receiver) = mpsc::channel();
    let entry = name.clone();
    let internal = |message: String| Error::new("internal", message);
    std::thread::Builder::new()
        .name("aion-js".to_owned())
        .stack_size(THREAD_STACK)
        .spawn(move || {
            let _ = sender.send(run(root, &entry, source, limits, on_file));
        })
        .map_err(|e| internal(format!("could not start the JavaScript engine: {e}")))?;

    let deadline = Instant::now() + limits.time + STOP_GRACE;
    let answer = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match receiver.recv_timeout(left.min(TICK)) {
            Err(mpsc::RecvTimeoutError::Timeout) if stop.load(Ordering::Relaxed) => {
                return Err(internal(format!("stopped evaluating {name}")));
            }
            Err(mpsc::RecvTimeoutError::Timeout) if !left.is_zero() => {}
            answer => break answer,
        }
    };
    let failure = match answer {
        Ok(Ok(evaluation)) => return Ok(evaluation),
        Ok(Err(failure)) => failure,
        Err(mpsc::RecvTimeoutError::Timeout) => Failure::timeout(limits),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            return Err(internal(format!("the JavaScript engine crashed on {name}")));
        }
    };
    let mut diagnostic =
        Diagnostic::error(&failure.message).in_file(failure.file.as_deref().unwrap_or(&name));
    if let Some(line) = failure.line {
        diagnostic = diagnostic.at_line(line);
    }
    Err(Error::new(failure.code, format!("could not evaluate {name}")).with_diagnostic(diagnostic))
}

#[derive(Debug)]
struct Failure {
    code: &'static str,
    message: String,
    /// `None` stands for the file being evaluated.
    file: Option<String>,
    line: Option<u32>,
}

impl Failure {
    fn new(message: impl Into<String>) -> Self {
        Self {
            code: "js_failed",
            message: message.into(),
            file: None,
            line: None,
        }
    }

    fn timeout(limits: Limits) -> Self {
        Self {
            code: "js_limit",
            ..Self::new(format!(
                "stopped after {} seconds; look for a loop that never ends",
                limits.time.as_secs_f64()
            ))
        }
    }

    fn out_of_memory(limits: Limits) -> Self {
        Self {
            code: "js_limit",
            ..Self::new(format!(
                "used more than the {} MB of memory a file may use; look for an array or string \
                 that keeps growing",
                limits.memory >> 20
            ))
        }
    }

    fn at(mut self, location: Option<Location>) -> Self {
        if let Some((file, line)) = location {
            self.file = Some(file);
            self.line = line;
        }
        self
    }
}

fn run(
    root: PathBuf,
    entry: &str,
    source: String,
    limits: Limits,
    on_file: OnFile,
) -> Result<Evaluation, Failure> {
    let sources = Rc::new(RefCell::new(Sources::new()));

    let engine_error = |e: rquickjs::Error| Failure::new(format!("JavaScript engine: {e}"));
    let runtime = Runtime::new().map_err(engine_error)?;
    runtime.set_memory_limit(limits.memory);
    runtime.set_max_stack_size(JS_STACK);
    runtime.set_loader(
        LibraryResolver {
            root: root.clone(),
            sources: sources.clone(),
            on_file,
        },
        LibraryLoader {
            root: root.clone(),
            sources: sources.clone(),
        },
    );
    let timer = Rc::new(Timer {
        deadline: Instant::now() + limits.time,
        expired: Cell::new(false),
    });
    let interrupt = timer.clone();
    runtime.set_interrupt_handler(Some(Box::new(move || interrupt.check())));

    let rejections = Rejections::track(&runtime);

    let context = Context::custom::<Intrinsics>(&runtime).map_err(engine_error)?;
    let evaluate = |ctx: Ctx| {
        let result = evaluate_module(&ctx, entry, source, &sources, &rejections, limits, &timer);
        let thrown = match result {
            Ok(evaluation) if !timer.expired.get() => return Ok(evaluation),
            Ok(_) => return Err(Failure::timeout(limits)),
            Err(Stop::Failed(failure)) => return Err(failure),
            Err(Stop::Engine(rquickjs::Error::Exception)) => ctx.catch(),
            Err(Stop::Engine(_)) if timer.expired.get() => return Err(Failure::timeout(limits)),
            Err(Stop::Engine(rquickjs::Error::Allocation)) => {
                return Err(Failure::out_of_memory(limits));
            }
            Err(Stop::Engine(e)) => return Err(engine_error(e)),
        };
        Err(describe(
            &thrown,
            &root,
            entry,
            &sources.borrow(),
            limits,
            timer.expired.get(),
        ))
    };
    context.with(|ctx| {
        let result = evaluate(ctx);
        // The list holds JavaScript values, which must not outlive the engine.
        rejections.clear();
        result
    })
}

/// The time limit of one evaluation.
struct Timer {
    deadline: Instant,
    expired: Cell<bool>,
}

impl Timer {
    /// Whether time is up. Once it is, it stays so.
    fn check(&self) -> bool {
        if Instant::now() >= self.deadline {
            self.expired.set(true);
        }
        self.expired.get()
    }
}

/// Promises that failed with nothing waiting for them, and their reasons.
#[derive(Clone, Default)]
struct Rejections(Rc<RefCell<Vec<[Persistent<Value<'static>>; 2]>>>);

impl Rejections {
    fn track(runtime: &Runtime) -> Self {
        let rejections = Self::default();
        let list = rejections.0.clone();
        runtime.set_host_promise_rejection_tracker(Some(Box::new(
            move |ctx, promise, reason, is_handled| {
                let mut list = list.borrow_mut();
                if !is_handled {
                    list.push([promise, reason].map(|value| Persistent::save(&ctx, value)));
                    return;
                }
                // Something started waiting after all.
                let found = list.iter().rposition(|[rejected, _]| {
                    let rejected = rejected.clone().restore(&ctx);
                    rejected.is_ok_and(|rejected| rejected == promise)
                });
                if let Some(index) = found {
                    list.remove(index);
                }
            },
        )));
        rejections
    }

    fn first_reason<'js>(&self, ctx: &Ctx<'js>) -> rquickjs::Result<Option<Value<'js>>> {
        let first = self.0.borrow().first().map(|[_, reason]| reason.clone());
        first.map(|reason| reason.restore(ctx)).transpose()
    }

    fn clear(&self) {
        // Freeing a value can run code that comes back to the list.
        let list = self.0.take();
        drop(list);
    }
}

/// Why an evaluation ended early.
enum Stop {
    Engine(rquickjs::Error),
    Failed(Failure),
}

impl From<rquickjs::Error> for Stop {
    fn from(error: rquickjs::Error) -> Self {
        Stop::Engine(error)
    }
}

fn evaluate_module(
    ctx: &Ctx<'_>,
    entry: &str,
    source: String,
    sources: &RefCell<Sources>,
    rejections: &Rejections,
    limits: Limits,
    timer: &Timer,
) -> Result<Evaluation, Stop> {
    let mut options = EvalOptions::default();
    options.filename = Some(API_NAME.to_owned());
    let read_exports: Function = ctx.eval_with_options(API, options)?;

    let (module, promise) = declare(ctx, entry, source, sources)?.eval()?;
    // A failed job belongs to a promise. If the file depends on that promise,
    // the file's own promise fails too.
    while ctx.drain_jobs().is_err() && !timer.expired.get() {}
    if let Some(result) = promise.result::<Value>() {
        result?;
    }
    if let Some(reason) = rejections.first_reason(ctx)? {
        return Err(ctx.throw(reason).into());
    }
    if promise.state() == PromiseState::Pending && !timer.expired.get() {
        return Err(Stop::Failed(Failure::new(
            "never finished: it awaits a promise that nothing resolves",
        )));
    }

    let exports: Object = read_exports.call((module.namespace()?,))?;
    let sources = sources.borrow();
    Ok(Reader::new(limits.memory, timer, &sources).evaluation(&exports)?)
}

/// Turns a thrown value into a message and the place it came from.
fn describe(
    thrown: &Value<'_>,
    root: &Path,
    entry: &str,
    sources: &Sources,
    limits: Limits,
    timed_out: bool,
) -> Failure {
    let exception = thrown.as_object().cloned().and_then(Exception::from_object);
    let stack = exception.as_ref().and_then(Exception::stack);
    let frame = stack.and_then(|stack| locate::innermost_frame(&stack, sources));
    let from_stack = frame.as_ref().map(|frame| (frame.file.clone(), frame.line));
    if timed_out {
        // The engine does not record where a loop was interrupted, so the line
        // in the stack can be a different one.
        let mut failure = Failure::timeout(limits).at(from_stack);
        failure.line = None;
        return failure;
    }
    let Some(exception) = exception else {
        // With no memory left, the engine cannot even create the error.
        if thrown.is_null() {
            return Failure::out_of_memory(limits);
        }
        let shown = match thrown.as_string().and_then(|s| s.to_string().ok()) {
            Some(text) => format!("{text:?}"),
            None => format!("a value of type {}", thrown.type_name()),
        };
        return Failure::new(format!(
            "threw {shown}; throw new Error(...) instead to get a line number"
        ));
    };

    let property = |name: &str| {
        exception
            .as_object()
            .get::<_, Option<String>>(name)
            .ok()
            .flatten()
    };
    let kind = property("name").unwrap_or_else(|| "Error".to_owned());
    let message = exception.message().unwrap_or_default();
    if kind == "InternalError" && message == "out of memory" {
        return Failure::out_of_memory(limits).at(from_stack);
    }
    let location = frame
        .map(|frame| {
            let line = called_function(&frame, &message).and_then(|function| {
                locate::call_line(
                    sources.get(&frame.file)?,
                    frame.line?,
                    frame.column,
                    function,
                )
            });
            (frame.file, line.or(frame.line))
        })
        .or_else(|| {
            let name = property("exportName")?;
            let line = locate::export_line(sources.get(entry)?, &name)?;
            Some((entry.to_owned(), Some(line)))
        })
        .or_else(|| {
            locate::missing_export(&message, sources, |base, specifier| {
                resolve(root, base, specifier).ok()
            })
        });
    let message = if message.is_empty() { kind } else { message };
    Failure::new(message).at(location)
}

/// Whether an error comes from a call made directly in `frame`, so that its
/// line should be where the call starts. Gives the function's name if known.
fn called_function<'a>(frame: &locate::Frame, message: &'a str) -> Option<Option<&'a str>> {
    match frame.callees.last() {
        // Messages from `api.js` start with the function, as in `play(): `.
        Some(callee) if callee.contains(API_NAME) => {
            Some(message.split_once("()").map(|(function, _)| function))
        }
        None if message == "not a function" => Some(None),
        _ => None,
    }
}

/// The name of a `.js` file in the library: its path from the root, with links
/// followed and `/` between the parts. `root` must be canonical.
fn library_name(root: &Path, path: &Path) -> Result<String, String> {
    let real = path.canonicalize().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "there is no such file".to_owned(),
        _ => e.to_string(),
    })?;
    let relative = real
        .strip_prefix(root)
        .map_err(|_| "it is outside the library".to_owned())?;
    if relative.extension().is_none_or(|e| e != "js") || !real.is_file() {
        return Err("it is not a .js file".to_owned());
    }
    relative
        .to_str()
        .map(str::to_owned)
        .ok_or_else(|| "its path is not valid UTF-8".to_owned())
}

/// The name of the file that `base` imports as `specifier`.
fn resolve(root: &Path, base: &str, specifier: &str) -> Result<String, String> {
    if !specifier.starts_with("./") && !specifier.starts_with("../") {
        return Err(
            "imports must be paths to .js files in the library, starting with ./ or ../".to_owned(),
        );
    }
    library_name(root, &imported_path(root, base, specifier))
}

fn imported_path(root: &Path, base: &str, specifier: &str) -> PathBuf {
    let directory = Path::new(base).parent().unwrap_or(Path::new(""));
    root.join(directory).join(specifier)
}

struct LibraryResolver {
    root: PathBuf,
    sources: Rc<RefCell<Sources>>,
    on_file: OnFile,
}

impl Resolver for LibraryResolver {
    fn resolve<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        (self.on_file)(imported_path(&self.root, base, name));
        resolve(&self.root, base, name).map_err(|reason| {
            let sources = self.sources.borrow();
            let line = sources
                .get(base)
                .and_then(|source| locate::import_line(source, name));
            throw_at(
                ctx,
                &format!("cannot import {name:?}: {reason}"),
                base,
                line,
            )
        })
    }
}

struct LibraryLoader {
    root: PathBuf,
    sources: Rc<RefCell<Sources>>,
}

impl Loader for LibraryLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js, Declared>> {
        let source = std::fs::read_to_string(self.root.join(name))
            .map_err(|e| throw_at(ctx, &format!("could not read {name}: {e}"), name, None))?;
        declare(ctx, name, source, &self.sources)
    }
}

/// Compiles a file, making sure that an error says which file it is in.
fn declare<'js>(
    ctx: &Ctx<'js>,
    name: &str,
    source: String,
    sources: &RefCell<Sources>,
) -> rquickjs::Result<Module<'js, Declared>> {
    sources.borrow_mut().insert(name.to_owned(), source.clone());
    Module::declare(ctx.clone(), name, source).map_err(|error| {
        if !error.is_exception() {
            return error;
        }
        let thrown = ctx.catch();
        let sources = sources.borrow();
        if let Some(exception) = thrown.as_object().cloned().and_then(Exception::from_object)
            && locate::innermost_frame(&exception.stack().unwrap_or_default(), &sources).is_none()
        {
            // The one such error is for exporting a name that is not declared.
            let message = exception.message().unwrap_or_default();
            let line = message
                .split('\'')
                .nth(1)
                .and_then(|export| locate::export_line(sources.get(name)?, export));
            if let Err(error) = exception
                .as_object()
                .set("stack", locate::stack(name, line))
            {
                return error;
            }
        }
        ctx.throw(thrown)
    })
}

/// Throws an error that carries its own location, for problems found while no
/// JavaScript is running.
fn throw_at(ctx: &Ctx<'_>, message: &str, file: &str, line: Option<u32>) -> rquickjs::Error {
    let thrown = Exception::from_message(ctx.clone(), message).and_then(|exception| {
        let stack = locate::stack(file, line);
        exception.as_object().set("stack", stack)?;
        Ok(exception.throw())
    });
    thrown.unwrap_or_else(|e| e)
}
