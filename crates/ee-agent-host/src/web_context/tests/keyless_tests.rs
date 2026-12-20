//! Keyless public search pool tests.
use super::super::keyless::KeylessEngine;
use super::*;

fn exa_body(payload: &str) -> Vec<u8> {
    format!(
        "event: message\ndata: {}\n\n",
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "content": [{ "type": "text", "text": payload }]
            }
        })
    )
    .into_bytes()
}

fn tinyfish_body(payload: serde_json::Value) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {
            "content": [{ "type": "text", "text": payload.to_string() }]
        }
    }))
    .unwrap()
}

fn keyless_config(hosts: &[&str], max_search_results: usize) -> AgentWebContextConfig {
    AgentWebContextConfig {
        preapproved_hosts: hosts.iter().map(|host| (*host).to_owned()).collect(),
        limits: WebContextLimits { max_search_results, ..WebContextLimits::default() },
        ..AgentWebContextConfig::default()
    }
}

#[tokio::test]
async fn keyless_exa_default_parses_sse_without_credentials_and_caches() {
    let config = keyless_config(&["mcp.exa.ai"], 2);
    let payload = "Title: Exa docs\nURL: https://docs.example/exa?token=result-secret\nPublished: 2026-01-02T03:04:05Z\nAuthor: Test\nHighlights:\n  first   highlight \n\n---\n\nTitle: Second\nURL: https://docs.example/second\nHighlights:\nsecond snippet\n\n---\n\nTitle: duplicate\nURL: https://docs.example/exa?other=1\nHighlights:\nduplicate\n";
    let body = exa_body(payload);
    let transport = FakeTransport::new(
        vec![public_ip()],
        vec![response(200, &[("content-type", "text/event-stream")], &body)],
    );
    let service = WebContextService::new(config, transport).unwrap();

    let first = service.search(WebSearchRequest { query: "rust docs".to_owned() }).await.unwrap();
    assert_eq!(first.results.len(), 2);
    assert_eq!(first.results[0].title, "Exa docs");
    assert_eq!(first.results[0].url, "https://docs.example/exa");
    assert_eq!(first.results[0].host, "docs.example");
    assert_eq!(first.results[0].snippet, "first highlight");
    assert_eq!(first.results[0].rank, 1);
    assert_eq!(first.results[1].snippet, "second snippet");
    assert!(!first.cached);
    assert_eq!(first.provenance.provider, WebSearchProvider::Keyless);
    assert_eq!(first.provenance.identity(), "keyless:v1:exa");

    let request = service.transport.requests.lock().unwrap().remove(0);
    assert_eq!(request.method, WebTransportMethod::Post);
    assert_eq!(request.url.as_str(), "https://mcp.exa.ai/mcp");
    assert_eq!(
        request.headers.get("accept").map(String::as_str),
        Some("application/json, text/event-stream")
    );
    assert_eq!(request.headers.get("content-type").map(String::as_str), Some("application/json"));
    assert!(!request.headers.contains_key("authorization"));
    assert!(!request.headers.contains_key("cookie"));
    let payload: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(payload["method"], "tools/call");
    assert_eq!(payload["params"]["name"], "web_search_exa");
    assert_eq!(payload["params"]["arguments"]["query"], "rust docs");
    assert_eq!(payload["params"]["arguments"]["numResults"], 2);
    assert!(!format!("{request:?}").contains("result-secret"));

    let second = service.search(WebSearchRequest { query: "rust docs".to_owned() }).await.unwrap();
    assert!(second.cached);
    assert_eq!(second.results, first.results);
    assert_eq!(second.provenance, first.provenance);
    assert_eq!(service.transport.requests.lock().unwrap().len(), 0);
}

#[tokio::test]
async fn keyless_search_falls_back_on_rate_limit_and_malformed_provider_response() {
    let config = keyless_config(&["mcp.exa.ai", "search.parallel.ai", "agent.tinyfish.ai"], 2);
    let malformed_parallel =
        br#"{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"not-json"}]}}"#;
    let tinyfish = tinyfish_body(serde_json::json!({
        "query": "rust docs",
        "results": [
            {
                "title": "TinyFish docs",
                "url": "https://docs.example/tinyfish?token=result-secret",
                "snippet": "tiny snippet",
                "site_name": "docs.example"
            },
            {
                "title": "TinyFish second",
                "url": "https://docs.example/tinyfish-2",
                "snippet": "second snippet"
            }
        ]
    }));
    let transport = FakeTransport::new(
        vec![public_ip()],
        vec![
            response(429, &[("content-type", "application/json")], b"{}"),
            response(200, &[("content-type", "application/json")], malformed_parallel),
            response(200, &[("content-type", "application/json")], &tinyfish),
        ],
    );
    let service = WebContextService::new(config, transport).unwrap();

    let response =
        service.search(WebSearchRequest { query: "rust docs".to_owned() }).await.unwrap();
    assert_eq!(response.results.len(), 2);
    assert_eq!(response.results[0].title, "TinyFish docs");
    assert_eq!(response.results[0].url, "https://docs.example/tinyfish");
    assert_eq!(response.results[0].snippet, "tiny snippet");
    assert_eq!(response.provenance.identity(), "keyless:v1:tinyfish");

    let requests = service.transport.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].url.as_str(), "https://mcp.exa.ai/mcp");
    assert_eq!(requests[1].url.as_str(), "https://search.parallel.ai/mcp");
    assert_eq!(requests[2].url.as_str(), "https://agent.tinyfish.ai/mcp");
    assert!(!requests.iter().any(|request| request.headers.contains_key("authorization")));
    assert!(!requests.iter().any(|request| request.headers.contains_key("cookie")));
    assert_eq!(
        requests[2].headers.get("x-tinyfish-access-mode").map(String::as_str),
        Some("keyless")
    );
    let parallel: serde_json::Value = serde_json::from_slice(&requests[1].body).unwrap();
    assert_eq!(parallel["params"]["name"], "web_search");
    assert_eq!(parallel["params"]["arguments"]["objective"], "rust docs");
    assert_eq!(parallel["params"]["arguments"]["search_queries"], serde_json::json!(["rust docs"]));
    let tinyfish: serde_json::Value = serde_json::from_slice(&requests[2].body).unwrap();
    assert_eq!(tinyfish["params"]["name"], "search");
    assert_eq!(tinyfish["params"]["arguments"]["query"], "rust docs");
}

