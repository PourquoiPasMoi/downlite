//! The HTTP client every request of the engine, the probe and the updater
//! goes through, with the proxy the person chose.
//!
//! Torrents are not part of this: the torrent engine opens its own connections
//! to peers, trackers and the DHT, and they do not use the proxy.

use std::time::Duration;

use reqwest::{Client, ClientBuilder, Proxy, RequestBuilder, Response, Url};

use super::model::ProxySettings;

/// File hosts whose protection turns away a request that does not look like
/// the ones browsers and curl send. For these servers only (the person asked
/// for fuckingfast.co), requests are shaped the same way:
/// - the secure handshake asks for the certificate status, which this app's
///   TLS layer otherwise does not (see vendor/schannel);
/// - `Host` is the first header of the request.
const BROWSER_SHAPED_HOSTS: [&str; 1] = ["fuckingfast.co"];

/// Call once, before the first connection.
pub fn init() {
    #[cfg(windows)]
    schannel::schannel_cred::status_request_hosts(BROWSER_SHAPED_HOSTS.iter().map(|h| h.to_string()).collect());
}

/// Is this one of the servers of `BROWSER_SHAPED_HOSTS` (or a sub-domain)?
pub fn browser_shaped(url: &Url) -> bool {
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    BROWSER_SHAPED_HOSTS.iter().any(|h| host == *h || host.ends_with(&format!(".{h}")))
}

/// A GET of `url`. For a browser-shaped server, `Host` goes first. Such a
/// request must not be redirected to another server by the client (the
/// header would go along): send it with `send_get`, or to an address that
/// is known not to redirect.
pub fn get(client: &Client, url: &Url) -> RequestBuilder {
    let req = client.get(url.clone());
    if !browser_shaped(url) {
        return req;
    }
    let host = match url.port() {
        Some(p) => format!("{}:{p}", url.host_str().unwrap_or("")),
        None => url.host_str().unwrap_or("").to_string(),
    };
    req.header(reqwest::header::HOST, host)
}

/// The twin of the download client that does not follow redirects.
static NO_REDIRECT: std::sync::RwLock<Option<Client>> = std::sync::RwLock::new(None);

/// The client downloads use; also keeps its twin for `send_get`.
pub fn download_client(
    proxy: &ProxySettings,
    password: &str,
    user_agent: &str,
    connect_timeout: Duration,
) -> Result<Client, String> {
    let twin = apply_proxy(base(user_agent, connect_timeout).redirect(reqwest::redirect::Policy::none()), proxy, password)?
        .build()
        .map_err(|e| format!("Could not set up the connection: {e}"))?;
    if let Ok(mut slot) = NO_REDIRECT.write() {
        *slot = Some(twin);
    }
    client(proxy, password, user_agent, connect_timeout)
}

/// Send a GET, with `shape` adding what the request needs (headers, a
/// login). For a browser-shaped server the redirects are followed here, so
/// each hop gets the right `Host`; every other server goes the usual way.
pub async fn send_get(
    client: &Client,
    url: &Url,
    shape: impl Fn(RequestBuilder) -> RequestBuilder,
) -> Result<Response, reqwest::Error> {
    let twin = NO_REDIRECT.read().ok().and_then(|t| t.clone());
    let (true, Some(twin)) = (browser_shaped(url), twin) else {
        return shape(client.get(url.clone())).send().await;
    };
    let mut url = url.clone();
    for _ in 0..10 {
        let resp = shape(get(&twin, &url)).send().await?;
        let next = resp
            .status()
            .is_redirection()
            .then(|| resp.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok()).and_then(|l| url.join(l).ok()))
            .flatten();
        match next {
            Some(n) if browser_shaped(&n) => url = n,
            // off to another server: the usual client takes it from there
            Some(n) => return shape(client.get(n)).send().await,
            None => return Ok(resp),
        }
    }
    shape(get(&twin, &url)).send().await
}

fn base(user_agent: &str, connect_timeout: Duration) -> ClientBuilder {
    // Header names are written the way browsers write them ("User-Agent").
    Client::builder().user_agent(user_agent).connect_timeout(connect_timeout).http1_title_case_headers()
}

/// A client with the proxy settings applied. `password` is the proxy password
/// (kept apart from the settings file).
pub fn client(
    proxy: &ProxySettings,
    password: &str,
    user_agent: &str,
    connect_timeout: Duration,
) -> Result<Client, String> {
    apply_proxy(base(user_agent, connect_timeout), proxy, password)?.build().map_err(|e| format!("Could not set up the connection: {e}"))
}

/// "none": direct, whatever Windows says. "system": the proxy Windows (or the
/// environment) is set to use. "manual": the one in the settings.
pub fn apply_proxy(builder: ClientBuilder, p: &ProxySettings, password: &str) -> Result<ClientBuilder, String> {
    match p.mode.as_str() {
        "none" => Ok(builder.no_proxy()),
        "manual" => {
            let host = p.host.trim();
            if host.is_empty() || host.contains(['/', '@', ' ']) {
                return Err("The proxy address is not valid".into());
            }
            if p.port == 0 {
                return Err("The proxy port must be between 1 and 65535".into());
            }
            let host = if host.contains(':') && !host.starts_with('[') { format!("[{host}]") } else { host.to_string() };
            let user = p.username.trim();
            let proxy = match p.kind.as_str() {
                "socks5" => {
                    // socks5h: the proxy looks the name up, so it also works for addresses only it can resolve
                    let auth = if user.is_empty() {
                        String::new()
                    } else {
                        format!("{}:{}@", enc(user), enc(password))
                    };
                    Proxy::all(format!("socks5h://{auth}{host}:{}", p.port))
                }
                "https" | "http" => {
                    let scheme = if p.kind == "https" { "https" } else { "http" };
                    let proxy = Proxy::all(format!("{scheme}://{host}:{}", p.port));
                    proxy.map(|px| if user.is_empty() { px } else { px.basic_auth(user, password) })
                }
                other => return Err(format!("Unknown proxy type \"{other}\"")),
            }
            .map_err(|e| format!("The proxy address is not valid: {e}"))?;
            Ok(builder.no_proxy().proxy(proxy))
        }
        _ => Ok(builder), // system
    }
}

fn enc(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
}
