//! Minimal MCP client: stdio and streamable HTTP transports, tools only.

use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{oneshot, Mutex};

type Pending = Arc<std::sync::Mutex<HashMap<u64, oneshot::Sender<Value>>>>;

enum Conn {
    Stdio { stdin: Mutex<ChildStdin>, pending: Pending, _child: Child },
    Http { url: String, headers: Vec<(String, String)>, session: std::sync::Mutex<Option<String>>, http: reqwest::Client },
}

pub struct Server {
    conn: Conn,
    next: AtomicU64,
    pub tools: Vec<Value>,
}

#[derive(Serialize, Clone)]
pub struct Status {
    pub name: String,
    pub source: String,
    pub ok: bool,
    pub error: String,
    pub tools: Vec<String>,
}

#[derive(Default)]
pub struct Manager {
    servers: HashMap<String, Arc<Server>>,
    /// exposed tool name -> (server, original tool name)
    index: HashMap<String, (String, String)>,
    pub status: Vec<Status>,
}

pub fn shell_command(program: &str) -> Command {
    #[cfg(windows)]
    {
        let mut c = Command::new("cmd");
        c.arg("/C").arg(program);
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        c
    }
    #[cfg(not(windows))]
    {
        Command::new(program)
    }
}

fn str_map(v: Option<&Value>) -> Vec<(String, String)> {
    v.and_then(Value::as_object)
        .map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect())
        .unwrap_or_default()
}

fn sanitize(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect()
}

impl Server {
    async fn connect(cfg: &Value, http: reqwest::Client) -> Result<Server, String> {
        let kind = cfg.get("type").and_then(Value::as_str).unwrap_or("");
        let conn = if let Some(cmd) = cfg.get("command").and_then(Value::as_str) {
            let mut c = shell_command(cmd);
            if let Some(args) = cfg.get("args").and_then(Value::as_array) {
                c.args(args.iter().filter_map(Value::as_str));
            }
            c.envs(str_map(cfg.get("env")));
            c.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).kill_on_drop(true);
            let mut child = c.spawn().map_err(|e| format!("spawn `{cmd}`: {e}"))?;
            let stdin = child.stdin.take().unwrap();
            let stdout = child.stdout.take().unwrap();
            let pending: Pending = Default::default();
            let p2 = pending.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
                    if let Some(id) = v.get("id").and_then(Value::as_u64) {
                        if let Some(tx) = p2.lock().unwrap().remove(&id) {
                            let _ = tx.send(v);
                        }
                    }
                }
            });
            Conn::Stdio { stdin: Mutex::new(stdin), pending, _child: child }
        } else if let Some(url) = cfg.get("url").and_then(Value::as_str) {
            if kind == "sse" {
                return Err("legacy SSE transport is not supported, use streamable HTTP".into());
            }
            Conn::Http { url: url.into(), headers: str_map(cfg.get("headers")), session: Default::default(), http }
        } else {
            return Err("server needs `command` or `url`".into());
        };
        let mut s = Server { conn, next: AtomicU64::new(1), tools: vec![] };
        s.request(
            "initialize",
            json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "lama-code", "version": env!("CARGO_PKG_VERSION")}}),
            Duration::from_secs(30),
        )
        .await?;
        s.notify("notifications/initialized").await?;
        let r = s.request("tools/list", json!({}), Duration::from_secs(30)).await?;
        s.tools = r.get("tools").and_then(Value::as_array).cloned().unwrap_or_default();
        Ok(s)
    }

    async fn notify(&self, method: &str) -> Result<(), String> {
        let msg = json!({"jsonrpc": "2.0", "method": method});
        match &self.conn {
            Conn::Stdio { stdin, .. } => write_line(stdin, &msg).await,
            Conn::Http { .. } => self.post(&msg).await.map(|_| ()),
        }
    }

    pub async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let resp = match &self.conn {
            Conn::Stdio { stdin, pending, .. } => {
                let (tx, rx) = oneshot::channel();
                pending.lock().unwrap().insert(id, tx);
                write_line(stdin, &msg).await?;
                let r = tokio::time::timeout(timeout, rx).await;
                pending.lock().unwrap().remove(&id);
                r.map_err(|_| format!("MCP `{method}` timed out"))?.map_err(|_| "MCP server exited".to_string())?
            }
            Conn::Http { .. } => tokio::time::timeout(timeout, self.post(&msg))
                .await
                .map_err(|_| format!("MCP `{method}` timed out"))??
                .ok_or("empty MCP response")?,
        };
        if let Some(e) = resp.get("error") {
            return Err(format!("MCP error: {e}"));
        }
        Ok(resp.get("result").cloned().unwrap_or(Value::Null))
    }

    async fn post(&self, msg: &Value) -> Result<Option<Value>, String> {
        let Conn::Http { url, headers, session, http } = &self.conn else { unreachable!() };
        let mut req = http.post(url).header("Accept", "application/json, text/event-stream").json(msg);
        for (k, v) in headers {
            req = req.header(k, v);
        }
        if let Some(s) = session.lock().unwrap().clone() {
            req = req.header("Mcp-Session-Id", s);
        }
        let r = req.send().await.map_err(|e| e.to_string())?;
        if let Some(s) = r.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()) {
            *session.lock().unwrap() = Some(s.to_string());
        }
        if !r.status().is_success() {
            return Err(format!("HTTP {}", r.status()));
        }
        let sse = r.headers().get("content-type").and_then(|v| v.to_str().ok()).is_some_and(|c| c.contains("event-stream"));
        let body = r.text().await.map_err(|e| e.to_string())?;
        let id = msg.get("id");
        if sse {
            // shortcut: reads the whole SSE body; fine for request/response, upgrade for long streams.
            Ok(body
                .lines()
                .filter_map(|l| l.strip_prefix("data:"))
                .filter_map(|d| serde_json::from_str::<Value>(d.trim()).ok())
                .find(|v| v.get("id") == id))
        } else {
            Ok(serde_json::from_str(&body).ok())
        }
    }
}

