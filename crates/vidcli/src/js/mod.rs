//! Embedded QuickJS runner for `rdlp` (in-process YouTube EJS challenge execution).

use rdlp::client::JsRunnerHandle;
use rdlp::error::Error as RdlpError;
use rdlp::js::{JsFuture, JsRunner};
use rquickjs::function::Rest;
use rquickjs::{Coerced, Context, Ctx, Exception, FromJs, Function, Object, Runtime, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const THREAD_STACK_SIZE: usize = 16 * 1024 * 1024;
const JS_MAX_STACK_SIZE: usize = 8 * 1024 * 1024;
const MAX_OUTPUT_CAP: usize = 16 * 1024 * 1024;

pub struct QuickJsRunner {
    timeout: Duration,
    memory_limit: usize,
    last_error: Mutex<Option<String>>,
}

impl QuickJsRunner {
    pub fn new(timeout: Duration, memory_limit: usize) -> Self {
        Self {
            timeout,
            memory_limit,
            last_error: Mutex::new(None),
        }
    }

    pub fn take_last_error(&self) -> Option<String> {
        self.last_error.lock().ok().and_then(|mut g| g.take())
    }

    pub fn into_handle(self: Arc<Self>) -> JsRunnerHandle {
        JsRunnerHandle(self)
    }

    fn set_last_error(&self, err: Option<String>) {
        if let Ok(mut guard) = self.last_error.lock() {
            *guard = err;
        }
    }
}

impl JsRunner for QuickJsRunner {
    fn run<'a>(&'a self, code: &'a str) -> JsFuture<'a> {
        let script = code.to_owned();
        let timeout = self.timeout;
        let memory_limit = self.memory_limit;

        Box::pin(async move {
            self.set_last_error(None);

            let (tx, rx) = tokio::sync::oneshot::channel();
            let spawn_res = std::thread::Builder::new()
                .name("vidcli-qjs".into())
                .stack_size(THREAD_STACK_SIZE)
                .spawn(move || {
                    let result = eval_in_quickjs(&script, timeout, memory_limit);
                    let _ = tx.send(result);
                });

            if let Err(err) = spawn_res {
                let msg = format!("failed to spawn QuickJS thread: {err}");
                self.set_last_error(Some(msg.clone()));
                return Err(RdlpError::Other(msg));
            }

            let result = match rx.await {
                Ok(res) => res,
                Err(_) => Err("QuickJS worker thread terminated unexpectedly".to_string()),
            };

            match result {
                Ok(stdout) => Ok(stdout),
                Err(msg) => {
                    self.set_last_error(Some(msg.clone()));
                    Err(RdlpError::Other(msg))
                }
            }
        })
    }
}

fn eval_in_quickjs(code: &str, timeout: Duration, memory_limit: usize) -> Result<String, String> {
    let rt = Runtime::new().map_err(|e| format!("failed to create QuickJS runtime: {e}"))?;
    rt.set_max_stack_size(JS_MAX_STACK_SIZE);
    rt.set_memory_limit(memory_limit);

    let deadline = Instant::now() + timeout;
    let max_output_bytes = memory_limit.min(MAX_OUTPUT_CAP);
    let output_overflow = Arc::new(AtomicBool::new(false));
    let overflow_irq = Arc::clone(&output_overflow);
    rt.set_interrupt_handler(Some(Box::new(move || {
        Instant::now() > deadline || overflow_irq.load(Ordering::Relaxed)
    })));

    let ctx = Context::full(&rt).map_err(|e| format!("failed to create QuickJS context: {e}"))?;
    let output = Arc::new(Mutex::new(String::new()));

    let eval_res: Result<(), String> = ctx.with(|ctx| {
        install_console(
            &ctx,
            Arc::clone(&output),
            Arc::clone(&output_overflow),
            max_output_bytes,
        )
        .map_err(|e| format_js_error(&ctx, e))?;
        ctx.eval::<(), _>(code)
            .map_err(|e| format_js_error(&ctx, e))
    });

    if output_overflow.load(Ordering::Relaxed) {
        return Err(format!(
            "QuickJS console output exceeded {max_output_bytes} bytes limit"
        ));
    }
    eval_res?;

    let stdout = output
        .lock()
        .map_err(|_| "QuickJS console buffer poisoned".to_string())?
        .clone();
    Ok(stdout)
}

fn install_console<'js>(
    ctx: &Ctx<'js>,
    output: Arc<Mutex<String>>,
    overflow: Arc<AtomicBool>,
    max_output_bytes: usize,
) -> rquickjs::Result<()> {
    let console = Object::new(ctx.clone())?;

    let log_fn = Function::new(ctx.clone(), move |ctx: Ctx<'js>, args: Rest<Value<'js>>| {
        if overflow.load(Ordering::Relaxed) {
            return;
        }
        let mut line = String::new();
        for (i, val) in args.0.into_iter().enumerate() {
            if i > 0 {
                line.push(' ');
            }
            match Coerced::<String>::from_js(&ctx, val) {
                Ok(coerced) => line.push_str(&coerced.0),
                Err(_) => {
                    let _ = ctx.catch();
                    line.push_str("<unprintable>");
                }
            }
        }
        line.push('\n');
        if let Ok(mut buf) = output.lock() {
            if buf.len().saturating_add(line.len()) > max_output_bytes {
                overflow.store(true, Ordering::Relaxed);
                return;
            }
            buf.push_str(&line);
        }
    })?;

    let noop = Function::new(ctx.clone(), |_: Rest<Value<'_>>| {})?;
    console.set("log", log_fn)?;
    console.set("warn", noop.clone())?;
    console.set("error", noop)?;
    ctx.globals().set("console", console)?;
    Ok(())
}

fn format_js_error(ctx: &Ctx<'_>, err: rquickjs::Error) -> String {
    if matches!(err, rquickjs::Error::Exception) {
        let exc = ctx.catch();
        if let Some(ex) = exc
            .as_object()
            .and_then(|obj| Exception::from_object(obj.clone()))
        {
            return match ex.message() {
                Some(msg) if !msg.is_empty() => format!("QuickJS exception: {msg}"),
                _ => format!("QuickJS exception: {ex}"),
            };
        }
        if let Ok(coerced) = Coerced::<String>::from_js(ctx, exc) {
            return format!("QuickJS exception: {}", coerced.0);
        }
        let _ = ctx.catch();
        return "QuickJS exception".to_string();
    }
    format!("QuickJS error: {err}")
}

#[cfg(test)]
mod tests;
