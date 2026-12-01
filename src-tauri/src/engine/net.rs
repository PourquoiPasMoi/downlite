//! The HTTP client every request of the engine, the probe and the updater
//! goes through, with the proxy the person chose.
//!
//! Torrents are not part of this: the torrent engine opens its own connections
//! to peers, trackers and the DHT, and they do not use the proxy.

use std::time::Duration;

use reqwest::{Client, ClientBuilder, Proxy};

use super::model::ProxySettings;

/// A client with the proxy settings applied. `password` is the proxy password
/// (kept apart from the settings file).
pub fn client(
    proxy: &ProxySettings,
    password: &str,
    user_agent: &str,
    connect_timeout: Duration,
) -> Result<Client, String> {
    let builder = Client::builder().user_agent(user_agent).connect_timeout(connect_timeout);
    apply_proxy(builder, proxy, password)?.build().map_err(|e| format!("Could not set up the connection: {e}"))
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
