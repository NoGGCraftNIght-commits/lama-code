//! Built-in tools the model can call, all behind the safeguard.

use crate::safeguard::{self, Verdict};
use crate::store::{Chat, Checkpoint};
use crate::App;
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Full outputs are kept up to this size; the prompt sees a shortened version (see agent::to_prompt).
const KEEP_CAP: usize = 200_000;

#[derive(Default)]
pub struct Out {
    pub text: String,
    /// Unified diff for the UI (never sent to the model).
    pub diff: Option<String>,
    /// PNG screenshot, base64.
    pub image: Option<String>,
}

impl From<String> for Out {
    fn from(text: String) -> Self {
        Out { text, ..Default::default() }
    }
}

pub struct Ctx<'a> {
    pub app: &'a App,
    pub chat: &'a mut Chat,
    /// Plan mode or sub-agent: read-only tools, never asks.
    pub read_only: bool,
    /// Files changed in the current task, for undo.
    pub cp: &'a mut Checkpoint,
}

fn f(name: &str, desc: &str, props: Value, req: &[&str]) -> Value {
    json!({"type": "function", "function": {"name": name, "description": desc,
        "parameters": {"type": "object", "properties": props, "required": req}}})
}

/// Tool definitions. `read_only`: plan mode / sub-agents. `sub`: no spawn_agent (one level only).
pub fn defs(read_only: bool, sub: bool) -> Vec<Value> {
    let s = |d: &str| json!({"type": "string", "description": d});
    let mut v = vec![
        f("run_command", "Run a shell command in the workspace. Unsafe commands need the user's approval.", json!({"command": s("The command line")}), &["command"]),
        f("read_file", "Read a text file in the workspace. Optional 1-based line range.", json!({"path": s("Relative path"), "start": {"type": "integer"}, "end": {"type": "integer"}}), &["path"]),
        f("list_dir", "List a directory in the workspace.", json!({"path": s("Relative path, '.' for the root")}), &["path"]),
        f("check", "Type-check / lint the project (cargo check, tsc, ruff, go vet …) and return only errors and warnings. Much cheaper than a full build.", json!({}), &[]),
        f("read_output", "Read lines of an earlier tool output that was shortened in your context.", json!({"id": {"type": "integer"}, "start": {"type": "integer"}, "end": {"type": "integer"}}), &["id"]),
        f("web_search", "Search the internet. Returns titles, URLs and snippets.", json!({"query": s("Search query")}), &["query"]),
        f("web_fetch", "Download a web page and return its text.", json!({"url": s("http(s) URL")}), &["url"]),
        f("todo_write", "Replace your task list shown to the user. Use it for tasks with 3+ steps.", json!({"items": {"type": "array", "items": {"type": "object", "properties": {"text": s("step"), "status": s("pending | in_progress | done")}}}}), &["items"]),
        f("browser_open", "Open a URL or an HTML file of the workspace in a Firefox test browser.", json!({"url": s("URL or relative path to an .html file")}), &["url"]),
        f("browser_screenshot", "Take a screenshot of the test browser and look at it.", json!({}), &[]),
        f("browser_click", "Click the first element matching a CSS selector in the test browser.", json!({"selector": s("CSS selector")}), &["selector"]),
        f("browser_eval", "Run JavaScript in the test browser page and return the result (e.g. errors, DOM state).", json!({"script": s("JS expression")}), &["script"]),
    ];
    if !read_only {
        v.extend([
            f("edit_file", "Replace an exact text in a file. old_string must occur exactly once unless replace_all is true.", json!({"path": s("Relative path"), "old_string": s("Exact text to replace"), "new_string": s("New text"), "replace_all": {"type": "boolean"}}), &["path", "old_string", "new_string"]),
            f("write_file", "Overwrite a file with new full content (prefer edit_file for small changes).", json!({"path": s("Relative path"), "content": s("Full file content")}), &["path", "content"]),
            f("create_file", "Create a NEW file (fails if it exists). You may later delete files you created.", json!({"path": s("Relative path"), "content": s("File content")}), &["path", "content"]),
            f("delete_file", "Delete a file. Works without asking only for files you created yourself.", json!({"path": s("Relative path")}), &["path"]),
        ]);
    }
    if !sub {
        v.push(f("spawn_agent", "Start a helper agent on a small model for a self-contained read-only sub-task (research, finding code, summarising files). Several calls in one turn run in parallel. Returns its report.", json!({"task": s("Complete task description"), "model": s("Optional Ollama model")}), &["task"]));
    }
    v
}