async fn write_line(stdin: &Mutex<ChildStdin>, msg: &Value) -> Result<(), String> {
    let mut line = serde_json::to_vec(msg).unwrap();
    line.push(b'\n');
    let mut w = stdin.lock().await;
    w.write_all(&line).await.map_err(|e| e.to_string())?;
    w.flush().await.map_err(|e| e.to_string())
}

impl Manager {
    /// Connect all servers in parallel. `configs`: (name, source label, config).
    pub async fn start(configs: Vec<(String, String, Value)>, http: reqwest::Client) -> Manager {
        let futs = configs.into_iter().map(|(name, source, cfg)| {
            let http = http.clone();
            async move {
                let r = if cfg.get("disabled").and_then(Value::as_bool) == Some(true) {
                    Err("disabled".to_string())
                } else {
                    Server::connect(&cfg, http).await
                };
                (name, source, r)
            }
        });
        let mut m = Manager::default();
        for (name, source, r) in futures_util::future::join_all(futs).await {
            match r {
                Ok(s) => {
                    let mut tools = vec![];
                    for t in &s.tools {
                        let Some(tn) = t.get("name").and_then(Value::as_str) else { continue };
                        let full = format!("mcp__{}__{}", sanitize(&name), sanitize(tn));
                        m.index.insert(full.clone(), (name.clone(), tn.to_string()));
                        tools.push(full);
                    }
                    m.status.push(Status { name: name.clone(), source, ok: true, error: String::new(), tools });
                    m.servers.insert(name, Arc::new(s));
                }
                Err(error) => m.status.push(Status { name, source, ok: false, error, tools: vec![] }),
            }
        }
        m
    }

    /// Tools in Ollama's function-calling format.
    pub fn ollama_tools(&self) -> Vec<Value> {
        let mut out = vec![];
        for (full, (server, tool)) in &self.index {
            let Some(t) = self.servers[server].tools.iter().find(|t| t["name"] == tool.as_str()) else { continue };
            out.push(json!({"type": "function", "function": {
                "name": full,
                "description": t.get("description").cloned().unwrap_or(json!("")),
                "parameters": t.get("inputSchema").cloned().unwrap_or(json!({"type": "object", "properties": {}})),
            }}));
        }
        out
    }

    pub fn lookup(&self, full: &str) -> Option<(Arc<Server>, String)> {
        let (s, t) = self.index.get(full)?;
        Some((self.servers.get(s)?.clone(), t.clone()))
    }
}

/// Call a tool and flatten its content blocks to text.
pub async fn call(server: &Server, tool: &str, args: Value) -> String {
    match server.request("tools/call", json!({"name": tool, "arguments": args}), Duration::from_secs(300)).await {
        Err(e) => format!("Error: {e}"),
        Ok(r) => {
            let text: Vec<String> = r
                .get("content")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .map(|c| c.get("text").and_then(Value::as_str).map(String::from).unwrap_or_else(|| c.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let t = text.join("\n");
            if r.get("isError").and_then(Value::as_bool) == Some(true) { format!("Error: {t}") } else { t }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use serde_json::json;

    /// Talks to a tiny stdio MCP server written in Python (skipped without python3).
    #[tokio::test]
    async fn stdio_roundtrip() {
        if std::process::Command::new("python3").arg("--version").output().is_err() {
            return;
        }
        let script = r#"
import sys, json
for line in sys.stdin:
    m = json.loads(line)
    if "id" not in m: continue
    r = {"initialize": {"protocolVersion": "2025-06-18", "capabilities": {}, "serverInfo": {"name": "t"}},
         "tools/list": {"tools": [{"name": "echo", "description": "Echo", "inputSchema": {"type": "object"}}]},
         "tools/call": {"content": [{"type": "text", "text": "hi " + m.get("params", {}).get("arguments", {}).get("x", "")}]}}[m["method"]]
    print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": r}), flush=True)
"#;
        let cfg = json!({"command": "python3", "args": ["-c", script]});
        let m = super::Manager::start(vec![("test srv".into(), "test".into(), cfg)], reqwest::Client::new()).await;
        assert!(m.status[0].ok, "{}", m.status[0].error);
        assert_eq!(m.ollama_tools().len(), 1);
        let (srv, tool) = m.lookup("mcp__test_srv__echo").unwrap();
        assert_eq!(super::call(&srv, &tool, json!({"x": "lama"})).await, "hi lama");
    }
}
