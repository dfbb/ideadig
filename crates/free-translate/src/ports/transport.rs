use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use reqwest::header::{HeaderName, HeaderValue};
use reqwest::redirect::Policy;
use url::{Host, Url};

/// Boxed future helper for object-safe async seams.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Post,
}

#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub method: HttpMethod,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout: Duration,
}

impl HttpRequest {
    pub fn get(url: impl Into<String>, timeout: Duration) -> Self {
        Self {
            method: HttpMethod::Get,
            url: url.into(),
            headers: Vec::new(),
            body: None,
            timeout,
        }
    }

    pub fn post_json(url: impl Into<String>, body: Vec<u8>, timeout: Duration) -> Self {
        Self {
            method: HttpMethod::Post,
            url: url.into(),
            headers: vec![("content-type".to_string(), "application/json".to_string())],
            body: Some(body),
            timeout,
        }
    }

    pub fn post_form(url: impl Into<String>, form_body: String, timeout: Duration) -> Self {
        Self {
            method: HttpMethod::Post,
            url: url.into(),
            headers: vec![(
                "content-type".to_string(),
                "application/x-www-form-urlencoded;charset=UTF-8".to_string(),
            )],
            body: Some(form_body.into_bytes()),
            timeout,
        }
    }

    pub fn post_bytes(
        url: impl Into<String>,
        content_type: impl Into<String>,
        body: Vec<u8>,
        timeout: Duration,
    ) -> Self {
        Self {
            method: HttpMethod::Post,
            url: url.into(),
            headers: vec![("content-type".to_string(), content_type.into())],
            body: Some(body),
            timeout,
        }
    }

    pub fn post_multipart(
        url: impl Into<String>,
        fields: &[(&str, &str)],
        timeout: Duration,
    ) -> Self {
        let boundary = format!("----FreeTranslate{}", uuid::Uuid::new_v4().simple());
        let mut body = Vec::new();
        for (name, value) in fields {
            body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
            body.extend_from_slice(
                format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
            );
            body.extend_from_slice(value.as_bytes());
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        Self {
            method: HttpMethod::Post,
            url: url.into(),
            headers: vec![(
                "content-type".to_string(),
                format!("multipart/form-data; boundary={boundary}"),
            )],
            body: Some(body),
            timeout,
        }
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
}

/// Encodes key-value pairs as `application/x-www-form-urlencoded`.
pub fn encode_form_pairs(pairs: &[(&str, &str)]) -> String {
    let mut ser = form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        ser.append_pair(k, v);
    }
    ser.finish()
}

pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: BoxStream<'static, Result<Vec<u8>, HttpError>>,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn headers_all(&self, name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .collect()
    }

    pub fn set_cookies(&self) -> Vec<&str> {
        self.headers_all("set-cookie")
    }

    pub async fn collect_bytes(mut self) -> Result<Vec<u8>, HttpError> {
        let mut buf = Vec::new();
        while let Some(chunk) = self.body.next().await {
            buf.extend_from_slice(&chunk?);
        }
        Ok(buf)
    }

    pub async fn collect_bytes_limited(mut self, max_bytes: usize) -> Result<Vec<u8>, HttpError> {
        let mut buf = Vec::new();
        while let Some(chunk) = self.body.next().await {
            let bytes = chunk?;
            let remaining = max_bytes.saturating_sub(buf.len());
            if remaining == 0 {
                break;
            }
            let take = bytes.len().min(remaining);
            buf.extend_from_slice(&bytes[..take]);
            if take < bytes.len() {
                break;
            }
        }
        Ok(buf)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HttpError {
    #[error("blocked non-public destination address")]
    BlockedAddress,
    #[error("request timed out")]
    Timeout,
    #[error("invalid request url")]
    InvalidUrl,
    #[error("transport error: {0}")]
    Transport(&'static str),
}

pub trait HttpTransport: Send + Sync + 'static {
    fn execute<'a>(&'a self, req: HttpRequest) -> BoxFuture<'a, Result<HttpResponse, HttpError>>;
}

pub type SharedTransport = Arc<dyn HttpTransport>;