/// Ask the user in the UI. Returns "once" | "chat" | "deny".
pub async fn ask(app: &App, chat: &str, title: &str, detail: &str, diff: Option<&str>, danger: bool, allow_chat: bool) -> String {
    let id = app.next_perm.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.pending.lock().unwrap().insert(id, (chat.to_string(), tx));
    (app.emit)("agent", json!({"chat": chat, "kind": "permission", "id": id, "title": title,
        "detail": detail, "diff": diff, "danger": danger, "allow_chat": allow_chat}));
    let r = rx.await.unwrap_or_else(|_| "deny".into());
    app.pending.lock().unwrap().remove(&id);
    r
}

fn arg<'a>(a: &'a Value, k: &str) -> &'a str {
    a.get(k).and_then(Value::as_str).unwrap_or("")
}

fn workspace(chat: &Chat) -> Result<PathBuf, String> {
    chat.workspace.as_ref().map(PathBuf::from).ok_or_else(|| "no workspace folder selected for this chat. Ask the user to pick one.".into())
}

fn cap(mut s: String) -> String {
    if s.len() > KEEP_CAP {
        let mut i = KEEP_CAP;
        while !s.is_char_boundary(i) {
            i -= 1;
        }
        s.truncate(i);
        s.push_str("\n…[output truncated]");
    }
    s
}

pub fn diff(old: &str, new: &str, path: &str) -> String {
    similar::TextDiff::from_lines(old, new).unified_diff().context_radius(3).header(path, path).to_string()
}

pub async fn execute(cx: &mut Ctx<'_>, name: &str, args: &Value) -> Out {
    let r: Result<Out, String> = match name {
        "run_command" => run_command(cx, arg(args, "command")).await.map(Out::from),
        "read_file" => read_file(cx.chat, arg(args, "path"), args.get("start").and_then(Value::as_u64), args.get("end").and_then(Value::as_u64)).map(Out::from),
        "list_dir" => list_dir(cx.chat, arg(args, "path")).map(Out::from),
        "check" => check(cx).await.map(Out::from),
        "read_output" => read_output(cx.chat, args).map(Out::from),
        "web_search" => web_search(cx.app, arg(args, "query")).await.map(Out::from),
        "web_fetch" => web_fetch(cx, arg(args, "url")).await.map(Out::from),
        "todo_write" => {
            cx.chat.todos = args.get("items").cloned().unwrap_or(json!([]));
            (cx.app.emit)("agent", json!({"chat": cx.chat.id, "kind": "todos", "items": cx.chat.todos}));
            Ok(Out::from("Task list updated.".to_string()))
        }
        "edit_file" if !cx.read_only => edit_file(cx, args).await,
        "write_file" if !cx.read_only => write_file(cx, arg(args, "path"), arg(args, "content"), false).await,
        "create_file" if !cx.read_only => write_file(cx, arg(args, "path"), arg(args, "content"), true).await,
        "delete_file" if !cx.read_only => delete_file(cx, arg(args, "path")).await.map(Out::from),
        n if n.starts_with("browser_") => crate::browser::tool(cx, n, args).await,
        n if n.starts_with("mcp__") && !cx.read_only => mcp_tool(cx, n, args).await.map(Out::from),
        n => Err(format!("tool `{n}` is not available here")),
    };
    match r {
        Ok(mut o) => {
            o.text = cap(o.text);
            o
        }
        Err(e) => Out::from(format!("Error: {e}")),
    }
}

/// May this chat run `cmd` without asking? Returns None to run, Some((reason, danger)) to ask.
fn needs_ask(chat: &Chat, cmd: &str, ws: &Path) -> Option<(String, bool)> {
    if chat.mode == "auto" {
        return safeguard::hard_block(cmd).map(|r| (r, true));
    }
    let prog = cmd.split_whitespace().next().unwrap_or("");
    match safeguard::check_command(cmd, ws) {
        Verdict::Allow => None,
        Verdict::Ask(r) => {
            let ok = chat.allowed.iter().any(|a| a == cmd) || (r.contains("allowlist") && chat.allowed.iter().any(|a| *a == format!("prog:{prog}")));
            (!ok).then_some((r, false))
        }
        Verdict::Danger(r) => Some((r, true)),
    }
}

