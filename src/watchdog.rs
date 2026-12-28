//! Direct HTTP watchdog v2.1. Only the continuous collector owns this task.
use crate::config::Result;
use http_body_util::Full;
use hyper::{
    Method, Request, Response, StatusCode, body::Bytes, header, server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use ipnet::IpNet;
use serde::Deserialize;
use std::{
    collections::HashMap,
    convert::Infallible,
    env, fs,
    net::IpAddr,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    net::TcpListener,
    task::{JoinHandle, JoinSet},
    time::timeout,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    bind_ip: IpAddr,
    port: u16,
    allowed_cidrs: Vec<String>,
    #[serde(default, deserialize_with = "read_hostname")]
    hostname: Option<String>,
    #[serde(default = "default_warning")]
    warning_after: u16,
    #[serde(default = "default_auth")]
    auth_unhealthy_after: u16,
}

fn read_hostname<'de, D: serde::Deserializer<'de>>(
    value: D,
) -> std::result::Result<Option<String>, D::Error> {
    String::deserialize(value).map(Some)
}

fn default_warning() -> u16 {
    3
}
fn default_auth() -> u16 {
    2
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Outcome {
    Ok,
    Poll,
    Database,
    Auth,
}

#[derive(Default)]
struct Streak {
    failures: u16,
    denied: u16,
    issue: Option<Outcome>,
}

struct Health {
    warning_after: u16,
    auth_after: u16,
    streams: HashMap<String, Streak>,
}

impl Health {
    // Only collector results advance a streak. Probes only read the snapshot.
    fn record(&mut self, key: &str, outcome: Outcome) -> bool {
        if outcome == Outcome::Ok {
            self.streams.remove(key);
            return false;
        }
        let s = self.streams.entry(key.into()).or_default();
        s.failures = (s.failures + 1).min(self.warning_after);
        if outcome == Outcome::Auth {
            s.denied = (s.denied + 1).min(self.auth_after);
            s.issue = Some(Outcome::Auth);
        } else if s.denied < self.auth_after {
            s.denied = 0;
            if s.failures >= self.warning_after {
                s.issue = Some(outcome);
            }
        }
        s.denied >= self.auth_after
    }

    fn snapshot(&self) -> (StatusCode, Bytes) {
        if self.streams.values().any(|s| s.denied >= self.auth_after) {
            return (StatusCode::SERVICE_UNAVAILABLE, Bytes::new());
        }
        let message = match self.streams.values().filter_map(|s| s.issue).max() {
            Some(Outcome::Auth) => "Service authentication failed or access was denied",
            Some(Outcome::Poll) => "Repeated polling failures",
            Some(Outcome::Database) => "Repeated database failures",
            _ => return (StatusCode::OK, Bytes::new()),
        };
        (
            StatusCode::OK,
            Bytes::from(serde_json::json!({"status":"warning","message":message}).to_string()),
        )
    }
}

struct Endpoint {
    health: Mutex<Health>,
    authority: String,
    allowed: Vec<IpNet>,
}

fn parse(data: &[u8]) -> Result<(Config, Endpoint)> {
    let c: Config = serde_json::from_slice(data).map_err(|_| "Invalid watchdog JSON or fields")?;
    if c.port < 1024
        || c.bind_ip.is_unspecified()
        || c.bind_ip.is_multicast()
        || c.bind_ip.to_canonical() != c.bind_ip
    {
        return Err("Invalid watchdog bind_ip or high port");
    }
    if !(2..=1000).contains(&c.warning_after) || !(2..=1000).contains(&c.auth_unhealthy_after) {
        return Err("Watchdog thresholds must be integers from 2 to 1000");
    }
    let host = if let Some(hostname) = &c.hostname {
        if hostname.len() > 253
            || hostname.parse::<IpAddr>().is_ok()
            || hostname.split('.').any(|s| {
                s.is_empty()
                    || s.len() > 63
                    || s.starts_with('-')
                    || s.ends_with('-')
                    || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        {
            return Err("Invalid watchdog hostname");
        }
        hostname.clone()
    } else {
        match c.bind_ip {
            IpAddr::V4(v) => v.to_string(),
            IpAddr::V6(v) => format!("[{v}]"),
        }
    };
    let mut allowed = Vec::new();
    for text in &c.allowed_cidrs {
        let n: IpNet = text.parse().map_err(|_| "Invalid watchdog CIDR")?;
        if n.prefix_len() == 0
            || n.network() != n.addr()
            || n.addr().is_ipv4() != c.bind_ip.is_ipv4()
            || n.addr().to_canonical() != n.addr()
        {
            return Err("Invalid watchdog CIDR");
        }
        allowed.push(n)
    }
    if allowed.is_empty() {
        return Err("Missing watchdog allowed_cidrs");
    }
    let authority = format!("{host}:{}", c.port);
    let health = Mutex::new(Health {
        warning_after: c.warning_after,
        auth_after: c.auth_unhealthy_after,
        streams: HashMap::new(),
    });
    Ok((
        c,
        Endpoint {
            authority,
            allowed,
            health,
        },
    ))
}

fn response<B>(req: &Request<B>, endpoint: &Endpoint, allowed: bool) -> Response<Full<Bytes>> {
    let h = req.headers();
    let mut r = Response::builder().header(header::CACHE_CONTROL, "no-store");
    let mut body = Bytes::new();
    let status = if !allowed {
        StatusCode::FORBIDDEN
    } else if h.get_all(header::HOST).iter().count() != 1
        || !h[header::HOST]
            .as_bytes()
            .eq_ignore_ascii_case(endpoint.authority.as_bytes())
    {
        StatusCode::MISDIRECTED_REQUEST
    } else if req.uri().path() != "/healthz" {
        StatusCode::NOT_FOUND
    } else if req.method() != Method::GET {
        r = r.header(header::ALLOW, "GET");
        StatusCode::METHOD_NOT_ALLOWED
    } else if req.uri().query().is_some()
        || req.uri().authority().is_some()
        || h.contains_key(header::TRANSFER_ENCODING)
        || h.get(header::CONTENT_LENGTH).is_some_and(|v| v != "0")
    {
        StatusCode::BAD_REQUEST
    } else {
        let (status, payload) = endpoint
            .health
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot();
        body = payload;
        if !body.is_empty() {
            r = r.header(header::CONTENT_TYPE, "application/json");
        }
        status
    };
    r.status(status)
        .header(header::CONTENT_LENGTH, body.len())
        .body(Full::new(body))
        .unwrap()
}

pub struct Watchdog {
    task: JoinHandle<()>,
    endpoint: Arc<Endpoint>,
}

impl Watchdog {
    fn spawn(listener: TcpListener, endpoint: Endpoint) -> Self {
        let endpoint = Arc::new(endpoint);
        Self {
            task: tokio::spawn(serve(listener, endpoint.clone())),
            endpoint,
        }
    }
    pub fn record(&self, key: &str, outcome: Outcome) -> bool {
        self.endpoint
            .health
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record(key, outcome)
    }
}
impl Drop for Watchdog {
    fn drop(&mut self) {
        self.task.abort()
    }
}

async fn serve(listener: TcpListener, endpoint: Arc<Endpoint>) {
    let mut tasks = JoinSet::new();
    loop {
        while tasks.try_join_next().is_some() {}
        if tasks.len() >= 64 {
            tasks.join_next().await;
        }
        let Ok((stream, peer)) = listener.accept().await else {
            eprintln!("Watchdog accept failed");
            tokio::time::sleep(Duration::from_secs(1)).await;
            continue;
        };
        let endpoint = endpoint.clone();
        let allowed = endpoint.allowed.iter().any(|n| n.contains(&peer.ip()));
        tasks.spawn(async move {
            let service = service_fn(move |req| {
                std::future::ready(Ok::<_, Infallible>(response(&req, &endpoint, allowed)))
            });
            let connection = http1::Builder::new()
                .keep_alive(false)
                .max_buf_size(16384)
                .serve_connection(TokioIo::new(stream), service);
            let _ = timeout(Duration::from_secs(5), connection).await;
        });
    }
}

pub async fn start() -> Result<Option<Watchdog>> {
    let Some(path) = env::var_os("WATCHDOG_CONFIG") else {
        return Ok(None);
    };
    let path = PathBuf::from(path);
    let m = fs::symlink_metadata(&path).map_err(|_| "Cannot read watchdog config")?;
    if !path.is_absolute()
        || !m.is_file()
        || m.len() > 65536
        || !matches!(m.permissions().mode() & 0o777, 0o640 | 0o600)
    {
        return Err("Watchdog requires an absolute 0640 or 0600 regular file up to 64 KiB");
    }
    let (c, endpoint) = parse(&fs::read(path).map_err(|_| "Cannot read watchdog config")?)?;
    let listener = TcpListener::bind((c.bind_ip, c.port))
        .await
        .map_err(|_| "Watchdog bind failed")?;
    Ok(Some(Watchdog::spawn(listener, endpoint)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn direct_http_contract() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let config = serde_json::json!({"bind_ip":addr.ip(),"port":addr.port(),"allowed_cidrs":["127.0.0.1/32"]});
        let (_, endpoint) = parse(config.to_string().as_bytes()).unwrap();
        let mut named = config.clone();
        named["hostname"] = serde_json::json!("probe.invalid");
        let (_, dns) = parse(named.to_string().as_bytes()).unwrap();
        assert_eq!(dns.authority, format!("probe.invalid:{}", addr.port()));
        let host = addr.to_string();
        assert_eq!(endpoint.authority, host);
        let server = Watchdog::spawn(listener, endpoint);
        for (method, path, authority, body, code) in [
            ("GET", "/healthz", host.as_str(), "", 200),
            ("GET", "/healthz/", &host, "", 404),
            ("GET", "/healthz?x", &host, "", 400),
            ("GET", "/healthz", &host, "x", 400),
            ("GET", "/healthz", "other.invalid", "", 421),
            ("HEAD", "/healthz", &host, "", 405),
            ("POST", "/healthz", &host, "", 405),
        ] {
            let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
            let request = format!(
                "{method} {path} HTTP/1.1\r\nHost: {authority}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            client.write_all(request.as_bytes()).await.unwrap();
            let mut reply = String::new();
            timeout(Duration::from_secs(2), client.read_to_string(&mut reply))
                .await
                .unwrap()
                .unwrap();
            assert!(reply.starts_with(&format!("HTTP/1.1 {code} ")), "{reply}");
            assert!(
                reply
                    .to_lowercase()
                    .contains("\r\ncache-control: no-store\r\n")
            );
            assert_eq!(reply.split_once("\r\n\r\n").unwrap().1, "");
        }
        let req = Request::builder()
            .uri("/healthz")
            .header(header::HOST, &host)
            .body(())
            .unwrap();
        assert_eq!(response(&req, &server.endpoint, false).status(), 403);
        use http_body_util::BodyExt;
        let probe = || response(&req, &server.endpoint, true);
        for _ in 0..2 {
            server.record("private", Outcome::Poll);
        }
        assert_eq!(probe().headers()[header::CONTENT_LENGTH], "0");
        server.record("private", Outcome::Poll);
        server.record("other", Outcome::Ok);
        let reply = probe();
        assert_eq!(reply.status(), 200);
        assert_eq!(reply.headers()[header::CONTENT_TYPE], "application/json");
        let data: serde_json::Value =
            serde_json::from_slice(&reply.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(data["status"], "warning");
        assert!(!data.to_string().contains("private"));
        server.record("private", Outcome::Ok);
        assert_eq!(probe().headers()[header::CONTENT_LENGTH], "0");
        assert!(!server.record("hub", Outcome::Auth));
        for _ in 0..2 {
            assert_eq!(probe().status(), 200);
            assert_ne!(probe().headers()[header::CONTENT_LENGTH], "0");
        }
        assert!(server.record("hub", Outcome::Auth));
        assert_eq!(probe().status(), 503);
        assert_eq!(probe().headers()[header::CONTENT_LENGTH], "0");
        server.record("hub", Outcome::Ok);
        assert_eq!(probe().status(), 200);
        for (key, value) in [
            ("warning_after", serde_json::json!(1)),
            ("auth_unhealthy_after", serde_json::json!(1001)),
            ("port", serde_json::json!(0)),
            ("hostname", serde_json::json!("bad/path")),
            ("bind_ip", serde_json::json!("0.0.0.0")),
            ("allowed_cidrs", serde_json::json!([])),
            ("allowed_cidrs", serde_json::json!(["0.0.0.0/0"])),
            ("unknown", serde_json::json!(true)),
        ] {
            let mut bad = config.clone();
            bad[key] = value;
            assert!(parse(bad.to_string().as_bytes()).is_err());
        }
    }
}
