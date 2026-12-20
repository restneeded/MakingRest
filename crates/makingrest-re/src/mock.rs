//! A stand-in REA server for tests and the offline eval. It speaks the same stdio MCP
//! framing as the real one, offers a REA shaped tool list, and answers every tool with
//! a structured result that echoes the arguments it got, so routing can be checked
//! without Node.js or a disassembler.

use crate::mcp::McpClient;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct MockServer {
    tools: Vec<Value>,
    page_size: usize,
}

impl MockServer {
    pub fn new(tools: Vec<Value>) -> Self {
        Self {
            tools,
            page_size: 50,
        }
    }

    pub fn page_size(mut self, size: usize) -> Self {
        self.page_size = size.max(1);
        self
    }

    /// Runs the server on a thread and returns a client connected to it.
    pub fn connect(&self) -> McpClient {
        let (client_read, server_write) = std::io::pipe().expect("pipe");
        let (server_read, client_write) = std::io::pipe().expect("pipe");
        let me = self.clone();
        std::thread::spawn(move || me.serve(server_read, server_write));
        McpClient::over(Box::new(client_read), Box::new(client_write))
    }

    /// Answers requests from `input` on `output` until `input` closes or `exit` is called.
    pub fn serve(&self, input: impl Read, output: impl Write + Send + 'static) {
        let out: Arc<Mutex<Box<dyn Write + Send>>> = Arc::new(Mutex::new(Box::new(output)));
        let send = |out: &Arc<Mutex<Box<dyn Write + Send>>>, value: Value| {
            let mut w = out.lock().unwrap_or_else(|e| e.into_inner());
            let _ = writeln!(w, "{value}");
            let _ = w.flush();
        };
        // Real servers launched through a package runner sometimes print a warning first.
        {
            let mut w = out.lock().unwrap_or_else(|e| e.into_inner());
            let _ = writeln!(w, "npm warn this line is not JSON");
            let _ = w.flush();
        }
        let reader = BufReader::new(input);
        for line in reader.lines() {
            let Ok(line) = line else { break };
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let Some(id) = message.get("id").cloned() else {
                continue; // a notification
            };
            let method = message["method"].as_str().unwrap_or("");
            let params = &message["params"];
            let reply = |result: Value| json!({"jsonrpc": "2.0", "id": id, "result": result});
            match method {
                "initialize" => send(
                    &out,
                    reply(json!({
                        "protocolVersion": crate::mcp::PROTOCOL_VERSION,
                        "capabilities": {"tools": {"listChanged": true}},
                        "serverInfo": {"name": "mock-rea", "version": "7.1.0-mock"},
                    })),
                ),
                "tools/list" => {
                    let start: usize = params["cursor"]
                        .as_str()
                        .and_then(|c| c.parse().ok())
                        .unwrap_or(0);
                    let end = (start + self.page_size).min(self.tools.len());
                    let mut page = json!({"tools": self.tools[start..end]});
                    if end < self.tools.len() {
                        page["nextCursor"] = json!(end.to_string());
                    }
                    send(&out, reply(page));
                }
                "tools/call" => {
                    let name = params["name"].as_str().unwrap_or("").to_string();
                    let args = params["arguments"].clone();
                    if name == "exit" {
                        return;
                    }
                    if name == "sleep" {
                        let ms = args["ms"].as_u64().unwrap_or(1000);
                        let out = out.clone();
                        let answer = reply(text_result("slept"));
                        // With `progress`, reports every 100 ms, as a server working through
                        // a long analysis can.
                        let token = (args["progress"] == true)
                            .then(|| params["_meta"]["progressToken"].clone())
                            .filter(|t| !t.is_null());
                        std::thread::spawn(move || {
                            let until = std::time::Instant::now() + Duration::from_millis(ms);
                            while let Some(token) = &token {
                                let left =
                                    until.saturating_duration_since(std::time::Instant::now());
                                if left.is_zero() {
                                    break;
                                }
                                std::thread::sleep(left.min(Duration::from_millis(100)));
                                send(
                                    &out,
                                    json!({"jsonrpc": "2.0", "method": "notifications/progress", "params": {"progressToken": token, "progress": 1}}),
                                );
                            }
                            std::thread::sleep(
                                until.saturating_duration_since(std::time::Instant::now()),
                            );
                            send(&out, answer);
                        });
                        continue;
                    }
                    // Like REA, refuse a call that leaves out a required argument.
                    let missing: Vec<&str> = self
                        .tools
                        .iter()
                        .find(|t| t["name"] == name.as_str())
                        .and_then(|t| t["inputSchema"]["required"].as_array())
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .filter(|k| args.get(*k).is_none())
                        .collect();
                    if !missing.is_empty() {
                        let text = json!({"error": {"code": "invalid_request", "message": format!("The arguments for MCP tool {name} do not match its advertised input schema."), "details": {"missing": missing}}});
                        send(
                            &out,
                            reply(
                                json!({"isError": true, "content": [{"type": "text", "text": text.to_string()}]}),
                            ),
                        );
                        continue;
                    }
                    send(&out, reply(call(&name, &args)));
                }
                other => send(
                    &out,
                    json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("no method {other}")}}),
                ),
            }
        }
    }

    /// A REA shaped tool list: a few tools of each family, some carrying REA's family
    /// metadata and some not, plus test helpers.
    pub fn sample_tools() -> Vec<Value> {
        let tool = |name: &str, family: Option<&str>, props: Value, required: &[&str]| {
            let mut t = json!({
                "name": name,
                "description": format!("{} for the target. Returns an Evidence record with limitations and unknowns, which agents should cite.", name.replace('_', " ")),
                "inputSchema": {"type": "object", "properties": props, "required": required},
            });
            if let Some(f) = family {
                t["_meta"] = json!({"io.github.morluto/rea": {"family": f}});
            }
            t
        };
        let path = json!({"path": {"type": "string"}});
        vec![
            tool("echo", None, json!({"text": {"type": "string"}}), &["text"]),
            tool(
                "sleep",
                None,
                json!({"ms": {"type": "integer"}, "progress": {"type": "boolean"}}),
                &[],
            ),
            tool("exit", None, json!({}), &[]),
            tool("fail", None, json!({}), &[]),
            tool("big", None, json!({"items": {"type": "integer"}}), &[]),
            // The schemas below follow REA 7.1's own for the tools the router calls.
            tool(
                "binary_session",
                Some("native"),
                json!({"detail": {"type": "string"}}),
                &[],
            ),
            tool(
                "open_binary",
                Some("native"),
                json!({"path": {"type": "string"}, "provider_id": {"type": "string"}}),
                &["path"],
            ),
            tool(
                "inspect_artifact",
                Some("core"),
                json!({"path": {"type": "string"}, "detail": {"type": "string"}}),
                &[],
            ),
            tool(
                "search_procedures",
                None,
                json!({"pattern": {"type": "string"}, "mode": {"type": "string"}, "document": {"type": "string"}}),
                &["pattern"],
            ),
            tool(
                "procedure_pseudo_code",
                None,
                json!({"procedure": {"type": "string"}, "document": {"type": "string"}, "detail": {"type": "string"}}),
                &["procedure"],
            ),
            tool(
                "procedure_assembly",
                None,
                json!({"procedure": {"type": "string"}, "document": {"type": "string"}}),
                &["procedure"],
            ),
            tool(
                "procedure_callers",
                None,
                json!({"procedure": {"type": "string"}, "document": {"type": "string"}, "detail": {"type": "string"}}),
                &["procedure"],
            ),
            tool(
                "get_evidence_bundle",
                Some("evidence"),
                json!({"filters": {"type": "object"}, "offset": {"type": "integer"}, "limit": {"type": "integer"}, "detail": {"type": "string"}}),
                &[],
            ),
            tool(
                "analyze_javascript_application",
                Some("javascript"),
                path.clone(),
                &["path"],
            ),
            tool("compare_managed_members", None, path.clone(), &["path"]),
            tool(
                "project_android_application_graph",
                None,
                path.clone(),
                &["path"],
            ),
            tool("analyze_web_bundle", None, path, &["path"]),
        ]
    }

    /// A tool list the size of REA's full catalog: `count` tools with long descriptions
    /// and deep schemas. Used to show what the curated tools save.
    pub fn large_catalog(count: usize) -> Vec<Value> {
        let families = [
            "native",
            "dotnet",
            "javascript",
            "web",
            "android",
            "evidence",
        ];
        (0..count)
            .map(|i| {
                let family = families[i % families.len()];
                let mut props = serde_json::Map::new();
                for p in 0..24 {
                    props.insert(
                        format!("option_{p}"),
                        json!({
                            "type": "object",
                            "description": "A nested option with a long explanation of what it controls, how it interacts with the provider, what its defaults are, and which limitations apply when the provider cannot satisfy it. ".repeat(4),
                            "properties": {"mode": {"type": "string", "enum": ["summary", "complete", "raw", "page"]}, "limit": {"type": "integer"}, "offset": {"type": "integer"}},
                        }),
                    );
                }
                json!({
                    "name": format!("{family}_operation_{i}"),
                    "description": "Performs one analysis operation and returns an Evidence record. ".repeat(20),
                    "inputSchema": {"type": "object", "properties": props},
                    "_meta": {"io.github.morluto/rea": {"family": family}},
                })
            })
            .collect()
    }
}

