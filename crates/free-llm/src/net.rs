use std::collections::HashMap;
use std::error::Error as StdError;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;

use futures_util::StreamExt;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{HeaderName, HeaderValue};
use reqwest::redirect::Policy;
use url::{Host, Url};

use crate::ports::{BoxFuture, HttpError, HttpMethod, HttpRequest, HttpResponse, HttpTransport};

/// Returns `true` only for globally routable public IP addresses.
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => is_public_ipv6(v6),
    }
}

fn is_public_ipv4(v4: Ipv4Addr) -> bool {
    let [a, b, c, _] = v4.octets();
    let blocked = a == 0
        || a == 10
        || (a == 100 && (64..=127).contains(&b))
        || a == 127
        || (a == 169 && b == 254)
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 0 && (c == 0 || c == 2))
        || (a == 192 && b == 168)
        || (a == 198 && (18..=19).contains(&b))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
        || a >= 224;
    !blocked
}

fn is_public_ipv6(v6: Ipv6Addr) -> bool {
    if let Some(v4) = v6.to_ipv4_mapped() {
        return is_public_ipv4(v4);
    }
    let s = v6.segments();
    let blocked = v6.is_unspecified()
        || v6.is_loopback()
        || (s[0] == 0x0064 && s[1] == 0xff9b && s[2] == 0 && s[3] == 0 && s[4] == 0 && s[5] == 0)
        || (s[0] == 0x0064 && s[1] == 0xff9b && s[2] == 0x0001)
        || (s[0] & 0xfe00) == 0xfc00
        || (s[0] & 0xffc0) == 0xfe80
        || (s[0] & 0xff00) == 0xff00
        || (s[0] == 0x2001 && s[1] == 0x0db8);
    !blocked
}

#[derive(Debug)]
struct BlockedAddressError;

impl fmt::Display for BlockedAddressError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("blocked non-public destination address")
    }
}

impl StdError for BlockedAddressError {}

fn filter_public_addrs(
    addrs: impl IntoIterator<Item = SocketAddr>,
) -> Result<Addrs, Box<dyn StdError + Send + Sync>> {
    let public: Vec<SocketAddr> = addrs
        .into_iter()
        .filter(|addr| is_public_ip(addr.ip()))
        .collect();
    if public.is_empty() {
        return Err(Box::new(BlockedAddressError));
    }
    Ok(Box::new(public.into_iter()))
}

/// DNS resolver wrapper that enforces globally routable public IPs on every connect.
pub struct PublicOnlyDns<R> {
    inner: R,
}

impl<R: Resolve> PublicOnlyDns<R> {
    pub fn new(inner: R) -> Self {
        Self { inner }
    }
}

impl<R: Resolve> Resolve for PublicOnlyDns<R> {
    fn resolve(&self, name: Name) -> Resolving {
        let fut = self.inner.resolve(name);
        Box::pin(async move {
            let addrs = fut.await?;
            filter_public_addrs(addrs)
        })
    }
}

/// DNS resolver that filters resolved addresses to globally routable public IPs on every connect.
#[derive(Debug, Default, Clone, Copy)]
pub struct PublicIpOnlyResolver;

impl Resolve for PublicIpOnlyResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs = tokio::net::lookup_host((host.as_str(), 0)).await?;
            filter_public_addrs(addrs)
        })
    }
}

/// Checks whether a URL's literal IP host is public; domain hosts are validated by `PublicIpOnlyResolver`.
fn check_url_literal_ip(url: &Url) -> Result<(), HttpError> {
    match url.host() {
        Some(Host::Ipv4(v4)) if !is_public_ipv4(v4) => Err(HttpError::BlockedAddress),
        Some(Host::Ipv6(v6)) if !is_public_ipv6(v6) => Err(HttpError::BlockedAddress),
        Some(_) => Ok(()),
        None => Err(HttpError::InvalidUrl),
    }
}

