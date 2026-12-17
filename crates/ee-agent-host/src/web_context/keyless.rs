//! Web-context module: keyless public search pool.
//!
//! Mirrors opencode's keyless web-search providers: fixed first-party MCP/HTTP
//! endpoints usable without an API key, tried in order with fallback on provider
//! failures. The model still cannot select a provider or alter endpoints.
use super::cache::{CacheValidators, WebCacheKey, WebCacheValue};
use super::normalize::{fixed_headers, header_value, normalize_text, truncate_search_results};
use super::vendors::{VendorResultNormalizer, parse_tavily_json, provider_response_error};
use super::*;

/// Ordered public providers used when no key-backed provider is configured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KeylessEngine {
    Exa,
    Parallel,
    TinyFish,
    Tavily,
}

impl KeylessEngine {
    pub(super) const ALL: [Self; 4] = [Self::Exa, Self::Parallel, Self::TinyFish, Self::Tavily];

    pub(super) const fn id(self) -> &'static str {
        match self {
            Self::Exa => "exa",
            Self::Parallel => "parallel",
            Self::TinyFish => "tinyfish",
            Self::Tavily => "tavily",
        }
    }

    pub(super) const fn host(self) -> &'static str {
        match self {
            Self::Exa => "mcp.exa.ai",
            Self::Parallel => "search.parallel.ai",
            Self::TinyFish => "agent.tinyfish.ai",
            Self::Tavily => "api.tavily.com",
        }
    }

    const fn endpoint(self) -> &'static str {
        match self {
            Self::Exa => KEYLESS_EXA_ENDPOINT,
            Self::Parallel => KEYLESS_PARALLEL_ENDPOINT,
            Self::TinyFish => KEYLESS_TINYFISH_ENDPOINT,
            Self::Tavily => TAVILY_SEARCH_ENDPOINT,
        }
    }

    pub(super) fn response_mime_allowed(self, content_type: Option<&str>) -> bool {
        content_type.is_some_and(|content_type| {
            let mime =
                content_type.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
            mime == "application/json"
                || mime == "text/event-stream"
                || (mime.starts_with("application/") && mime.ends_with("+json"))
        })
    }

    pub(super) fn build_request(
        self,
        config: &AgentWebContextConfig,
        query: &str,
    ) -> Result<WebTransportRequest, WebContextError> {
        let endpoint = validate_search_endpoint_url(self.endpoint())?;
        let max_results = config.limits.max_search_results.min(MAX_SEARCH_RESULTS);
        match self {
            Self::Exa => mcp_request(
                endpoint,
                config,
                "web_search_exa",
                serde_json::json!({ "query": query, "numResults": max_results }),
                &[],
            ),
            Self::Parallel => mcp_request(
                endpoint,
                config,
                "web_search",
                serde_json::json!({
                    "objective": query,
                    "search_queries": [query],
                }),
                &[],
            ),
            Self::TinyFish => mcp_request(
                endpoint,
                config,
                "search",
                serde_json::json!({ "query": query }),
                &[("x-tinyfish-access-mode", "keyless")],
            ),
            Self::Tavily => {
                let mut headers = fixed_headers();
                headers.insert("accept".to_owned(), "application/json".to_owned());
                headers.insert("content-type".to_owned(), "application/json".to_owned());
                headers.insert("x-client-name".to_owned(), "ee".to_owned());
                headers.insert("x-tavily-access-mode".to_owned(), "keyless".to_owned());
                Ok(WebTransportRequest {
                    method: WebTransportMethod::Post,
                    url: endpoint,
                    headers,
                    body: serde_json::to_vec(&serde_json::json!({
                        "query": query,
                        "search_depth": "basic",
                        "chunks_per_source": MAX_TAVILY_CHUNKS_PER_SOURCE,
                        "max_results": max_results,
                    }))
                    .map_err(|_| WebContextError::new(WebContextErrorCode::NetworkFailure))?,
                    max_response_bytes: config.limits.max_response_bytes,
                })
            }
        }
    }

    pub(super) fn parse_response(
        self,
        body: &[u8],
        max_body_bytes: usize,
        max_results: usize,
    ) -> Result<Vec<WebSearchResult>, WebContextError> {
        if body.len() > max_body_bytes {
            return Err(WebContextError::new(WebContextErrorCode::ResponseTooLarge));
        }
        match self {
            Self::Exa => parse_exa_mcp(body, max_results),
            Self::Parallel => parse_parallel_mcp(body, max_results),
            Self::TinyFish => parse_tinyfish_mcp(body, max_results),
            Self::Tavily => parse_tavily_json(body, max_body_bytes, max_results),
        }
    }
}

pub(super) fn keyless_initial_endpoint() -> &'static str {
    KeylessEngine::ALL[0].endpoint()
}