fn check_url_literal_ip(url: &Url) -> Result<(), HttpError> {
    match url.host() {
        Some(Host::Ipv4(v4)) if !free_llm::is_public_ip(std::net::IpAddr::V4(v4)) => {
            Err(HttpError::BlockedAddress)
        }
        Some(Host::Ipv6(v6)) if !free_llm::is_public_ip(std::net::IpAddr::V6(v6)) => {
            Err(HttpError::BlockedAddress)
        }
        Some(_) => Ok(()),
        None => Err(HttpError::InvalidUrl),
    }
}

fn error_is_blocked(err: &(dyn std::error::Error + 'static)) -> bool {
    let mut cur = Some(err);
    while let Some(e) = cur {
        if e.to_string()
            .contains("blocked non-public destination address")
        {
            return true;
        }
        cur = e.source();
    }
    false
}

/// Production HTTP transport backed by `reqwest::Client` with no persistent cookie jar
/// and `redirect::Policy::none()`.
#[derive(Clone)]
pub struct ReqwestTransport {
    client: reqwest::Client,
    enforce_public_literal_ip: bool,
}

impl ReqwestTransport {
    /// Public-engine client: mounts `PublicIpOnlyResolver`, disables env proxies,
    /// disables redirects, and uses no persistent cookie jar.
    pub fn public_only() -> Result<Self, HttpError> {
        let client = reqwest::Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .dns_resolver(Arc::new(free_llm::PublicIpOnlyResolver))
            .build()
            .map_err(|_| HttpError::Transport("failed to build public http client"))?;
        Ok(Self {
            client,
            enforce_public_literal_ip: true,
        })
    }

    /// Self-hosted DeepLX client: permits loopback/LAN destinations while still enforcing
    /// `redirect::Policy::none()` and no persistent cookie jar.
    pub fn self_hosted() -> Result<Self, HttpError> {
        let client = reqwest::Client::builder()
            .redirect(Policy::none())
            .build()
            .map_err(|_| HttpError::Transport("failed to build self-hosted http client"))?;
        Ok(Self {
            client,
            enforce_public_literal_ip: false,
        })
    }
}

impl HttpTransport for ReqwestTransport {
    fn execute<'a>(&'a self, req: HttpRequest) -> BoxFuture<'a, Result<HttpResponse, HttpError>> {
        let client = self.client.clone();
        let enforce_public = self.enforce_public_literal_ip;
        Box::pin(async move {
            let parsed = Url::parse(&req.url).map_err(|_| HttpError::InvalidUrl)?;
            if enforce_public {
                check_url_literal_ip(&parsed)?;
            }

            let method = match req.method {
                HttpMethod::Get => reqwest::Method::GET,
                HttpMethod::Post => reqwest::Method::POST,
            };
            let mut builder = client.request(method, parsed).timeout(req.timeout);
            for (name, value) in req.headers {
                let header_name = HeaderName::from_bytes(name.as_bytes())
                    .map_err(|_| HttpError::Transport("invalid header name"))?;
                let header_val = HeaderValue::from_str(&value)
                    .map_err(|_| HttpError::Transport("invalid header value"))?;
                builder = builder.header(header_name, header_val);
            }
            if let Some(body) = req.body {
                builder = builder.body(body);
            }

            let resp = builder.send().await.map_err(|err| {
                if error_is_blocked(&err) {
                    HttpError::BlockedAddress
                } else if err.is_timeout() {
                    HttpError::Timeout
                } else if err.is_connect() {
                    HttpError::Transport("connect failed")
                } else {
                    HttpError::Transport("request failed")
                }
            })?;

            let status = resp.status().as_u16();
            let mut headers = Vec::with_capacity(resp.headers().len());
            for (name, value) in resp.headers() {
                if let Ok(text) = value.to_str() {
                    headers.push((name.as_str().to_ascii_lowercase(), text.to_string()));
                }
            }
            let body = resp
                .bytes_stream()
                .map(|item| {
                    item.map(|b| b.to_vec())
                        .map_err(|_| HttpError::Transport("body stream failed"))
                })
                .boxed();

            Ok(HttpResponse {
                status,
                headers,
                body,
            })
        })
    }
}
