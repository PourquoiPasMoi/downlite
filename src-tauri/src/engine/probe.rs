use reqwest::header::{CONTENT_DISPOSITION, CONTENT_RANGE, CONTENT_TYPE, RANGE};
use reqwest::{Client, StatusCode, Url};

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
            ProbeError::Invalid(_) => false,
        }
    }
}

impl std::fmt::Display for ProbeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProbeError::Network(m) | ProbeError::Invalid(m) => f.write_str(m),
            ProbeError::Status(s) => write!(f, "Server responded with {s}"),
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
    probe_typed(client, url, headers).await.map_err(|e| e.to_string())
}

/// `probe`, keeping the kind of failure.
pub async fn probe_typed(
    client: &Client,
    url: &str,
    headers: &[(String, String)],
) -> Result<Probe, ProbeError> {
    let parsed = Url::parse(url.trim()).map_err(|e| ProbeError::Invalid(format!("Invalid URL: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(ProbeError::Invalid("Only http and https links are supported".into()));
    }

    let req = with_headers(client.get(parsed.clone()), headers).header(RANGE, "bytes=0-0");
    let resp = tokio::time::timeout(std::time::Duration::from_secs(30), req.send())
        .await
        .map_err(|_| ProbeError::Network("The server did not answer".to_string()))?
        .map_err(|e| ProbeError::Network(format!("Could not connect: {}", describe(&e))))?;

    let status = resp.status();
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
