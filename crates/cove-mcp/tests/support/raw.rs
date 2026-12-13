//! Raw HTTP requests to the MCP endpoint, for what the MCP client hides: status codes, challenges, the
//! session header, toolset headers.

use serde_json::{Value, json};

/// The protocol revision the requests name.
pub const PROTOCOL: &str = "2025-11-25";

/// POSTs a JSON-RPC message to `url` with extra headers.
pub async fn post(url: &str, headers: &[(&str, &str)], body: &Value) -> reqwest::Response {
    let mut request = reqwest::Client::new()
        .post(url)
        .header("accept", "application/json, text/event-stream")
        .json(body);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    request.send().await.expect("send the request")
}

/// An `initialize` request.
pub fn initialize_body() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": PROTOCOL,
            "capabilities": {},
            "clientInfo": { "name": "raw", "version": "1" }
        }
    })
}

/// A request without parameters.
pub fn request(id: u64, method: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": {} })
}

/// A session opened with `initialize` and `notifications/initialized`, with the headers it was opened with.
pub struct Session {
    pub url: String,
    pub id: String,
}

impl Session {
    /// Opens a session at `url` with `headers` (credentials, toolsets); panics unless it succeeds.
    pub async fn open(url: &str, headers: &[(&str, &str)]) -> Session {
        let response = post(url, headers, &initialize_body()).await;
        assert_eq!(response.status(), 200, "initialize");
        let id = response.headers()["mcp-session-id"].to_str().unwrap().to_owned();
        let _ = response.text().await;
        let session = Session {
            url: url.to_owned(),
            id,
        };
        let initialized = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        let response = session.post(headers, &initialized).await;
        assert_eq!(response.status(), 202, "notifications/initialized");
        session
    }

    /// POSTs a message on this session with `headers`.
    pub async fn post(&self, headers: &[(&str, &str)], body: &Value) -> reqwest::Response {
        let mut all = vec![
            ("mcp-session-id", self.id.as_str()),
            ("mcp-protocol-version", PROTOCOL),
        ];
        all.extend_from_slice(headers);
        post(&self.url, &all, body).await
    }

    /// The names of the tools `tools/list` gives on this session with `headers`.
    pub async fn tool_names(&self, headers: &[(&str, &str)]) -> Vec<String> {
        let response = self.post(headers, &request(2, "tools/list")).await;
        assert_eq!(response.status(), 200, "tools/list");
        let message = messages(response).await.pop().expect("a response");
        message["result"]["tools"]
            .as_array()
            .expect("tools")
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_owned())
            .collect()
    }
}

/// The JSON-RPC messages of a response: its JSON body, or the `data:` lines of its event stream.
pub async fn messages(response: reqwest::Response) -> Vec<Value> {
    let text = response.text().await.expect("the body");
    if let Ok(value) = serde_json::from_str::<Value>(&text) {
        return vec![value];
    }
    text.lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .map(str::trim)
        .filter(|data| !data.is_empty())
        .filter_map(|data| serde_json::from_str(data).ok())
        .collect()
}