async fn run_command(cx: &mut Ctx<'_>, cmd: &str) -> Result<String, String> {
    let ws = workspace(cx.chat)?;
    if cmd.trim().is_empty() {
        return Err("empty command".into());
    }
    if cx.read_only {
        if safeguard::check_command(cmd, &ws) != Verdict::Allow {
            return Err("read-only mode: only safe read commands (ls, cat, grep, git status …) are allowed".into());
        }
    } else if let Some((reason, danger)) = needs_ask(cx.chat, cmd, &ws) {
        let d = ask(cx.app, &cx.chat.id, &format!("Befehl ausführen? ({reason})"), cmd, None, danger, !danger).await;
        match d.as_str() {
            "once" => {}
            "chat" => {
                let prog = cmd.split_whitespace().next().unwrap_or("");
                let allowlist = matches!(safeguard::check_command(cmd, &ws), Verdict::Ask(ref r) if r.contains("allowlist"));
                cx.chat.allowed.push(if allowlist { format!("prog:{prog}") } else { cmd.to_string() });
            }
            _ => return Err("the user denied this command. Do not retry it; ask what to do instead.".into()),
        }
    }
    run_process(cmd, &ws, Duration::from_secs(600)).await
}

/// Kills the whole process group if the command is cancelled or times out.
struct Group {
    pid: Option<u32>,
}
impl Drop for Group {
    fn drop(&mut self) {
        let Some(pid) = self.pid else { return };
        #[cfg(unix)]
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
        #[cfg(windows)]
        {
            let _ = std::process::Command::new("taskkill").args(["/T", "/F", "/PID", &pid.to_string()]).output();
        }
    }
}

pub async fn run_process(cmd: &str, cwd: &Path, timeout: Duration) -> Result<String, String> {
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
        c.arg("-c").arg(cmd).process_group(0);
        c
    };
    c.current_dir(cwd).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).kill_on_drop(true);
    let child = c.spawn().map_err(|e| e.to_string())?;
    let mut guard = Group { pid: child.id() };
    let out = tokio::time::timeout(timeout, child.wait_with_output()).await.map_err(|_| format!("command timed out after {} s", timeout.as_secs()))?.map_err(|e| e.to_string())?;
    guard.pid = None; // finished normally: leave background jobs alone
    let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
    let err = String::from_utf8_lossy(&out.stderr);
    if !err.trim().is_empty() {
        s.push_str("\n[stderr]\n");
        s.push_str(&err);
    }
    s.push_str(&format!("\n[exit code {}]", out.status.code().unwrap_or(-1)));
    Ok(s)
}

