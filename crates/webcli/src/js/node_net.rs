use crate::js::host_ops::InvocationContext;
use crate::js::node_fs::resolve_and_check_path;
use base64::engine::general_purpose::STANDARD as B64_STD;
use base64::Engine;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::multipart::{Form, Part};
use reqwest::redirect::Policy;
use reqwest::{Client, Method};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use std::time::Duration;

const DEFAULT_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MultipartField {
    pub name: String,
    pub value: Option<String>,
    pub bytes_base64: Option<String>,
    pub filename: Option<String>,
    pub content_type: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FetchRequestPayload {
    pub url: String,
    pub method: Option<String>,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    pub body_base64: Option<String>,
    pub multipart: Option<Vec<MultipartField>>,
    pub redirect: Option<String>,
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FetchResponsePayload {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redirected: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<Vec<(String, String)>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body_base64: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_name: Option<String>,
}

impl FetchResponsePayload {
    fn err(name: &str, msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            status: None,
            status_text: None,
            url: None,
            redirected: None,
            headers: None,
            body_base64: None,
            error: Some(msg.into()),
            error_name: Some(name.to_string()),
        }
    }
}

fn build_client(redirect_mode: &str) -> Result<Client, reqwest::Error> {
    let policy = match redirect_mode {
        "manual" => Policy::none(),
        "error" => Policy::custom(|attempt| attempt.error("redirect mode is 'error'")),
        _ => Policy::limited(20),
    };
    // reqwest reads HTTP_PROXY / HTTPS_PROXY / ALL_PROXY / NO_PROXY from host env automatically.
    Client::builder()
        .redirect(policy)
        .timeout(Duration::from_secs(120))
        .build()
}

pub async fn execute_fetch(req: FetchRequestPayload) -> FetchResponsePayload {
    let redirect_mode = req.redirect.as_deref().unwrap_or("follow");
    let client = match build_client(redirect_mode) {
        Ok(c) => c,
        Err(e) => return FetchResponsePayload::err("TypeError", format!("fetch client error: {e}")),
    };

    let method = match req.method.as_deref().unwrap_or("GET").parse::<Method>() {
        Ok(m) => m,
        Err(e) => return FetchResponsePayload::err("TypeError", format!("invalid HTTP method: {e}")),
    };

    let mut hdrs = HeaderMap::new();
    for (k, v) in &req.headers {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            hdrs.append(name, val);
        }
    }

    let mut builder = client.request(method, &req.url).headers(hdrs);
    if let Some(ms) = req.timeout_ms {
        builder = builder.timeout(Duration::from_millis(ms.max(1)));
    }

    if let Some(fields) = req.multipart {
        let mut form = Form::new();
        for f in fields {
            if let Some(b64) = f.bytes_base64 {
                let bytes = match B64_STD.decode(&b64) {
                    Ok(b) => b,
                    Err(e) => {
                        return FetchResponsePayload::err(
                            "TypeError",
                            format!("invalid multipart bytes: {e}"),
                        );
                    }
                };
                let mut part = Part::bytes(bytes);
                if let Some(fname) = f.filename {
                    part = part.file_name(fname);
                }
                if let Some(ct) = f.content_type {
                    if let Ok(p) = part.mime_str(&ct) {
                        part = p;
                    } else {
                        return FetchResponsePayload::err(
                            "TypeError",
                            format!("invalid multipart mime type: {ct}"),
                        );
                    }
                }
                form = form.part(f.name, part);
            } else {
                form = form.text(f.name, f.value.unwrap_or_default());
            }
        }
        builder = builder.multipart(form);
    } else if let Some(b64) = req.body_base64 {
        match B64_STD.decode(&b64) {
            Ok(bytes) => {
                builder = builder.body(bytes);
            }
            Err(e) => {
                return FetchResponsePayload::err("TypeError", format!("invalid body base64: {e}"));
            }
        }
    }

    let resp = match builder.send().await {
        Ok(r) => r,
        Err(e) => {
            if e.is_timeout() {
                return FetchResponsePayload::err("TimeoutError", format!("fetch timed out: {e}"));
            }
            return FetchResponsePayload::err("TypeError", format!("fetch failed: {e}"));
        }
    };

    let status = resp.status().as_u16();
    let status_text = resp
        .status()
        .canonical_reason()
        .unwrap_or("")
        .to_string();
    let final_url = resp.url().to_string();
    let redirected = final_url != req.url;

    let mut resp_headers = Vec::new();
    for (k, v) in resp.headers() {
        resp_headers.push((
            k.as_str().to_string(),
            String::from_utf8_lossy(v.as_bytes()).into_owned(),
        ));
    }

    let bytes = match resp.bytes().await {
        Ok(b) => b,
        Err(e) => {
            return FetchResponsePayload::err("TypeError", format!("failed reading response body: {e}"));
        }
    };

    FetchResponsePayload {
        ok: true,
        status: Some(status),
        status_text: Some(status_text),
        url: Some(final_url),
        redirected: Some(redirected),
        headers: Some(resp_headers),
        body_base64: Some(B64_STD.encode(&bytes)),
        error: None,
        error_name: None,
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpsGetRequest {
    pub url: String,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    pub timeout_ms: Option<u64>,
}

/// Executes a single HTTP/HTTPS GET with `redirect::Policy::none()` for `node:https`.
pub async fn execute_https_get(req: HttpsGetRequest) -> FetchResponsePayload {
    execute_fetch(FetchRequestPayload {
        url: req.url,
        method: Some("GET".to_string()),
        headers: req.headers,
        body_base64: None,
        multipart: None,
        redirect: Some("manual".to_string()),
        timeout_ms: req.timeout_ms,
    })
    .await
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpDownloadRequest {
    pub url: String,
    pub dest_path: String,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    pub cookie: Option<String>,
    pub timeout_ms: Option<u64>,
    pub max_redirects: Option<usize>,
    pub include_content_type: Option<bool>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpDownloadResult {
    pub success: bool,
    pub size: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub final_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redirect_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redirect_location: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_denied: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub denied_path: Option<String>,
}

impl HttpDownloadResult {
    fn fail(error: impl Into<String>) -> Self {
        Self {
            success: false,
            size: 0,
            final_url: None,
            content_type: None,
            redirect_status: None,
            redirect_location: None,
            error: Some(error.into()),
            disk_denied: None,
            denied_path: None,
        }
    }
}

/// Executes a single-hop HTTP GET download (`Policy::none()`). Redirects are returned
/// to the JS caller via `redirect_status`/`redirect_location` so every hop re-checks
/// `allowHttpUrl`, `cookieHeaderForUrl`, and cross-origin header/cookie stripping.
pub async fn execute_http_download(
    ctx: &InvocationContext,
    req: HttpDownloadRequest,
) -> HttpDownloadResult {
    let resolved_dest = match resolve_and_check_path(ctx, &req.dest_path, true) {
        Ok(p) => p,
        Err(crate::error::WebCliError::DiskAccessDenied { path, op }) => {
            return HttpDownloadResult {
                success: false,
                size: 0,
                final_url: None,
                content_type: None,
                redirect_status: None,
                redirect_location: None,
                error: Some(format!("Disk access denied for {op} on '{path}'")),
                disk_denied: Some(true),
                denied_path: Some(path),
            };
        }
        Err(e) => return HttpDownloadResult::fail(e.to_string()),
    };

    let client = match build_client("manual") {
        Ok(c) => c,
        Err(e) => return HttpDownloadResult::fail(format!("HTTP client init failed: {e}")),
    };

    let timeout = Duration::from_millis(req.timeout_ms.unwrap_or(30_000).max(1));
    let mut hdrs = HeaderMap::new();
    let mut has_ua = false;
    for (k, v) in &req.headers {
        if k.eq_ignore_ascii_case("user-agent") {
            has_ua = true;
        }
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            hdrs.append(name, val);
        }
    }
    if !has_ua {
        hdrs.insert("user-agent", HeaderValue::from_static(DEFAULT_UA));
    }
    if let Some(ref c) = req.cookie {
        if let Ok(val) = HeaderValue::from_str(c) {
            hdrs.insert("cookie", val);
        }
    }

    let resp = match client
        .get(&req.url)
        .headers(hdrs)
        .timeout(timeout)
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return HttpDownloadResult::fail(e.to_string()),
    };

    let status = resp.status().as_u16();
    if (300..400).contains(&status) {
        if let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok()) {
            return HttpDownloadResult {
                success: false,
                size: 0,
                final_url: None,
                content_type: None,
                redirect_status: Some(status),
                redirect_location: Some(loc.to_string()),
                error: None,
                disk_denied: None,
                denied_path: None,
            };
        }
    }

    if status != 200 {
        return HttpDownloadResult::fail(format!("HTTP {status}"));
    }

    let content_type = if req.include_content_type.unwrap_or(false) {
        resp.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(';').next())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
    } else {
        None
    };

    let bytes = match resp.bytes().await {
        Ok(b) => b,
        Err(e) => return HttpDownloadResult::fail(e.to_string()),
    };

    if let Some(parent) = resolved_dest.parent() {
        if let Err(e) = fs::create_dir_all(parent) {
            return HttpDownloadResult::fail(format!("mkdir failed: {e}"));
        }
    }

    let tmp_name = format!(".webcli-download-{}.tmp", uuid::Uuid::new_v4());
    let tmp_path = resolved_dest
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(tmp_name);
    if let Err(e) = fs::write(&tmp_path, &bytes) {
        let _ = fs::remove_file(&tmp_path);
        return HttpDownloadResult::fail(format!("write failed: {e}"));
    }
    if let Err(e) = fs::rename(&tmp_path, &resolved_dest) {
        let _ = fs::remove_file(&tmp_path);
        return HttpDownloadResult::fail(format!("rename failed: {e}"));
    }

    HttpDownloadResult {
        success: true,
        size: bytes.len(),
        final_url: if req.include_content_type.unwrap_or(false) {
            Some(req.url)
        } else {
            None
        },
        content_type,
        redirect_status: None,
        redirect_location: None,
        error: None,
        disk_denied: None,
        denied_path: None,
    }
}
