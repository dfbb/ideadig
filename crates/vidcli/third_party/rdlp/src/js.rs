//! Run JavaScript with an external runtime (deno / node / bun).

use crate::client::Client;
use crate::error::{Error, Result};
use std::future::Future;
use std::pin::Pin;
use std::process::Stdio;
use tokio::io::AsyncWriteExt;

pub type JsFuture<'a> = Pin<Box<dyn Future<Output = Result<String>> + Send + 'a>>;

pub trait JsRunner: Send + Sync {
    fn run<'a>(&'a self, code: &'a str) -> JsFuture<'a>;
}

/// Run `code` (read from stdin) and return its stdout.
pub async fn run(client: &Client, code: &str) -> Result<String> {
    if let Some(runner) = &client.options().js_runner {
        return runner.0.run(code).await;
    }
    let rt = client.js_runtime().ok_or_else(|| Error::Other("no JavaScript runtime found (install deno, node or bun)".into()))?;
    let name = rt.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
    let mut cmd = tokio::process::Command::new(&rt);
    match name.as_str() {
        "deno" => {
            cmd.args(["run", "--ext=js", "--no-code-cache", "--no-prompt", "--no-remote", "--no-lock", "--node-modules-dir=none", "--no-config", "-"]);
        }
        "bun" => {
            cmd.args(["--no-install", "-"]);
        }
        _ => {
            cmd.args(["--input-type=commonjs", "-"]);
        }
    }
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let mut child = cmd.spawn()?;
    let mut stdin = child.stdin.take().expect("stdin");
    let code = code.to_string();
    let writer = tokio::spawn(async move {
        let _ = stdin.write_all(code.as_bytes()).await;
        let _ = stdin.shutdown().await;
    });
    let out = child.wait_with_output().await?;
    let _ = writer.await;
    if !out.status.success() {
        return Err(Error::Other(format!("{name} failed: {}", String::from_utf8_lossy(&out.stderr).trim())));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}