fn read_file(chat: &Chat, p: &str, start: Option<u64>, end: Option<u64>) -> Result<String, String> {
    let path = safeguard::resolve(&workspace(chat)?, p)?;
    let b = std::fs::read(&path).map_err(|e| e.to_string())?;
    if b.iter().take(4096).any(|&c| c == 0) {
        return Err("binary file".into());
    }
    let text = String::from_utf8_lossy(&b);
    if start.is_none() && end.is_none() {
        return Ok(text.into_owned());
    }
    let (s, e) = (start.unwrap_or(1).max(1) as usize, end.unwrap_or(u64::MAX) as usize);
    Ok(text.lines().enumerate().filter(|(i, _)| *i + 1 >= s && *i < e).map(|(i, l)| format!("{:>5}  {l}", i + 1)).collect::<Vec<_>>().join("\n"))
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

fn read_output(chat: &Chat, a: &Value) -> Result<String, String> {
    let id = a.get("id").and_then(Value::as_u64).ok_or("id missing")? as usize;
    let m = chat.messages.get(id).filter(|m| m["role"] == "tool").ok_or("no tool output with this id")?;
    let text = m["content"].as_str().unwrap_or("");
    let s = a.get("start").and_then(Value::as_u64).unwrap_or(1).max(1) as usize;
    let e = a.get("end").and_then(Value::as_u64).map(|e| e as usize).unwrap_or(s + 199).min(s + 399);
    Ok(text.lines().enumerate().filter(|(i, _)| *i + 1 >= s && *i < e).map(|(i, l)| format!("{:>5}  {l}", i + 1)).collect::<Vec<_>>().join("\n"))
}

// ---------- files: created-by-AI ledger + checkpoints ----------

fn ledger_path(ws: &Path) -> PathBuf {
    ws.join(".lama").join("created.json")
}

fn created(ws: &Path) -> Vec<String> {
    std::fs::read(ledger_path(ws)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn set_created(ws: &Path, list: &[String]) {
    let p = ledger_path(ws);
    let _ = std::fs::create_dir_all(p.parent().unwrap());
    let _ = std::fs::write(p, serde_json::to_vec_pretty(list).unwrap());
}

fn rel(ws: &Path, p: &Path) -> String {
    let ws = ws.canonicalize().unwrap_or_else(|_| ws.to_path_buf());
    p.strip_prefix(&ws).unwrap_or(p).to_string_lossy().replace('\\', "/")
}

/// Remember the original content before the first change in this task.
fn snapshot(cp: &mut Checkpoint, path: &Path) {
    let key = path.to_string_lossy().into_owned();
    if cp.iter().any(|(p, _)| *p == key) {
        return;
    }
    let orig = std::fs::read(path).ok().filter(|b| b.len() < 5_000_000).map(|b| B64.encode(b));
    cp.push((key, orig));
}

/// Restore every file of a checkpoint. Returns a short report.
pub fn restore(cp: &Checkpoint) -> String {
    let mut n = 0;
    for (p, orig) in cp.iter().rev() {
        let ok = match orig {
            Some(b) => B64.decode(b).ok().and_then(|d| std::fs::write(p, d).ok()).is_some(),
            None => std::fs::remove_file(p).is_ok() || !Path::new(p).exists(),
        };
        n += ok as usize;
    }
    format!("{n} von {} Dateien wiederhergestellt.", cp.len())
}

async fn approve_write(cx: &mut Ctx<'_>, title: &str, d: &str) -> Result<(), String> {
    if cx.chat.mode == "auto" || cx.chat.allow_writes {
        return Ok(());
    }
    match ask(cx.app, &cx.chat.id, title, "", Some(d), false, true).await.as_str() {
        "once" => Ok(()),
        "chat" => {
            cx.chat.allow_writes = true;
            Ok(())
        }
        _ => Err("the user denied this change.".into()),
    }
}

async fn write_file(cx: &mut Ctx<'_>, p: &str, content: &str, create: bool) -> Result<Out, String> {
    let ws = workspace(cx.chat)?;
    let path = safeguard::resolve(&ws, p)?;
    let exists = path.exists();
    if create && exists {
        return Err(format!("{p} already exists; use edit_file or write_file"));
    }
    let old = if exists { std::fs::read_to_string(&path).map_err(|e| format!("cannot read existing file: {e}"))? } else { String::new() };
    let d = diff(&old, content, &rel(&ws, &path));
    approve_write(cx, &format!("Datei {}: {}", if exists { "ändern" } else { "erstellen" }, rel(&ws, &path)), &d).await?;
    snapshot(cx.cp, &path);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, content).map_err(|e| e.to_string())?;
    if !exists {
        let mut c = created(&ws);
        c.push(rel(&ws, &path));
        set_created(&ws, &c);
    }
    Ok(Out { text: format!("{} {} ({} bytes)", if exists { "updated" } else { "created" }, rel(&ws, &path), content.len()), diff: Some(d), image: None })
}

async fn edit_file(cx: &mut Ctx<'_>, a: &Value) -> Result<Out, String> {
    let ws = workspace(cx.chat)?;
    let p = arg(a, "path");
    let (old_s, new_s) = (arg(a, "old_string"), arg(a, "new_string"));
    let path = safeguard::resolve(&ws, p)?;
    let old = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    if old_s.is_empty() {
        return Err("old_string is empty".into());
    }
    let count = old.matches(old_s).count();
    let all = a.get("replace_all").and_then(Value::as_bool).unwrap_or(false);
    if count == 0 {
        return Err("old_string not found; read the file again and copy the text exactly".into());
    }
    if count > 1 && !all {
        return Err(format!("old_string occurs {count} times; add more context or set replace_all"));
    }
    let new = if all { old.replace(old_s, new_s) } else { old.replacen(old_s, new_s, 1) };
    let d = diff(&old, &new, &rel(&ws, &path));
    approve_write(cx, &format!("Datei ändern: {}", rel(&ws, &path)), &d).await?;
    snapshot(cx.cp, &path);
    std::fs::write(&path, &new).map_err(|e| e.to_string())?;
    Ok(Out { text: format!("edited {}", rel(&ws, &path)), diff: Some(d), image: None })
}

async fn delete_file(cx: &mut Ctx<'_>, p: &str) -> Result<String, String> {
    let ws = workspace(cx.chat)?;
    let path = safeguard::resolve(&ws, p)?;
    if !path.is_file() {
        return Err(format!("{p} is not a file"));
    }
    let r = rel(&ws, &path);
    let mut list = created(&ws);
    let own = list.contains(&r) || cx.chat.allowed.contains(&format!("del:{r}"));
    if !own {
        match ask(cx.app, &cx.chat.id, &format!("Datei löschen, die Lama Code nicht erstellt hat? {r}"), &r, None, true, false).await.as_str() {
            "once" => {}
            _ => return Err("the user denied deleting this file; you may only delete files you created.".into()),
        }
    }
    snapshot(cx.cp, &path);
    std::fs::remove_file(&path).map_err(|e| e.to_string())?;
    list.retain(|x| *x != r);
    set_created(&ws, &list);
    Ok(format!("deleted {r}"))
}

// ---------- check: cheap diagnostics instead of full builds ----------

fn checker(ws: &Path) -> Option<&'static str> {
    let has = |f: &str| ws.join(f).exists();
    let which = |b: &str| std::process::Command::new(if cfg!(windows) { "where" } else { "which" }).arg(b).output().is_ok_and(|o| o.status.success());
    if has("Cargo.toml") {
        Some("cargo check --all-targets --message-format=short --color=never")
    } else if has("src-tauri/Cargo.toml") {
        Some("cd src-tauri && cargo check --all-targets --message-format=short --color=never")
    } else if has("tsconfig.json") {
        Some("npx --no-install tsc --noEmit --pretty false")
    } else if has("go.mod") {
        Some("go vet ./...")
    } else if (has("pyproject.toml") || has("requirements.txt") || has("setup.py")) && which("ruff") {
        Some("ruff check --output-format=concise .")
    } else if has("pyproject.toml") || has("requirements.txt") || has("setup.py") || has("main.py") {
        Some("python3 -m compileall -q -x \"(\\.venv|venv|node_modules)\" .")
    } else {
        None
    }
}

/// Keep only diagnostic lines.
pub fn filter_diagnostics(out: &str) -> String {
    let lines: Vec<&str> = out
        .lines()
        .filter(|l| {
            let x = l.to_lowercase();
            x.contains("error") || x.contains("warning") || x.contains(" --> ") || x.contains("syntaxerror") || x.contains("failed") || x.starts_with("[exit code")
        })
        .collect();
    let total = lines.len();
    let mut s: Vec<String> = lines.into_iter().take(80).map(String::from).collect();
    if total > 80 {
        s.push(format!("… {} more lines", total - 80));
    }
    if s.len() <= 1 && out.contains("[exit code 0]") {
        return "OK – no errors or warnings.".into();
    }
    s.join("\n")
}

async fn check(cx: &mut Ctx<'_>) -> Result<String, String> {
    let ws = workspace(cx.chat)?;
    let cmd = checker(&ws).ok_or("no checker found for this project (supported: Cargo, TypeScript, Go, Python)")?;
    let key = "prog:check".to_string();
    if !cx.read_only && cx.chat.mode != "auto" && !cx.chat.allowed.contains(&key) {
        match ask(cx.app, &cx.chat.id, "Projekt prüfen? (führt Build-Skripte aus)", cmd, None, false, true).await.as_str() {
            "once" => {}
            "chat" => cx.chat.allowed.push(key),
            _ => return Err("the user denied the check.".into()),
        }
    } else if cx.read_only {
        return Err("check is not available in read-only mode".into());
    }
    let out = run_process(cmd, &ws, Duration::from_secs(900)).await?;
    Ok(format!("$ {cmd}\n{}", filter_diagnostics(&out)))
}

// ---------- web ----------

async fn web_search(app: &App, q: &str) -> Result<String, String> {
    let html = app.http.post("https://html.duckduckgo.com/html/").form(&[("q", q)]).timeout(Duration::from_secs(20)).send().await.map_err(|e| e.to_string())?.text().await.map_err(|e| e.to_string())?;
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

async fn web_fetch(cx: &mut Ctx<'_>, url: &str) -> Result<String, String> {
    let u = reqwest::Url::parse(url).map_err(|e| e.to_string())?;
    if !matches!(u.scheme(), "http" | "https") {
        return Err("only http and https URLs".into());
    }
    let host = u.host_str().unwrap_or("").to_string();
    let key = format!("host:{host}");
    if safeguard::is_private_host(&host) && cx.chat.mode != "auto" && !cx.chat.allowed.contains(&key) {
        if cx.read_only {
            return Err("local network access is not allowed here".into());
        }
        match ask(cx.app, &cx.chat.id, "Zugriff auf lokales Netzwerk?", url, None, false, true).await.as_str() {
            "once" => {}
            "chat" => cx.chat.allowed.push(key),
            _ => return Err("the user denied this request.".into()),
        }
    }
    let r = cx.app.http.get(u).timeout(Duration::from_secs(30)).send().await.map_err(|e| e.to_string())?;
    let html = r.headers().get("content-type").and_then(|v| v.to_str().ok()).is_some_and(|c| c.contains("html"));
    let body = r.bytes().await.map_err(|e| e.to_string())?;
    let body = &body[..body.len().min(3_000_000)];
    Ok(if html { html2text::from_read(body, 100) } else { String::from_utf8_lossy(body).into_owned() })
}

/// Redirect policy: never follow a public URL into the local network.
pub fn redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|a| {
        if a.previous().len() >= 8 {
            return a.error("too many redirects");
        }
        let to_private = safeguard::is_private_host(a.url().host_str().unwrap_or(""));
        let from_private = a.previous().first().and_then(|u| u.host_str()).is_some_and(safeguard::is_private_host);
        if to_private && !from_private { a.stop() } else { a.follow() }
    })
}