fn mcp_request(
    url: Url,
    config: &AgentWebContextConfig,
    tool: &str,
    arguments: serde_json::Value,
    headers: &[(&str, &str)],
) -> Result<WebTransportRequest, WebContextError> {
    let mut request_headers = fixed_headers();
    request_headers.insert("accept".to_owned(), "application/json, text/event-stream".to_owned());
    request_headers.insert("content-type".to_owned(), "application/json".to_owned());
    for (name, value) in headers {
        request_headers.insert((*name).to_owned(), (*value).to_owned());
    }
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": tool, "arguments": arguments },
    });
    Ok(WebTransportRequest {
        method: WebTransportMethod::Post,
        url,
        headers: request_headers,
        body: serde_json::to_vec(&body)
            .map_err(|_| WebContextError::new(WebContextErrorCode::NetworkFailure))?,
        max_response_bytes: config.limits.max_response_bytes,
    })
}

impl<T: WebTransport> WebContextService<T> {
    pub(super) async fn search_keyless_with_hosts(
        &self,
        query: &str,
        cache_key: &WebCacheKey,
        cache_allowed: bool,
        approved_hosts: &BTreeSet<String>,
        cancellation: &CancellationToken,
    ) -> Result<WebSearchResponse, WebContextError> {
        let max_results = self.config.limits.max_search_results.min(MAX_SEARCH_RESULTS);
        let mut engines = KeylessEngine::ALL.to_vec();
        engines.sort_by_key(|engine| !approved_hosts.contains(engine.host()));
        let _permit = self.acquire_request()?;
        let mut last_error = WebContextError::new(WebContextErrorCode::NetworkFailure);

        for engine in engines {
            ensure_not_cancelled(cancellation)?;
            let request = engine.build_request(&self.config, query)?;
            let response = match self
                .request_checked(request, approved_hosts, cancellation, false, false)
                .await
            {
                Ok((_final_url, response, _redirects)) => response,
                Err(error) if keyless_can_fallback(&error, cancellation) => {
                    last_error = error;
                    continue;
                }
                Err(error) => return Err(error),
            };
            if !engine.response_mime_allowed(header_value(&response.headers, "content-type")) {
                last_error = WebContextError::new(WebContextErrorCode::UnsupportedContentType);
                continue;
            }
            let mut results = match engine.parse_response(
                &response.body,
                self.config.limits.max_response_bytes,
                max_results,
            ) {
                Ok(results) => results,
                Err(error) if keyless_can_fallback(&error, cancellation) => {
                    last_error = error;
                    continue;
                }
                Err(error) => return Err(error),
            };
            let truncated =
                truncate_search_results(&mut results, self.config.limits.max_text_bytes);
            let result = WebSearchResponse {
                results,
                provenance: WebSearchProvenance::for_keyless_engine(engine.id()),
                truncated,
                cached: false,
            };
            if cache_allowed {
                ensure_not_cancelled(cancellation)?;
                self.cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(
                    cache_key.clone(),
                    std::iter::empty(),
                    WebCacheValue::Search(result.clone()),
                    CacheValidators::default(),
                );
            }
            return Ok(result);
        }

        Err(last_error)
    }
}

fn keyless_can_fallback(error: &WebContextError, cancellation: &CancellationToken) -> bool {
    if cancellation.is_cancelled() {
        return false;
    }
    matches!(
        error.code,
        WebContextErrorCode::NetworkFailure
            | WebContextErrorCode::NetworkTimeout
            | WebContextErrorCode::UnsupportedContentType
            | WebContextErrorCode::ResponseTooLarge
    )
}

