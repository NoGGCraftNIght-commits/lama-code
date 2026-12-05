//! Built-in tools the model can call, all behind the safeguard.

use crate::safeguard::{self, Verdict};
use crate::store::Chat;
use crate::App;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::Duration;
use tauri::{AppHandle, Emitter};

const OUT_CAP: usize = 30_000;

pub fn builtin() -> Vec<Value> {
    let f = |name: &str, desc: &str, props: Value, req: &[&str]| {
        json!({"type": "function", "function": {"name": name, "description": desc,
            "parameters": {"type": "object", "properties": props, "required": req}}})
    };
    vec![
        f("run_command", "Run a shell command in the workspace folder. Unsafe commands need the user's approval.",
          json!({"command": {"type": "string", "description": "The command line"}}), &["command"]),
        f("read_file", "Read a text file inside the workspace.", json!({"path": {"type": "string"}}), &["path"]),
        f("write_file", "Create or overwrite a file inside the workspace with the full new content.",
          json!({"path": {"type": "string"}, "content": {"type": "string"}}), &["path", "content"]),
        f("list_dir", "List a directory inside the workspace.", json!({"path": {"type": "string", "description": "Relative path, '.' for the workspace root"}}), &["path"]),
        f("web_search", "Search the internet. Returns titles, URLs and snippets.", json!({"query": {"type": "string"}}), &["query"]),
        f("web_fetch", "Download a web page and return its text.", json!({"url": {"type": "string"}}), &["url"]),
    ]
}

fn cap(mut s: String) -> String {
    if s.len() > OUT_CAP {
        let mut i = OUT_CAP;
        while !s.is_char_boundary(i) {
            i -= 1;
        }
        s.truncate(i);
        s.push_str("\n…[output truncated]");
    }
    s
}

/// Ask the user in the UI. Returns "once" | "chat" | "deny".
pub async fn ask(app: &App, h: &AppHandle, chat: &str, title: &str, detail: &str, danger: bool, allow_chat: bool) -> String {
    let id = app.next_perm.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.pending.lock().unwrap().insert(id, (chat.to_string(), tx));
    let _ = h.emit("agent", json!({"chat": chat, "kind": "permission", "id": id, "title": title,
        "detail": detail, "danger": danger, "allow_chat": allow_chat}));
    rx.await.unwrap_or_else(|_| "deny".into())
}

fn arg<'a>(a: &'a Value, k: &str) -> &'a str {
    a.get(k).and_then(Value::as_str).unwrap_or("")
}

fn workspace(chat: &Chat) -> Result<PathBuf, String> {
    chat.workspace.as_ref().map(PathBuf::from).ok_or_else(|| "Error: no workspace folder selected for this chat. Ask the user to pick one.".into())
}

pub async fn execute(app: &App, h: &AppHandle, chat: &mut Chat, name: &str, args: &Value) -> String {
    let r = match name {
        "run_command" => run_command(app, h, chat, arg(args, "command")).await,
        "read_file" => read_file(chat, arg(args, "path")),
        "write_file" => write_file(app, h, chat, arg(args, "path"), arg(args, "content")).await,
        "list_dir" => list_dir(chat, arg(args, "path")),
        "web_search" => web_search(app, arg(args, "query")).await,
        "web_fetch" => web_fetch(app, h, chat, arg(args, "url")).await,
        n if n.starts_with("mcp__") => mcp_tool(app, h, chat, n, args).await,
        n => Err(format!("unknown tool `{n}`")),
    };
    cap(r.unwrap_or_else(|e| if e.starts_with("Error") { e } else { format!("Error: {e}") }))
}

async fn run_command(app: &App, h: &AppHandle, chat: &mut Chat, cmd: &str) -> Result<String, String> {
    let ws = workspace(chat)?;
    if cmd.trim().is_empty() {
        return Err("empty command".into());
    }
    let prog = cmd.split_whitespace().next().unwrap_or("").to_string();
    let verdict = safeguard::check_command(cmd, &ws);
    let pre_ok = chat.allowed.iter().any(|a| a == cmd)
        || (matches!(&verdict, Verdict::Ask(r) if r.contains("allowlist")) && chat.allowed.iter().any(|a| a == &format!("prog:{prog}")));
    let (reason, danger) = match &verdict {
        Verdict::Allow => (String::new(), false),
        Verdict::Ask(r) => (r.clone(), false),
        Verdict::Danger(r) => (r.clone(), true),
    };
    if verdict != Verdict::Allow && !(pre_ok && !danger) {
        let d = ask(app, h, &chat.id, &format!("Befehl ausführen? ({reason})"), cmd, danger, !danger).await;
        match d.as_str() {
            "once" => {}
            "chat" => chat.allowed.push(if matches!(verdict, Verdict::Ask(ref r) if r.contains("allowlist")) { format!("prog:{prog}") } else { cmd.to_string() }),
            _ => return Err("the user denied this command. Do not retry it; ask what to do instead.".into()),
        }
    }
    #[cfg(windows)]
    let mut c = {
        let mut c = tokio::process::Command::new("cmd");
        c.arg("/C").raw_arg(cmd);
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        c
    };
    #[cfg(not(windows))]
    let mut c = {
        let mut c = tokio::process::Command::new("sh");
        c.arg("-c").arg(cmd);
        c
    };
    c.current_dir(&ws).stdin(std::process::Stdio::null()).kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(300), c.output())
        .await
        .map_err(|_| "command timed out after 300 s".to_string())?
        .map_err(|e| e.to_string())?;
    let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
    let err = String::from_utf8_lossy(&out.stderr);
    if !err.trim().is_empty() {
        s.push_str("\n[stderr]\n");
        s.push_str(&err);
    }
    s.push_str(&format!("\n[exit code {}]", out.status.code().unwrap_or(-1)));
    Ok(s)
}

