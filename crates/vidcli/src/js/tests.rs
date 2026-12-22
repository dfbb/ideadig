use super::QuickJsRunner;
use rdlp::js::JsRunner;
use rdlp::{Client, Options};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const EJS_SHIM: &str = r#"
function require(name) {
  const result = (lib?.lib ?? lib)[name];
  if (!result) { throw `Missing library: ${name}`; }
  return result;
}
if (typeof structuredClone !== "function") {
  function structuredClone(x) { return JSON.parse(JSON.stringify(x)); }
}
"#;

fn test_client_with_runner(runner: Arc<QuickJsRunner>) -> Client {
    let opts = Options {
        js_runner: Some(runner.into_handle()),
        js_runtime: Some(PathBuf::from("/nonexistent/deno")),
        ytdlp_fallback: false,
        quiet: true,
        ..Default::default()
    };
    Client::new(opts).expect("rdlp client")
}

#[tokio::test]
async fn test_quickjs_runner_executes_via_rdlp_without_external_runtime() {
    let runner = Arc::new(QuickJsRunner::new(
        Duration::from_secs(10),
        128 * 1024 * 1024,
    ));
    let client = test_client_with_runner(runner);

    let out = rdlp::js::run(&client, "console.log(JSON.stringify({ok: 1 + 2}))")
        .await
        .expect("embedded QuickJS execution should succeed without external runtime");

    assert_eq!(out.trim(), r#"{"ok":3}"#);
}

#[tokio::test]
async fn test_quickjs_runner_solves_ejs_bundle() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let ejs_dir = manifest_dir.join("third_party/rdlp/src/extractor/youtube");
    let lib = std::fs::read_to_string(ejs_dir.join("ejs_lib.min.js")).expect("read ejs_lib.min.js");
    let core = std::fs::read_to_string(ejs_dir.join("ejs_core.js")).expect("read ejs_core.js");

    let runner = Arc::new(QuickJsRunner::new(
        Duration::from_secs(20),
        128 * 1024 * 1024,
    ));
    let client = test_client_with_runner(runner);

    let input1 = json!({
        "type": "player",
        "player": "(function(){}).call(this);",
        "requests": [],
        "output_preprocessed": true,
    });
    let script1 = format!(
        "{lib}\n{EJS_SHIM}\n{core}\nconsole.log(JSON.stringify(jsc.default({input1})));\n"
    );
    let out1 = rdlp::js::run(&client, &script1)
        .await
        .expect("first EJS invocation should succeed");
    let line1 = out1
        .lines()
        .rev()
        .find(|l| l.starts_with('{'))
        .expect("JSON line in first EJS output");
    let v1: Value = serde_json::from_str(line1).expect("valid JSON in first EJS output");
    assert_eq!(v1["type"], "result", "unexpected EJS response: {v1}");
    let preprocessed = v1["preprocessed_player"]
        .as_str()
        .expect("preprocessed_player should be present");
    assert!(!preprocessed.is_empty());

    let input2 = json!({
        "type": "preprocessed",
        "preprocessed_player": preprocessed,
        "requests": [],
    });
    let script2 = format!(
        "{lib}\n{EJS_SHIM}\n{core}\nconsole.log(JSON.stringify(jsc.default({input2})));\n"
    );
    let out2 = rdlp::js::run(&client, &script2)
        .await
        .expect("second EJS invocation with preprocessed player should succeed");
    let line2 = out2
        .lines()
        .rev()
        .find(|l| l.starts_with('{'))
        .expect("JSON line in second EJS output");
    let v2: Value = serde_json::from_str(line2).expect("valid JSON in second EJS output");
    assert_eq!(v2["type"], "result", "unexpected second EJS response: {v2}");
}

#[tokio::test]
async fn test_quickjs_runner_interrupts_infinite_loop() {
    let runner = Arc::new(QuickJsRunner::new(
        Duration::from_millis(200),
        64 * 1024 * 1024,
    ));
    let start = Instant::now();
    let res = runner.run("while (true) {}").await;
    let elapsed = start.elapsed();

    assert!(res.is_err(), "infinite loop must return Err");
    assert!(
        elapsed < Duration::from_secs(2),
        "infinite loop took too long to interrupt: {elapsed:?}"
    );
    assert!(
        runner.take_last_error().is_some(),
        "take_last_error() should contain the failure details"
    );
    assert!(
        runner.take_last_error().is_none(),
        "take_last_error() should clear stored error after taking"
    );
}

#[tokio::test]
async fn test_quickjs_runner_caps_console_output() {
    let runner = Arc::new(QuickJsRunner::new(Duration::from_secs(5), 2 * 1024 * 1024));
    let res = runner
        .run("const chunk = 'x'.repeat(4096); for (let i = 0; i < 600; i++) console.log(chunk);")
        .await;
    assert!(res.is_err(), "oversized console.log output must fail");
    let err = runner.take_last_error().expect("error recorded");
    assert!(
        err.contains("exceeded"),
        "expected output cap error, got: {err}"
    );
}