async fn mcp_tool(cx: &mut Ctx<'_>, name: &str, args: &Value) -> Result<String, String> {
    let Some((server, tool)) = cx.app.mcp.read().await.lookup(name) else {
        return Err(format!("MCP tool `{name}` is not connected"));
    };
    if cx.chat.mode != "auto" && !cx.chat.allowed.iter().any(|a| a == name) {
        let detail = serde_json::to_string_pretty(args).unwrap_or_default();
        match ask(cx.app, &cx.chat.id, &format!("MCP-Tool ausführen: {name}"), &detail, None, false, true).await.as_str() {
            "once" => {}
            "chat" => cx.chat.allowed.push(name.to_string()),
            _ => return Err("the user denied this tool call.".into()),
        }
    }
    Ok(crate::mcp::call(&server, &tool, args.clone()).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_are_filtered() {
        let out = "   Compiling foo\n   Checking bar\nsrc/a.rs:1:5: error[E0425]: cannot find value `x`\nsrc/b.rs:2:1: warning: unused import\n[exit code 101]";
        let f = filter_diagnostics(out);
        assert!(f.contains("E0425") && f.contains("unused import") && !f.contains("Compiling"));
        assert_eq!(filter_diagnostics("   Finished dev\n[exit code 0]"), "OK – no errors or warnings.");
    }

    #[test]
    fn checkpoint_restores_files() {
        let d = std::env::temp_dir().join(format!("lama-cp-{}", crate::store::now()));
        std::fs::create_dir_all(&d).unwrap();
        let (a, b) = (d.join("a.txt"), d.join("new.txt"));
        std::fs::write(&a, "alt").unwrap();
        let mut cp = Checkpoint::new();
        snapshot(&mut cp, &a);
        snapshot(&mut cp, &b);
        snapshot(&mut cp, &a); // second change keeps the first original
        std::fs::write(&a, "neu").unwrap();
        std::fs::write(&b, "x").unwrap();
        restore(&cp);
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "alt");
        assert!(!b.exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn diff_marks_lines() {
        let d = diff("a\nb\n", "a\nc\n", "f.txt");
        assert!(d.contains("-b") && d.contains("+c"));
    }
}