#[tokio::test]
async fn keyless_fallback_stops_when_next_provider_host_is_unapproved() {
    let transport = FakeTransport::new(
        vec![public_ip()],
        vec![response(500, &[("content-type", "application/json")], b"{}")],
    );
    let config = AgentWebContextConfig {
        preapproved_hosts: BTreeSet::new(),
        ..AgentWebContextConfig::default()
    };
    let service = WebContextService::new(config, transport).unwrap();
    let approved_hosts = BTreeSet::from([String::from("mcp.exa.ai")]);

    let error = service
        .search_with_approved_hosts(
            WebSearchRequest { query: "rust docs".to_owned() },
            &approved_hosts,
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, WebContextErrorCode::NetworkApprovalRequired);
    assert_eq!(error.host.as_deref(), Some("search.parallel.ai"));
    assert_eq!(service.transport.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn keyless_preapproved_host_is_preferred_over_default_engine() {
    let config = keyless_config(&["search.parallel.ai"], 1);
    let parallel_body = serde_json::to_vec(&serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {
            "structuredContent": {
                "results": [{
                    "url": "https://docs.example/parallel",
                    "title": "Parallel docs",
                    "publish_date": "2026-11-27",
                    "excerpts": ["first excerpt", "second excerpt"]
                }]
            }
        }
    }))
    .unwrap();
    let transport = FakeTransport::new(
        vec![public_ip()],
        vec![response(200, &[("content-type", "application/json")], &parallel_body)],
    );
    let service = WebContextService::new(config, transport).unwrap();

    assert_eq!(service.search_initial_host().unwrap(), "search.parallel.ai");
    let response =
        service.search(WebSearchRequest { query: "rust docs".to_owned() }).await.unwrap();
    assert_eq!(response.results.len(), 1);
    assert_eq!(response.results[0].title, "Parallel docs");
    assert_eq!(response.results[0].snippet, "first excerpt second excerpt");
    assert_eq!(response.provenance.identity(), "keyless:v1:parallel");
    let request = service.transport.requests.lock().unwrap().remove(0);
    assert_eq!(request.url.as_str(), "https://search.parallel.ai/mcp");
}

#[test]
fn keyless_parallel_and_tavily_requests_and_parsers_are_bounded_and_keyless() {
    let config = AgentWebContextConfig::default();
    let request = KeylessEngine::Tavily.build_request(&config, "rust docs").unwrap();
    assert_eq!(request.method, WebTransportMethod::Post);
    assert_eq!(request.url.as_str(), "https://api.tavily.com/search");
    assert_eq!(request.headers.get("x-tavily-access-mode").map(String::as_str), Some("keyless"));
    assert_eq!(request.headers.get("x-client-name").map(String::as_str), Some("ee"));
    assert!(!request.headers.contains_key("authorization"));
    let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(body["query"], "rust docs");
    assert_eq!(body["search_depth"], "basic");
    assert_eq!(body["chunks_per_source"], MAX_TAVILY_CHUNKS_PER_SOURCE);
    assert_eq!(body["max_results"], config.limits.max_search_results);

    let parallel_body = serde_json::to_vec(&serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {
            "content": [{ "type": "text", "text": "ignored when structuredContent exists" }],
            "structuredContent": {
                "results": [
                    {
                        "url": "https://docs.example/parallel",
                        "title": null,
                        "excerpts": ["one", "two"]
                    },
                    {
                        "url": "https://docs.example/parallel?dup=1",
                        "title": "duplicate",
                        "excerpts": ["duplicate"]
                    }
                ]
            }
        }
    }))
    .unwrap();
    let results = KeylessEngine::Parallel.parse_response(&parallel_body, 4096, 5).unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].title, "docs.example");
    assert_eq!(results[0].url, "https://docs.example/parallel");
    assert_eq!(results[0].snippet, "one two");
}