fn parse_mcp_result(body: &[u8]) -> Result<serde_json::Value, WebContextError> {
    let text = std::str::from_utf8(body).map_err(|_| provider_response_error())?;
    let trimmed = text.trim();
    if trimmed.starts_with('{') {
        let message: serde_json::Value =
            serde_json::from_str(trimmed).map_err(|_| provider_response_error())?;
        return extract_mcp_result(&message);
    }

    let mut data = String::new();
    for line in text.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.trim().is_empty() {
            if !data.is_empty() {
                if let Ok(message) = serde_json::from_str::<serde_json::Value>(data.trim_end())
                    && let Some(result) = mcp_message_result(&message)
                {
                    return result;
                }
                data.clear();
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("data:") {
            let payload = rest.strip_prefix(' ').unwrap_or(rest);
            data.push_str(payload);
            data.push('\n');
        }
    }
    if !data.is_empty() {
        let message: serde_json::Value =
            serde_json::from_str(data.trim_end()).map_err(|_| provider_response_error())?;
        return extract_mcp_result(&message);
    }
    Err(provider_response_error())
}

fn mcp_message_result(
    message: &serde_json::Value,
) -> Option<Result<serde_json::Value, WebContextError>> {
    if message.get("method").is_some()
        && message.get("result").is_none()
        && message.get("error").is_none()
    {
        return None;
    }
    Some(extract_mcp_result(message))
}

fn extract_mcp_result(message: &serde_json::Value) -> Result<serde_json::Value, WebContextError> {
    if message.get("error").is_some() {
        return Err(provider_response_error());
    }
    let result = message.get("result").ok_or_else(provider_response_error)?;
    if result.get("isError").and_then(serde_json::Value::as_bool) == Some(true) {
        return Err(provider_response_error());
    }
    Ok(result.clone())
}

fn mcp_result_text(result: &serde_json::Value) -> Result<&str, WebContextError> {
    result
        .get("content")
        .and_then(serde_json::Value::as_array)
        .and_then(|content| {
            content.iter().find_map(|item| item.get("text").and_then(serde_json::Value::as_str))
        })
        .ok_or_else(provider_response_error)
}

fn parse_json_payload(text: &str) -> Result<serde_json::Value, WebContextError> {
    serde_json::from_str(text.trim()).map_err(|_| provider_response_error())
}

fn fallback_title<'a>(title: Option<&'a str>, host: &'a str) -> &'a str {
    title.filter(|title| !title.trim().is_empty()).unwrap_or(host)
}

fn result_host(url: &str) -> Result<String, WebContextError> {
    validate_https_url(url)
        .map_err(|_| provider_response_error())?
        .host_str()
        .map(str::to_owned)
        .ok_or_else(provider_response_error)
}

fn parse_exa_mcp(body: &[u8], max_results: usize) -> Result<Vec<WebSearchResult>, WebContextError> {
    let result = parse_mcp_result(body)?;
    let text = mcp_result_text(&result)?;
    let mut normalized = VendorResultNormalizer::new(max_results);
    for block in text.split("\n\n---\n\n") {
        let mut title = None;
        let mut url = None;
        let mut snippet = String::new();
        let mut in_content = false;
        for raw_line in block.lines() {
            let line = raw_line.trim_end_matches('\r');
            if in_content {
                if !snippet.is_empty() {
                    snippet.push('\n');
                }
                snippet.push_str(line);
                continue;
            }
            if let Some(value) = line.strip_prefix("Title:") {
                title = Some(value.trim());
            } else if let Some(value) = line.strip_prefix("URL:") {
                url = Some(value.trim());
            } else if let Some(value) =
                line.strip_prefix("Highlights:").or_else(|| line.strip_prefix("Text:"))
            {
                in_content = true;
                let value = value.trim();
                if !value.is_empty() {
                    snippet.push_str(value);
                }
            }
        }
        let Some(url) = url else {
            continue;
        };
        let Ok(host) = result_host(url) else {
            continue;
        };
        let title = fallback_title(title, &host);
        normalized.push(title, url, &normalize_text(&snippet, MAX_SNIPPET_BYTES))?;
    }
    Ok(normalized.finish())
}

fn parse_parallel_mcp(
    body: &[u8],
    max_results: usize,
) -> Result<Vec<WebSearchResult>, WebContextError> {
    let result = parse_mcp_result(body)?;
    if let Some(structured) = result
        .get("structuredContent")
        .filter(|value| value.get("results").and_then(serde_json::Value::as_array).is_some())
    {
        return parse_parallel_results(structured, max_results);
    }
    let text = mcp_result_text(&result)?;
    let payload = parse_json_payload(text)?;
    parse_parallel_results(&payload, max_results)
}

fn parse_parallel_results(
    payload: &serde_json::Value,
    max_results: usize,
) -> Result<Vec<WebSearchResult>, WebContextError> {
    let results = payload
        .get("results")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(provider_response_error)?;
    let mut normalized = VendorResultNormalizer::new(max_results);
    for item in results {
        let url = item
            .get("url")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(provider_response_error)?;
        let host = result_host(url)?;
        let title = fallback_title(item.get("title").and_then(serde_json::Value::as_str), &host);
        let excerpts = item
            .get("excerpts")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(provider_response_error)?;
        let snippet =
            excerpts.iter().filter_map(serde_json::Value::as_str).collect::<Vec<_>>().join("\n\n");
        normalized.push(title, url, &snippet)?;
    }
    Ok(normalized.finish())
}

fn parse_tinyfish_mcp(
    body: &[u8],
    max_results: usize,
) -> Result<Vec<WebSearchResult>, WebContextError> {
    let result = parse_mcp_result(body)?;
    let text = mcp_result_text(&result)?;
    let payload = parse_json_payload(text)?;
    let results = payload
        .get("results")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(provider_response_error)?;
    let mut normalized = VendorResultNormalizer::new(max_results);
    for item in results {
        let url = item
            .get("url")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(provider_response_error)?;
        let host = result_host(url)?;
        let title = fallback_title(item.get("title").and_then(serde_json::Value::as_str), &host);
        let snippet = item.get("snippet").and_then(serde_json::Value::as_str).unwrap_or_default();
        normalized.push(title, url, snippet)?;
    }
    Ok(normalized.finish())
}