fn read_file(chat: &Chat, p: &str) -> Result<String, String> {
    let path = safeguard::resolve(&workspace(chat)?, p)?;
    let b = std::fs::read(&path).map_err(|e| e.to_string())?;
    if b.iter().take(4096).any(|&c| c == 0) {
        return Err("binary file".into());
    }
    Ok(String::from_utf8_lossy(&b).into_owned())
}

async fn write_file(app: &App, h: &AppHandle, chat: &mut Chat, p: &str, content: &str) -> Result<String, String> {
    let path = safeguard::resolve(&workspace(chat)?, p)?;
    if !chat.allow_writes {
        let exists = if path.exists() { "überschreiben" } else { "erstellen" };
        let preview: String = content.chars().take(4000).collect();
        let d = ask(app, h, &chat.id, &format!("Datei {exists}: {}", path.display()), &preview, false, true).await;
        match d.as_str() {
            "once" => {}
            "chat" => chat.allow_writes = true,
            _ => return Err("the user denied writing this file.".into()),
        }
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, content).map_err(|e| e.to_string())?;
    Ok(format!("wrote {} bytes to {}", content.len(), path.display()))
}

fn list_dir(chat: &Chat, p: &str) -> Result<String, String> {
    let path = safeguard::resolve(&workspace(chat)?, if p.is_empty() { "." } else { p })?;
    let mut v: Vec<String> = std::fs::read_dir(&path)
        .map_err(|e| e.to_string())?
        .flatten()
        .map(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            if e.path().is_dir() { n + "/" } else { n }
        })
        .collect();
    v.sort();
    v.truncate(1000);
    Ok(v.join("\n"))
}

async fn web_search(app: &App, q: &str) -> Result<String, String> {
    let html = app
        .http
        .post("https://html.duckduckgo.com/html/")
        .form(&[("q", q)])
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| e.to_string())?
        .text()
        .await
        .map_err(|e| e.to_string())?;
    let doc = scraper::Html::parse_document(&html);
    let res = scraper::Selector::parse(".result").unwrap();
    let a = scraper::Selector::parse("a.result__a").unwrap();
    let sn = scraper::Selector::parse(".result__snippet").unwrap();
    let mut out = vec![];
    for r in doc.select(&res).take(8) {
        let Some(link) = r.select(&a).next() else { continue };
        let href = link.value().attr("href").unwrap_or("");
        // DuckDuckGo wraps links as //duckduckgo.com/l/?uddg=<real url>
        let url = reqwest::Url::parse(&format!("https:{href}"))
            .ok()
            .and_then(|u| u.query_pairs().find(|(k, _)| k == "uddg").map(|(_, v)| v.into_owned()))
            .unwrap_or_else(|| href.to_string());
        let title: String = link.text().collect();
        let snippet: String = r.select(&sn).next().map(|s| s.text().collect()).unwrap_or_default();
        out.push(format!("{}\n{}\n{}", title.trim(), url, snippet.trim()));
    }
    if out.is_empty() { Ok("no results".into()) } else { Ok(out.join("\n\n")) }
}

async fn web_fetch(app: &App, h: &AppHandle, chat: &mut Chat, url: &str) -> Result<String, String> {
    let u = reqwest::Url::parse(url).map_err(|e| e.to_string())?;
    if !matches!(u.scheme(), "http" | "https") {
        return Err("only http and https URLs".into());
    }
    let host = u.host_str().unwrap_or("").to_string();
    let key = format!("host:{host}");
    if safeguard::is_private_host(&host) && !chat.allowed.contains(&key) {
        match ask(app, h, &chat.id, "Zugriff auf lokales Netzwerk?", url, false, true).await.as_str() {
            "once" => {}
            "chat" => chat.allowed.push(key),
            _ => return Err("the user denied this request.".into()),
        }
    }
    let r = app.http.get(u).timeout(Duration::from_secs(30)).send().await.map_err(|e| e.to_string())?;
    let html = r.headers().get("content-type").and_then(|v| v.to_str().ok()).is_some_and(|c| c.contains("html"));
    let body = r.bytes().await.map_err(|e| e.to_string())?;
    let body = &body[..body.len().min(3_000_000)];
    Ok(if html { html2text::from_read(body, 100) } else { String::from_utf8_lossy(body).into_owned() })
}

async fn mcp_tool(app: &App, h: &AppHandle, chat: &mut Chat, name: &str, args: &Value) -> Result<String, String> {
    let Some((server, tool)) = app.mcp.read().await.lookup(name) else {
        return Err(format!("MCP tool `{name}` is not connected"));
    };
    if !chat.allowed.iter().any(|a| a == name) {
        let detail = serde_json::to_string_pretty(args).unwrap_or_default();
        match ask(app, h, &chat.id, &format!("MCP-Tool ausführen: {name}"), &detail, false, true).await.as_str() {
            "once" => {}
            "chat" => chat.allowed.push(name.to_string()),
            _ => return Err("the user denied this tool call.".into()),
        }
    }
    Ok(crate::mcp::call(&server, &tool, args.clone()).await)
}
