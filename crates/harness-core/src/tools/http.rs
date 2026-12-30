use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::tools::{Tool, ToolContext, ToolOutput};

/// HTTP fetch tool with built-in SSRF protection:
/// resolves hostnames and blocks loopback, RFC1918 private networks, link-local
/// (including cloud metadata `169.254.169.254`), and non-HTTP(S) schemes unless
/// `allow_private` is explicitly enabled.
pub struct HttpFetchTool {
    client: reqwest::Client,
    allow_private: bool,
}

impl HttpFetchTool {
    pub fn new(allow_private: bool) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(25))
            .redirect(reqwest::redirect::Policy::limited(5))
            .build()
            .expect("failed to build reqwest client");
        Self {
            client,
            allow_private,
        }
    }
}

#[async_trait]
impl Tool for HttpFetchTool {
    fn name(&self) -> &str {
        "http_fetch"
    }

    fn description(&self) -> &str {
        "Fetch content from an HTTP or HTTPS URL and return status + response text."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "url": {
                    "type": "string",
                    "description": "HTTP or HTTPS URL to fetch"
                },
                "method": {
                    "type": "string",
                    "description": "HTTP method (GET, POST, PUT, DELETE). Defaults to GET."
                },
                "headers": {
                    "type": "object",
                    "description": "Optional HTTP headers as key-value pairs"
                },
                "body": {
                    "type": "string",
                    "description": "Optional request body"
                }
            },
            "required": ["url"]
        })
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> ToolOutput {
        let Some(raw_url) = args.get("url").and_then(Value::as_str) else {
            return ToolOutput::err("Missing required string parameter 'url'");
        };

        let parsed = match reqwest::Url::parse(raw_url) {
            Ok(u) => u,
            Err(err) => return ToolOutput::err(format!("Invalid URL: {err}")),
        };

        if !matches!(parsed.scheme(), "http" | "https") {
            return ToolOutput::err(format!(
                "Unsupported URL scheme '{}' (only http and https are allowed)",
                parsed.scheme()
            ));
        }

        if !self.allow_private {
            if let Err(reason) = verify_public_host(&parsed).await {
                return ToolOutput::err(format!("SSRF protection blocked request: {reason}"));
            }
        }

        let method_str = args
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("GET")
            .to_uppercase();
        let method = match reqwest::Method::from_bytes(method_str.as_bytes()) {
            Ok(m) => m,
            Err(_) => return ToolOutput::err(format!("Invalid HTTP method '{method_str}'")),
        };

        let mut req = self.client.request(method, parsed);

        if let Some(headers) = args.get("headers").and_then(Value::as_object) {
            for (k, v) in headers {
                if let Some(val) = v.as_str() {
                    req = req.header(k.as_str(), val);
                }
            }
        }

        if let Some(body) = args.get("body").and_then(Value::as_str) {
            req = req.body(body.to_string());
        }

        match req.send().await {
            Ok(resp) => {
                let status = resp.status();
                let ok = status.is_success();
                match resp.text().await {
                    Ok(text) => ToolOutput {
                        success: ok,
                        output: format!("HTTP {}\n\n{}", status, text),
                    },
                    Err(err) => ToolOutput::err(format!("Failed reading response body: {err}")),
                }
            }
            Err(err) => ToolOutput::err(format!("HTTP fetch failed: {err}")),
        }
    }
}

async fn verify_public_host(url: &reqwest::Url) -> std::result::Result<(), String> {
    let host = url
        .host_str()
        .ok_or_else(|| "URL has no host".to_string())?;
    let port = url.port_or_known_default().unwrap_or(80);

    if host.eq_ignore_ascii_case("localhost") || host.ends_with(".local") {
        return Err(format!("host '{host}' is local"));
    }

    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_non_public_ip(ip) {
            return Err(format!("IP '{ip}' is private/loopback/reserved"));
        }
        return Ok(());
    }

    let addrs = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| format!("DNS resolution failed for '{host}': {e}"))?;

    for addr in addrs {
        if is_non_public_ip(addr.ip()) {
            return Err(format!(
                "host '{host}' resolved to non-public IP '{}'",
                addr.ip()
            ));
        }
    }

    Ok(())
}

pub(crate) fn is_non_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_non_public_v4(v4),
        IpAddr::V6(v6) => is_non_public_v6(v6),
    }
}

fn is_non_public_v4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local() // covers 169.254.169.254 cloud metadata
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (octets[0] == 100 && (octets[1] & 0b1100_0000) == 64) // CGNAT 100.64.0.0/10
}

fn is_non_public_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_non_public_v4(v4);
    }
    let seg0 = ip.segments()[0];
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (seg0 & 0xfe00) == 0xfc00 // Unique local fc00::/7
        || (seg0 & 0xffc0) == 0xfe80 // Link-local fe80::/10
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssrf_ip_classifier_blocks_private_and_metadata_ips() {
        assert!(is_non_public_ip("127.0.0.1".parse().unwrap()));
        assert!(is_non_public_ip("10.0.0.5".parse().unwrap()));
        assert!(is_non_public_ip("192.168.1.1".parse().unwrap()));
        assert!(is_non_public_ip("169.254.169.254".parse().unwrap()));
        assert!(is_non_public_ip("::1".parse().unwrap()));
        assert!(is_non_public_ip("fe80::1".parse().unwrap()));
        assert!(!is_non_public_ip("93.184.216.34".parse().unwrap()));
    }
}
