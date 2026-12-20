use crate::error::WebCliError;
use rquickjs::{Context, Runtime, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const MAX_EXPR_LEN: usize = 2000;
const EXPR_TIMEOUT_MS: u64 = 50;

static EPOCH: OnceLock<Instant> = OnceLock::new();

fn monotonic_nanos() -> u64 {
    let start = EPOCH.get_or_init(Instant::now);
    start.elapsed().as_nanos().min(u64::MAX as u128) as u64
}

const HARDEN_REALM_JS: &str = r#"
(function() {
  const lockCtor = (proto) => {
    if (!proto) return;
    try {
      Object.defineProperty(proto, 'constructor', {
        value: undefined,
        writable: false,
        configurable: false,
      });
    } catch (_) {}
  };
  lockCtor(Function.prototype);
  try { lockCtor(Object.getPrototypeOf(async function () {})); } catch (_) {}
  try { lockCtor(Object.getPrototypeOf(function* () {})); } catch (_) {}
  try { lockCtor(Object.getPrototypeOf(async function* () {})); } catch (_) {}
  try { delete globalThis.eval; } catch (_) {}
  try { delete globalThis.Function; } catch (_) {}
})();
"#;

struct DeadlineGuard {
    deadline_ns: Arc<AtomicU64>,
}

impl Drop for DeadlineGuard {
    fn drop(&mut self) {
        self.deadline_ns.store(0, Ordering::Release);
    }
}

/// Dedicated synchronous QuickJS runtime for pipeline `${{ }}` expression evaluation.
/// Each worker thread owns one `SyncExprSandbox` (never shared across threads).
pub struct SyncExprSandbox {
    rt: Runtime,
    shared_ctx: Context,
    deadline_ns: Arc<AtomicU64>,
}

impl SyncExprSandbox {
    pub fn new() -> Result<Self, WebCliError> {
        let rt = Runtime::new()
            .map_err(|e| WebCliError::Other(format!("failed to create expr sandbox runtime: {e}")))?;
        rt.set_memory_limit(16 * 1024 * 1024);
        rt.set_max_stack_size(512 * 1024);

        let deadline_ns = Arc::new(AtomicU64::new(0));
        let deadline_check = Arc::clone(&deadline_ns);
        rt.set_interrupt_handler(Some(Box::new(move || {
            let dl = deadline_check.load(Ordering::Acquire);
            dl != 0 && monotonic_nanos() >= dl
        })));

        let shared_ctx = Self::create_hardened_context(&rt)?;
        Ok(Self {
            rt,
            shared_ctx,
            deadline_ns,
        })
    }

    fn create_hardened_context(rt: &Runtime) -> Result<Context, WebCliError> {
        let ctx = Context::full(rt)
            .map_err(|e| WebCliError::Other(format!("failed to create expr sandbox context: {e}")))?;
        ctx.with(|ctx| -> rquickjs::Result<()> {
            let _: Value = ctx.eval(HARDEN_REALM_JS)?;
            Ok(())
        })
        .map_err(|e| WebCliError::Other(format!("failed to harden expr sandbox: {e}")))?;
        Ok(ctx)
    }

    /// Evaluates a single JS expression with JSON-encoded bindings (`{ args, item, data, root, index }`).
    /// Returns `Ok(Some(json_string))` for defined JSON-serializable values, or `Ok(None)` for
    /// `undefined`, JS runtime errors, syntax errors, or 50ms timeout interrupts (matching upstream `node:vm`).
    pub fn eval(
        &mut self,
        expr: &str,
        bindings_json: &str,
        fresh_realm: bool,
    ) -> Result<Option<String>, WebCliError> {
        if expr.len() > MAX_EXPR_LEN {
            return Ok(None);
        }

        let dl = monotonic_nanos()
            .saturating_add(Duration::from_millis(EXPR_TIMEOUT_MS).as_nanos() as u64);
        self.deadline_ns.store(dl, Ordering::Release);
        let _guard = DeadlineGuard {
            deadline_ns: Arc::clone(&self.deadline_ns),
        };

        let fresh_ctx_holder = if fresh_realm {
            Some(Self::create_hardened_context(&self.rt)?)
        } else {
            None
        };
        let target_ctx = fresh_ctx_holder.as_ref().unwrap_or(&self.shared_ctx);

        let wrapped_expr = format!("({expr})");
        let outcome = target_ctx.with(|ctx| -> Result<Option<String>, bool> {
            let globals = ctx.globals();
            if globals.set("__webcli_bindings_json", bindings_json).is_err() {
                return Err(true);
            }

            let bind_ok: rquickjs::Result<Value> = ctx.eval(
                r#"
                (() => {
                    const __b = JSON.parse(__webcli_bindings_json);
                    delete globalThis.__webcli_bindings_json;
                    globalThis.args = __b.args;
                    globalThis.item = __b.item;
                    globalThis.data = __b.data;
                    globalThis.root = __b.root;
                    globalThis.index = __b.index;
                })()
                "#,
            );
            if bind_ok.is_err() {
                return Err(true);
            }

            let eval_res: rquickjs::Result<Value> = ctx.eval(wrapped_expr.as_bytes());
            let result = match eval_res {
                Ok(val) => {
                    if val.is_undefined() {
                        Ok(None)
                    } else if globals.set("__webcli_eval_out", val).is_ok() {
                        let json_val: rquickjs::Result<Option<String>> = ctx.eval(
                            r#"
                            (() => {
                                const v = globalThis.__webcli_eval_out;
                                delete globalThis.__webcli_eval_out;
                                if (v === undefined) return undefined;
                                return JSON.stringify(v, (_k, x) => typeof x === 'bigint' ? x.toString() : x);
                            })()
                            "#,
                        );
                        match json_val {
                            Ok(opt) => Ok(opt),
                            Err(_) => Err(false),
                        }
                    } else {
                        Err(false)
                    }
                }
                Err(_) => Err(false),
            };

            // Clean up bindings on shared realm
            let _ = ctx.eval::<Value, _>(
                "globalThis.args = undefined; globalThis.item = undefined; globalThis.data = undefined; globalThis.root = undefined; globalThis.index = undefined; delete globalThis.__webcli_eval_out; delete globalThis.__webcli_bindings_json;",
            );

            result
        });

        // Clear deadline immediately before any possible context rebuild
        self.deadline_ns.store(0, Ordering::Release);

        match outcome {
            Ok(opt) => Ok(opt),
            Err(needs_reset) => {
                if !fresh_realm && (needs_reset || monotonic_nanos() >= dl) {
                    // Rebuild shared realm if interrupted or corrupted
                    if let Ok(rebuilt) = Self::create_hardened_context(&self.rt) {
                        self.shared_ctx = rebuilt;
                    }
                }
                Ok(None)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn evals_valid_expression_and_blocks_sandbox_escapes() {
        let mut sb = SyncExprSandbox::new().unwrap();
        let bindings = r#"{"args":{"q":"rust"},"item":{"score":21},"data":null,"root":null,"index":0}"#;

        let res = sb.eval("item.score * 2", bindings, false).unwrap();
        assert_eq!(res.as_deref(), Some("42"));

        // Global eval is deleted
        assert_eq!(sb.eval("eval('1+1')", bindings, false).unwrap(), None);
        // Constructor escape chain is locked
        assert_eq!(
            sb.eval("({}).constructor.constructor('return 1')()", bindings, false).unwrap(),
            None
        );
        assert_eq!(
            sb.eval("(() => {}).constructor('return 1')()", bindings, false).unwrap(),
            None
        );
        assert_eq!(
            sb.eval("(async () => {}).constructor('return 1')()", bindings, false).unwrap(),
            None
        );
        assert_eq!(
            sb.eval("(function*(){}).constructor('return 1')()", bindings, false).unwrap(),
            None
        );
    }

    #[test]
    fn aborts_infinite_loop_near_50ms_and_recovers() {
        let mut sb = SyncExprSandbox::new().unwrap();
        let bindings = r#"{"args":{},"item":{"x":7},"data":null,"root":null,"index":0}"#;

        let t0 = Instant::now();
        let res = sb
            .eval("(() => { while(true) {} })()", bindings, false)
            .unwrap();
        let elapsed = t0.elapsed();
        assert_eq!(res, None);
        assert!(
            elapsed < Duration::from_millis(500),
            "infinite loop took too long: {elapsed:?}"
        );

        // Subsequent valid eval works cleanly
        let ok = sb.eval("item.x + 5", bindings, false).unwrap();
        assert_eq!(ok.as_deref(), Some("12"));
    }
}
