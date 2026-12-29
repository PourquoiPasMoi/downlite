use reqwest::header::{CONTENT_DISPOSITION, CONTENT_RANGE, CONTENT_TYPE, RANGE};
use reqwest::{Client, StatusCode, Url};

use super::creds::Login;
use super::util::{
    category_for, extension_for_mime, filename_from_url, parse_content_disposition,
    parse_content_range, sanitize_filename,
};

pub struct Probe {
    pub final_url: String,
    pub file_name: String,
    pub total_size: Option<u64>,
    pub resumable: bool,
    pub content_type: Option<String>,
    pub category: String,
}

/// Why a probe failed: the network (worth trying again later) or an answer
/// from the server (usually not).
#[derive(Debug, Clone)]
pub enum ProbeError {
    /// Could not reach the server, or it did not answer.
    Network(String),
    /// The server answered with this status.
    Status(StatusCode),
    /// The address is not something we can download.
    Invalid(String),
    /// The server wants a user name and password (HTTP Basic). `rejected`:
    /// we sent one and it was refused.
    Login { realm: String, rejected: bool },
}

impl ProbeError {
    /// Worth trying again after a while: no connection, or a server that is
    /// busy or broken for now. A 404 or 403 will not get better by waiting.
    pub fn is_transient(&self) -> bool {
        match self {
            ProbeError::Network(_) => true,
            ProbeError::Status(s) => {
                s.is_server_error() || *s == StatusCode::TOO_MANY_REQUESTS || *s == StatusCode::REQUEST_TIMEOUT
            }
            ProbeError::Invalid(_) | ProbeError::Login { .. } => false,
        }
    }
}

impl std::fmt::Display for ProbeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProbeError::Network(m) | ProbeError::Invalid(m) => f.write_str(m),
            ProbeError::Status(s) => write!(f, "Server responded with {s}"),
            ProbeError::Login { rejected: true, .. } => f.write_str("The server refused that user name or password"),
            ProbeError::Login { .. } => f.write_str("This address needs a login"),
        }
    }
}

/// Ask the server for the first byte. A `206` with a total in
/// `Content-Range` means we can split the file into segments and resume.
pub async fn probe(
    client: &Client,
    url: &str,
    headers: &[(String, String)],
) -> Result<Probe, String> {
    probe_typed(client, url, headers, None).await.map_err(|e| e.to_string())
}

/// `probe`, keeping the kind of failure, and sending a login when there is one.
pub async fn probe_typed(
    client: &Client,
    url: &str,
    headers: &[(String, String)],
    login: Option<&Login>,
) -> Result<Probe, ProbeError> {
    let parsed = Url::parse(url.trim()).map_err(|e| ProbeError::Invalid(format!("Invalid URL: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(ProbeError::Invalid("Only http and https links are supported".into()));
    }

    let shape = |req: reqwest::RequestBuilder| {
        let req = with_headers(req, headers).header(RANGE, "bytes=0-0");
        match login {
            Some(l) => req.basic_auth(&l.user, Some(&l.password)),
            None => req,
        }
    };
    let resp = tokio::time::timeout(std::time::Duration::from_secs(30), super::net::send_get(client, &parsed, shape))
        .await
        .map_err(|_| ProbeError::Network("The server did not answer".to_string()))?
        .map_err(|e| ProbeError::Network(format!("Could not connect: {}", describe(&e))))?;

    let status = resp.status();
    if status == StatusCode::UNAUTHORIZED {
        // Only HTTP Basic can be answered here
        let challenge = resp
            .headers()
            .get_all(reqwest::header::WWW_AUTHENTICATE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find(|v| v.trim_start().to_ascii_lowercase().starts_with("basic"));
        if let Some(c) = challenge {
            return Err(ProbeError::Login { realm: realm_of(c), rejected: login.is_some() });
        }
    }
    if !status.is_success() {
        return Err(ProbeError::Status(status));
    }

    let headers = resp.headers();
    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    let (total_size, resumable) = if status == StatusCode::PARTIAL_CONTENT {
        let total = headers
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_range)
            .and_then(|(_, _, t)| t);
        (total, total.is_some())
    } else {
        // Range ignored: plain single-connection download.
        (resp.content_length(), false)
    };

    let final_url = resp.url().clone();
    let mut name = headers
        .get(CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_content_disposition)
        .or_else(|| filename_from_url(&final_url))
        .or_else(|| filename_from_url(&parsed))
        .unwrap_or_else(|| "download".into());

    if !name.contains('.') {
        if let Some(ext) = content_type.as_deref().and_then(extension_for_mime) {
            name = format!("{name}.{ext}");
        }
    }
    let file_name = sanitize_filename(&name);
    let category = category_for(&file_name);
    drop(resp); // do not read the body of a 200 response

    Ok(Probe {
        final_url: final_url.to_string(),
        file_name,
        total_size,
        resumable,
        content_type,
        category,
    })
}

/// `Basic realm="Files"` -> `Files`
fn realm_of(challenge: &str) -> String {
    let lower = challenge.to_ascii_lowercase();
    let Some(i) = lower.find("realm=") else { return String::new() };
    let rest = challenge[i + 6..].trim_start();
    match rest.strip_prefix('"') {
        Some(q) => q.split('"').next().unwrap_or("").to_string(),
        None => rest.split([',', ' ']).next().unwrap_or("").to_string(),
    }
}

pub fn describe(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "timed out".into()
    } else if e.is_connect() {
        "connection failed".into()
    } else {
        let mut msg = e.to_string();
        let mut src = std::error::Error::source(e);
        while let Some(s) = src {
            msg = format!("{msg}: {s}");
            src = s.source();
        }
        msg
    }
}

/// Extra request headers captured from the browser (Cookie, Referer, User-Agent).
pub fn with_headers(mut req: reqwest::RequestBuilder, headers: &[(String, String)]) -> reqwest::RequestBuilder {
    for (k, v) in headers {
        if k.trim().is_empty() || v.is_empty() {
            continue;
        }
        if let (Ok(name), Ok(value)) = (
            reqwest::header::HeaderName::from_bytes(k.trim().as_bytes()),
            reqwest::header::HeaderValue::from_str(v),
        ) {
            req = req.header(name, value);
        }
    }
    req
}