fn error_contains_blocked(err: &(dyn StdError + 'static)) -> bool {
    let mut cur = Some(err);
    while let Some(e) = cur {
        if e.downcast_ref::<BlockedAddressError>().is_some() {
            return true;
        }
        cur = e.source();
    }
    false
}

/// Production HTTP transport backed by `reqwest::Client` with zero cookies, no redirects,
/// no proxy bypass, and connection-layer `PublicIpOnlyResolver`.
#[derive(Clone)]
pub struct ReqwestTransport {
    client: reqwest::Client,
    enforce_public_literal_ip: bool,
}

impl ReqwestTransport {
    pub fn new() -> Result<Self, HttpError> {
        Self::build(Arc::new(PublicIpOnlyResolver), true)
    }

    /// Builds a transport wrapping a custom resolver inside `PublicOnlyDns`,
    /// preserving `.no_proxy()`, no redirects, zero cookies, and public literal IP checks.
    pub fn with_public_resolver<R: Resolve + 'static>(resolver: R) -> Result<Self, HttpError> {
        Self::build(Arc::new(PublicOnlyDns::new(resolver)), true)
    }

    #[cfg(test)]
    pub(crate) fn with_resolver(resolver: Arc<dyn Resolve>) -> Result<Self, HttpError> {
        Self::build(resolver, false)
    }

    fn build(
        resolver: Arc<dyn Resolve>,
        enforce_public_literal_ip: bool,
    ) -> Result<Self, HttpError> {
        // Strictly no cookie_store / cookie_provider, no redirects, no env proxy bypass.
        let client = reqwest::Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .dns_resolver(resolver)
            .build()
            .map_err(|_| HttpError::Transport("failed to build http client"))?;
        Ok(Self {
            client,
            enforce_public_literal_ip,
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
                if error_contains_blocked(&err) {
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
            let mut headers = HashMap::new();
            for (name, value) in resp.headers() {
                if let Ok(text) = value.to_str() {
                    headers.insert(name.as_str().to_ascii_lowercase(), text.to_string());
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;
    use std::time::Duration;
    use wiremock::matchers::{header_exists, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn rejects_non_public_and_allows_public_ips() {
        let blocked = [
            "0.0.0.0",
            "0.1.2.3",
            "10.0.0.1",
            "100.64.0.1",
            "100.127.255.254",
            "127.0.0.1",
            "127.255.255.254",
            "169.254.1.1",
            "172.16.0.1",
            "172.31.255.254",
            "192.0.0.1",
            "192.0.2.1",
            "192.168.1.1",
            "198.18.0.1",
            "198.19.255.254",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.5",
            "::ffff:192.168.1.1",
            "::ffff:100.64.0.1",
            "64:ff9b::192.0.2.1",
            "64:ff9b:1::1",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "ff02::1",
            "2001:db8::1",
        ];
        for raw in blocked {
            let ip: IpAddr = raw.parse().expect("valid ip literal");
            assert!(!is_public_ip(ip), "expected {raw} to be rejected");
        }

        let allowed = [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "100.63.255.255",
            "100.128.0.1",
            "172.15.255.255",
            "172.32.0.1",
            "2606:2800:220:1:248:1893:25c8:1946",
            "::ffff:8.8.8.8",
        ];
        for raw in allowed {
            let ip: IpAddr = raw.parse().expect("valid ip literal");
            assert!(is_public_ip(ip), "expected {raw} to be allowed");
        }
    }

    struct LoopbackResolver(SocketAddr);

    impl Resolve for LoopbackResolver {
        fn resolve(&self, _name: Name) -> Resolving {
            let addr = self.0;
            Box::pin(async move {
                let iter: Addrs = Box::new(std::iter::once(addr));
                Ok(iter)
            })
        }
    }

    #[tokio::test]
    async fn production_transport_blocks_loopback_wiremock() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/ok"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .mount(&server)
            .await;

        let transport = ReqwestTransport::new().expect("build transport");
        let err = transport
            .execute(HttpRequest::get(
                format!("{}/ok", server.uri()),
                Duration::from_secs(5),
            ))
            .await
            .err()
            .expect("loopback must be blocked");
        assert!(matches!(err, HttpError::BlockedAddress));
    }

    #[tokio::test]
    async fn production_client_never_replays_set_cookie_or_follows_redirects() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/cookie"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("set-cookie", "sid=secret-token; Path=/")
                    .set_body_string("ok"),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/check"))
            .and(header_exists("cookie"))
            .respond_with(ResponseTemplate::new(500).set_body_string("cookie leaked"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/check"))
            .respond_with(ResponseTemplate::new(200).set_body_string("clean"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/redirect"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("location", format!("{}/check", server.uri())),
            )
            .mount(&server)
            .await;

        let transport =
            ReqwestTransport::with_resolver(Arc::new(LoopbackResolver(*server.address())))
                .expect("build loopback transport");
        let port = server.address().port();

        let r1 = transport
            .execute(HttpRequest::get(
                format!("http://test.invalid:{port}/cookie"),
                Duration::from_secs(5),
            ))
            .await
            .expect("cookie request");
        assert_eq!(r1.status, 200);

        let r2 = transport
            .execute(HttpRequest::get(
                format!("http://test.invalid:{port}/check"),
                Duration::from_secs(5),
            ))
            .await
            .expect("check request");
        assert_eq!(r2.status, 200);

        let r3 = transport
            .execute(HttpRequest::get(
                format!("http://test.invalid:{port}/redirect"),
                Duration::from_secs(5),
            ))
            .await
            .expect("redirect request");
        assert_eq!(r3.status, 302);
    }

    struct SequenceResolver {
        seq: std::sync::atomic::AtomicUsize,
        answers: Vec<Vec<SocketAddr>>,
    }

    impl Resolve for SequenceResolver {
        fn resolve(&self, _name: Name) -> Resolving {
            let idx = self.seq.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let addrs = self
                .answers
                .get(idx)
                .or_else(|| self.answers.last())
                .cloned()
                .unwrap_or_default();
            Box::pin(async move {
                let iter: Addrs = Box::new(addrs.into_iter());
                Ok(iter)
            })
        }
    }

    #[tokio::test]
    async fn public_only_dns_blocks_rebinding_per_connect() {
        let public_addr: SocketAddr = "93.184.216.34:443".parse().expect("valid addr");
        let loopback_addr: SocketAddr = "127.0.0.1:443".parse().expect("valid addr");
        let mapped_private: SocketAddr = "[::ffff:192.168.1.1]:443".parse().expect("valid addr");

        let resolver = PublicOnlyDns::new(SequenceResolver {
            seq: std::sync::atomic::AtomicUsize::new(0),
            answers: vec![vec![public_addr], vec![loopback_addr], vec![mapped_private]],
        });

        let n1: Name = "rebind.example".parse().expect("valid name");
        let first: Vec<SocketAddr> = resolver.resolve(n1).await.expect("public passes").collect();
        assert_eq!(first, vec![public_addr]);
        let n2: Name = "rebind.example".parse().expect("valid name");
        assert!(resolver.resolve(n2).await.is_err());
        let n3: Name = "rebind.example".parse().expect("valid name");
        assert!(resolver.resolve(n3).await.is_err());

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rebind"))
            .respond_with(ResponseTemplate::new(200).set_body_string("should not reach"))
            .mount(&server)
            .await;

        let transport = ReqwestTransport::with_public_resolver(LoopbackResolver(*server.address()))
            .expect("build filtered transport");
        let err = transport
            .execute(HttpRequest::get(
                format!("http://rebind.example:{}/rebind", server.address().port()),
                Duration::from_secs(5),
            ))
            .await
            .err()
            .expect("rebinding to loopback must be blocked");
        assert!(matches!(err, HttpError::BlockedAddress));
        assert!(server.received_requests().await.expect("reqs").is_empty());
    }
}
