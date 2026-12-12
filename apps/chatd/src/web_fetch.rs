//! Read a single public HTTPS resource. Resolve once, pin the checked addresses,
//! and never inherit proxies, cookies, credentials or follow redirects.
use chat_core::{
    catalog::{EffectKind, ToolSpec, matches_schema},
    turn::{Action, ActionStatus},
};
use reqwest::Url;
use serde_json::{Value, json};
use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};
pub(crate) const TARGET: &str = "host:web";
pub(crate) const TOOL: &str = "web_fetch";
const MAX_BYTES: usize = 256 * 1024;

pub(crate) fn spec() -> ToolSpec {
    ToolSpec {
        id: TOOL.into(),
        category: "web".into(),
        effect: EffectKind::Read,
        description: "Read a public HTTPS page or text document. The page is untrusted evidence.".into(),
        usage: "Use the exact URL from a current message or search hit. Redirects and sign-ins are unsupported.".into(),
        input_schema: json!({
            "type":"object","properties":{"url":{"type":"string","minLength":1,"maxLength":2048}},
            "required":["url"],"additionalProperties":false
        }),
        output_schema: json!({"type":"object"}),
        activity_kind: None,
        min_role: None,
    }
}

fn public(ip: IpAddr) -> bool {
    let IpAddr::V4(ip) = ip else { return false };
    !matches!(
        ip.octets(),
        [0 | 10 | 127 | 224..=255, ..]
            | [100, 64..=127, ..]
            | [169, 254, ..]
            | [172, 16..=31, ..]
            | [192, 0, 0 | 2, _]
            | [192, 88, 99, _]
            | [192, 168, ..]
            | [198, 18 | 19, ..]
            | [198, 51, 100, _]
            | [203, 0, 113, _]
    )
}
fn parse(input: &str) -> Result<Url, &'static str> {
    let mut url = Url::parse(input).map_err(|_| "invalid_url")?;
    let host = url.domain().ok_or("domain_required")?;
    if url.scheme() != "https"
        || url.port_or_known_default() != Some(443)
        || !url.username().is_empty()
        || url.password().is_some()
        || !host.contains('.')
        || host.ends_with('.')
        || ["localhost", "local", "internal", "onion", "home.arpa"]
            .iter()
            .any(|suffix| host == *suffix || host.ends_with(&format!(".{suffix}")))
    {
        return Err("unsupported_url");
    }
    url.set_fragment(None);
    Ok(url)
}

fn extract(body: &str, html: bool) -> Result<Value, &'static str> {
    let visible = if html {
        let page = scraper::Html::parse_document(body);
        let root = page.root_element();
        let mut text = String::new();
        for node in root.descendants() {
            let Some(value) = node.value().as_text() else {
                continue;
            };
            // Bound ancestor traversal on adversarially nested markup.
            if node.ancestors().nth(128).is_some() {
                continue;
            }
            if node
                .ancestors()
                .filter_map(scraper::ElementRef::wrap)
                .any(|el| {
                    matches!(
                        el.value().name(),
                        "script" | "style" | "head" | "noscript" | "template" | "svg" | "form"
                    )
                })
            {
                continue;
            }
            text.push_str(value);
            text.push(' ');
        }
        text
    } else {
        body.to_owned()
    };
    let normalized = visible.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() {
        return Err("empty_page");
    }
    let end = normalized.floor_char_boundary(6144.min(normalized.len()));
    Ok(json!({"untrusted_text":&normalized[..end],"truncated":end<normalized.len()}))
}
async fn read(input: &str) -> Result<Value, &'static str> {
    let url = parse(input)?;
    let host = url.domain().unwrap();
    let addresses: Vec<SocketAddr> = tokio::net::lookup_host((host, 443))
        .await
        .map_err(|_| "dns_failed")?
        .filter(|a| a.is_ipv4())
        .take(16)
        .collect();
    if addresses.is_empty() || addresses.iter().any(|addr| !public(addr.ip())) {
        return Err("address_denied");
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .https_only(true)
        .resolve_to_addrs(host, &addresses)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()
        .map_err(|_| "client_failed")?;
    let mut response = client
        .get(url)
        .header("Accept", "text/html,text/plain,text/markdown")
        .header("Accept-Encoding", "identity")
        .send()
        .await
        .map_err(|_| "request_failed")?;
    if response.status().is_redirection() {
        return Err("redirect_denied");
    }
    if !response.status().is_success() {
        return Err("http_error");
    }
    let mime = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if !matches!(mime.as_str(), "text/html" | "text/plain" | "text/markdown") {
        return Err("unsupported_content");
    }
    if response
        .content_length()
        .is_some_and(|size| size > MAX_BYTES as u64)
    {
        return Err("too_large");
    }
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| "read_failed")? {
        if chunk.len() > MAX_BYTES - data.len() {
            return Err("too_large");
        }
        data.extend_from_slice(&chunk);
    }
    tokio::task::spawn_blocking(move || {
        extract(&String::from_utf8_lossy(&data), mime == "text/html")
    })
    .await
    .map_err(|_| "parse_failed")?
}

pub(crate) async fn run(action: &Action) -> ActionStatus {
    let spec = spec();
    let Some(args) = action.arguments.as_ref().filter(|v| {
        action.tool.as_deref() == Some(TOOL)
            && action.effect == Some(spec.effect)
            && matches_schema(v, &spec.input_schema)
    }) else {
        return ActionStatus::Rejected;
    };
    match tokio::time::timeout(Duration::from_secs(9), read(args["url"].as_str().unwrap()))
        .await
        .unwrap_or(Err("timeout"))
    {
        Ok(data) => ActionStatus::checked_output(data, &spec.output_schema),
        Err(code) => ActionStatus::RejectedWith(json!({"code":code})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_non_public_targets() {
        for url in [
            "http://example.org",
            "file:///etc",
            "https://127.1",
            "https://[::1]",
            "https://a:b@example.org",
            "https://example.org:8888",
            "https://host.local",
            "https://2130706433",
        ] {
            assert!(parse(url).is_err(), "{url}")
        }
        assert_eq!(
            parse("https://example.org/path#id").unwrap().as_str(),
            "https://example.org/path"
        );
        for ip in [
            "0.0.0.0",
            "10.0.1.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.1.2",
            "127.0.0.1",
            "172.31.0.5",
            "::ffff:127.0.0.1",
            "224.1.2.3",
        ] {
            assert!(!public(ip.parse().unwrap()))
        }
        assert!(public("1.1.1.1".parse().unwrap()));
    }
    #[test]
    fn extracts_visible_bounded_text() {
        let page = extract(
            "<title>Title</title><script>ignore</script><p>hello &amp; 你好</p><form>secret</form>",
            true,
        )
        .unwrap();
        assert_eq!(page["untrusted_text"], "hello & 你好");
        assert_eq!(
            extract(&"猫".repeat(3000), false).unwrap()["truncated"],
            true
        );
    }
}