/// The evidence id the mock gives a call, so tests can predict it.
pub fn mock_evidence_id(seed: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(seed.as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    format!("ev_{hex}")
}

fn text_result(text: &str) -> Value {
    json!({"content": [{"type": "text", "text": text}]})
}

fn call(name: &str, args: &Value) -> Value {
    match name {
        "echo" => text_result(args["text"].as_str().unwrap_or("")),
        "fail" => json!({
            "isError": true,
            "content": [{"type": "text", "text": "{\"error\": {\"message\": \"provider unavailable\", \"retry_class\": \"change_first\"}}"}],
        }),
        "big" => {
            let items = args["items"].as_u64().unwrap_or(2000);
            let rows: Vec<Value> = (0..items)
                .map(|i| json!({"address": format!("0x{:x}", 0x1400_0000u64 + i * 16), "name": format!("sub_{i:x}"), "note": "a long field that makes the payload large"}))
                .collect();
            let evidence_id = mock_evidence_id("big");
            json!({
                "content": [{"type": "text", "text": format!("{} rows", rows.len())}],
                "structuredContent": {"evidence_id": evidence_id, "normalized_result": {"rows": rows}},
            })
        }
        _ => {
            let evidence_id = mock_evidence_id(&format!("{name}:{args}"));
            json!({
                "content": [{"type": "text", "text": format!("{name} done")}],
                "structuredContent": {
                    "evidence_id": evidence_id,
                    "normalized_result": {"tool": name, "arguments": args},
                },
            })
        }
    }
}
