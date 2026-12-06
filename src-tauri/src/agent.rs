//! The agent loop: stream the model, run tool calls, repeat.
//! Also: slash commands, compaction, context shaping, sub-agents, project memory.

use crate::store::{self, Chat, Checkpoint};
use crate::uploads::{self, Attach};
use crate::{ollama, tools, App};
use serde_json::{json, Value};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;
use tokio_util::sync::CancellationToken;

/// Tool outputs older than this many assistant turns are sent as a one-line stub.
const KEEP_TURNS: usize = 3;
/// Recent tool outputs above this size are sent as head + tail.
const BIG_OUTPUT: usize = 6_000;
const MEMORY_FILE: &str = ".lama/MEMORY.md";

fn emit(app: &App, chat: &str, kind: &str, extra: Value) {
    let mut v = json!({"chat": chat, "kind": kind});
    if let (Some(o), Value::Object(e)) = (v.as_object_mut(), extra) {
        o.extend(e);
    }
    (app.emit)("agent", v);
}

fn info(app: &App, chat: &str, m: impl Into<String>) {
    emit(app, chat, "info", json!({"message": m.into()}));
}

fn memory_path(chat: &Chat) -> Option<PathBuf> {
    chat.workspace.as_ref().map(|w| Path::new(w).join(MEMORY_FILE))
}

fn system_prompt(app: &App, chat: &Chat, sub: bool) -> String {
    let mut s = format!(
        "You are Lama Code, a careful coding agent running locally through Ollama.\n\
         OS: {}. Workspace folder: {}.\n\
         Work autonomously: use the tools, then continue until the task is done; do not stop to ask for permission \
         (the app asks the user itself when needed). If the user denies an action, do not retry it.\n\
         Paths are relative to the workspace. Prefer edit_file for changes and `check` over full builds to find errors cheaply. \
         For tasks with 3+ steps keep a todo list with todo_write. Use spawn_agent for independent research sub-tasks. \
         You may only delete files you created yourself. Long tool outputs are shortened; use read_output to see more. \
         Use web_search/web_fetch for current information and the browser_* tools to test HTML pages visually. \
         Keep answers short and concrete. Reply in the user's language.",
        std::env::consts::OS,
        chat.workspace.as_deref().unwrap_or("(none selected — file and command tools are unavailable)")
    );
    if sub {
        s.push_str("\n\nYou are a helper agent. Solve the given sub-task with read-only tools and end with a concise report for the main agent.");
        return s;
    }
    match chat.mode.as_str() {
        "plan" => s.push_str("\n\nPLAN MODE: do not change anything. Investigate with read-only tools, then present a numbered step-by-step plan and stop."),
        "auto" => s.push_str("\n\nAUTO MODE: the user allowed you to work without confirmations. Still be careful with destructive actions."),
        _ => {}
    }
    if let Some(mem) = memory_path(chat).and_then(|p| std::fs::read_to_string(p).ok()) {
        let mem: String = mem.chars().take(8000).collect();
        s.push_str(&format!("\n\n# Project memory ({MEMORY_FILE})\n{mem}"));
    }
    let cmds = app.commands.lock().unwrap();
    for name in &chat.skills {
        if let Some(c) = cmds.iter().find(|c| &c.name == name) {
            s.push_str(&format!("\n\n# Active skill: {name}\n{}", c.body));
        }
    }
    s
}

/// Messages as the model sees them: display-only fields stripped, old tool output stubbed,
/// big outputs shortened, images only on the latest user message.
pub fn to_prompt(messages: &[Value]) -> Vec<Value> {
    let mut seen = 0;
    let boundary = messages
        .iter()
        .enumerate()
        .rev()
        .find(|(_, m)| {
            if m["role"] == "assistant" {
                seen += 1;
            }
            seen > KEEP_TURNS
        })
        .map(|(i, _)| i)
        .unwrap_or(0);
    let last_user = messages.iter().rposition(|m| m["role"] == "user").unwrap_or(0);
    let mut out = vec![];
    for (i, m) in messages.iter().enumerate() {
        let content = m["content"].as_str().unwrap_or("");
        match m["role"].as_str().unwrap_or("") {
            "user" => {
                let mut u = json!({"role": "user", "content": content});
                if i >= last_user {
                    if let Some(img) = m.get("images") {
                        u["images"] = img.clone();
                    }
                }
                out.push(u);
            }
            "assistant" => {
                let mut a = json!({"role": "assistant", "content": content});
                if let Some(tc) = m.get("tool_calls") {
                    a["tool_calls"] = tc.clone();
                }
                out.push(a);
            }
            "tool" => {
                let name = m["tool_name"].as_str().unwrap_or("");
                let lines = content.lines().count();
                let c = if i < boundary && content.len() > 300 {
                    format!("[old output of {name}, {lines} lines – read_output(id={i}) to see it]")
                } else if content.len() > BIG_OUTPUT {
                    let head: String = content.chars().take(BIG_OUTPUT / 2).collect();
                    let tail: String = content.chars().rev().take(BIG_OUTPUT / 2).collect::<Vec<_>>().into_iter().rev().collect();
                    format!("{head}\n…[{lines} lines total, middle omitted – read_output(id={i}, start, end)]…\n{tail}")
                } else {
                    content.to_string()
                };
                out.push(json!({"role": "tool", "tool_name": name, "content": c}));
            }
            _ => {} // meta / info: display only
        }
    }
    out
}

/// (context length, vision) of a model, cached.
async fn model_info(app: &App, model: &str) -> (u64, bool) {
    if let Some(v) = app.model_cache.lock().unwrap().get(model) {
        return *v;
    }
    let base = app.settings.lock().unwrap().ollama_url.clone();
    let r: Value = match app.http.post(format!("{base}/api/show")).json(&json!({"model": model})).send().await {
        Ok(r) => r.json().await.unwrap_or_default(),
        Err(_) => Value::Null,
    };
    let ctx = r["model_info"].as_object().and_then(|o| o.iter().find(|(k, _)| k.ends_with(".context_length")).and_then(|(_, v)| v.as_u64())).unwrap_or(8192);
    let vision = r["capabilities"].as_array().is_some_and(|a| a.iter().any(|c| c == "vision"));
    app.model_cache.lock().unwrap().insert(model.into(), (ctx, vision));
    (ctx, vision)
}

/// Context for a model: the user's override, else the largest that keeps the model fully on the GPU.
async fn ctx_len(app: &App, model: &str) -> u64 {
    let o = app.settings.lock().unwrap().ctx_override as u64;
    if o > 0 {
        return o;
    }
    if let Some(c) = app.ctx_fit.lock().unwrap().get(model) {
        return *c;
    }
    let max = model_info(app, model).await.0;
    info_all(app, "Messe einmalig, wie viel Kontext auf die GPU passt …");
    let c = fit_search(max, |c| on_gpu(app, model, c)).await;
    let mut fit = app.ctx_fit.lock().unwrap();
    fit.insert(model.into(), c);
    let _ = std::fs::write(app.dir.join("ctx_fit.json"), serde_json::to_vec(&*fit).unwrap_or_default());
    c
}

fn info_all(app: &App, m: &str) {
    for id in app.running.lock().unwrap().keys() {
        info(app, id, m);
    }
}

/// Load the model with `ctx` (empty prompt = load only) and report whether it sits fully on the GPU.
async fn on_gpu(app: &App, model: &str, ctx: u64) -> Option<bool> {
    let base = app.settings.lock().unwrap().ollama_url.clone();
    app.http.post(format!("{base}/api/generate")).json(&json!({"model": model, "prompt": "", "options": {"num_ctx": ctx}})).send().await.ok()?.bytes().await.ok()?;
    let ps: Value = app.http.get(format!("{base}/api/ps")).send().await.ok()?.json().await.ok()?;
    let m = ps["models"].as_array()?.iter().find(|m| m["name"] == model || m["model"] == model)?;
    Some(m["size_vram"].as_u64()? >= m["size"].as_u64()?)
}

/// Double from 8k while the model stays on the GPU, then narrow down in 2 steps (multiples of 1024).
/// No answer from Ollama: use `max`. Not even 8k fits: 8k (the weights alone are too big).
pub async fn fit_search<F, Fut>(max: u64, mut fits: F) -> u64
where
    F: FnMut(u64) -> Fut,
    Fut: Future<Output = Option<bool>>,
{
    let mut c = max.min(8192);
    let mut lo = 0;
    let mut hi;
    loop {
        match fits(c).await {
            None => return if lo > 0 { lo } else { max },
            Some(true) if c >= max => return max,
            Some(true) => { lo = c; c = (c * 2).min(max); }
            Some(false) => { hi = c; break; }
        }
    }
    if lo == 0 {
        return c;
    }
    for _ in 0..2 {
        let mid = (lo + hi) / 2 / 1024 * 1024;
        if mid <= lo {
            break;
        }
        match fits(mid).await {
            Some(true) => lo = mid,
            _ => hi = mid,
        }
    }
    lo
}

/// Share of the loaded model that sits in system RAM (percent).
async fn cpu_share(app: &App, model: &str) -> u64 {
    let base = app.settings.lock().unwrap().ollama_url.clone();
    let Ok(r) = app.http.get(format!("{base}/api/ps")).send().await else { return 0 };
    let v: Value = r.json().await.unwrap_or_default();
    v["models"].as_array().and_then(|a| a.iter().find(|m| m["name"] == model || m["model"] == model)).map_or(0, |m| {
        let (size, vram) = (m["size"].as_u64().unwrap_or(0), m["size_vram"].as_u64().unwrap_or(0));
        if size == 0 { 0 } else { 100 * size.saturating_sub(vram) / size }
    })
}

/// Expand `@path` mentions into file contents.
fn mentions(chat: &Chat, text: &str) -> String {
    let Some(ws) = chat.workspace.as_deref().map(Path::new) else { return String::new() };
    let mut out = String::new();
    for w in text.split_whitespace().filter_map(|w| w.strip_prefix('@')) {
        let w = w.trim_end_matches([',', '.', ':', ';', '!', '?', ')']);
        let Ok(p) = crate::safeguard::resolve(ws, w) else { continue };
        if p.is_file() {
            if let Ok(s) = std::fs::read_to_string(&p) {
                let s: String = s.chars().take(50_000).collect();
                out.push_str(&format!("\n\n[@{w}]\n```\n{s}\n```"));
            }
        } else if p.is_dir() {
            let names: Vec<String> = std::fs::read_dir(&p).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).take(200).collect();
            out.push_str(&format!("\n\n[@{w}/]\n{}", names.join("\n")));
        }
    }
    out
}

/// Entry point for a user message (plain text or /command).
pub async fn send(app: Arc<App>, chat_id: String, text: String, atts: Vec<Attach>) -> Result<(), String> {
    let cancel = CancellationToken::new();
    {
        let mut running = app.running.lock().unwrap();
        if running.contains_key(&chat_id) {
            drop(running);
            emit(&app, &chat_id, "error", json!({"message": "Dieser Chat läuft noch – Nachricht kommt in die Warteschlange."}));
            return Err("busy".into());
        }
        running.insert(chat_id.clone(), cancel.clone());
    }
    let started = Instant::now();
    let mut stats = Stats::default();
    let r = match app.store.load(&chat_id) {
        Ok(mut chat) => {
            let r = handle(&app, &mut chat, text.trim(), &atts, &cancel, &mut stats).await;
            if stats.tokens > 0 {
                chat.messages.push(json!({"role": "meta", "ms": started.elapsed().as_millis() as u64, "tokens": stats.tokens, "tps": stats.tps(), "stopped": cancel.is_cancelled()}));
            }
            chat.updated = store::now();
            if app.store.exists(&chat_id) {
                if let Err(e) = app.store.save(&chat) {
                    emit(&app, &chat_id, "error", json!({"message": e}));
                }
            }
            r
        }
        Err(e) => Err(e),
    };
    app.running.lock().unwrap().remove(&chat_id);
    if let Err(e) = &r {
        emit(&app, &chat_id, "error", json!({"message": e}));
    }
    let ms = started.elapsed().as_millis() as u64;
    emit(&app, &chat_id, "done", json!({"ms": ms, "tokens": stats.tokens, "tps": stats.tps(), "stopped": cancel.is_cancelled()}));
    r
}

#[derive(Default)]
struct Stats {
    tokens: u64,
    eval_ns: u64,
}
impl Stats {
    fn tps(&self) -> f64 {
        if self.eval_ns == 0 { 0.0 } else { self.tokens as f64 / (self.eval_ns as f64 / 1e9) }
    }
}

async fn handle(app: &App, chat: &mut Chat, text: &str, atts: &[Attach], cancel: &CancellationToken, stats: &mut Stats) -> Result<(), String> {
    if chat.title.is_empty() {
        chat.title = text.chars().take(48).collect();
    }
    let Some(cmd) = text.strip_prefix('/') else {
        let ws = chat.workspace.clone();
        let (extra, images) = uploads::process(atts, ws.as_deref().map(Path::new), &app.dir);
        let mut m = json!({"role": "user", "content": format!("{text}{}{extra}", mentions(chat, text))});
        if !images.is_empty() {
            m["images"] = json!(images);
        }
        chat.messages.push(m);
        return run(app, chat, cancel, stats).await;
    };
    let (name, args) = cmd.split_once(char::is_whitespace).map(|(a, b)| (a, b.trim())).unwrap_or((cmd, ""));
    let id = chat.id.clone();
    match name {
        "compact" => compact(app, chat, cancel, false).await,
        "autocompact" => {
            let on = {
                let mut s = app.settings.lock().unwrap();
                s.autocompact = match args {
                    "on" => true,
                    "off" => false,
                    _ => !s.autocompact,
                };
                store::save_settings(&app.dir, &s)?;
                s.autocompact
            };
            (app.emit)("settings-changed", json!({}));
            info(app, &id, format!("Autocompact ist jetzt {}.", if on { "an" } else { "aus" }));
            Ok(())
        }
        "clear" => {
            chat.messages.clear();
            chat.archive.clear();
            chat.skills.clear();
            chat.todos = Value::Null;
            info(app, &id, "Chat geleert.");
            Ok(())
        }
        "auto" | "plan" | "normal" => {
            chat.mode = name.into();
            emit(app, &id, "mode", json!({"mode": name}));
            info(app, &id, format!("Modus: {name}"));
            Ok(())
        }
        "model" => {
            if args.is_empty() {
                info(app, &id, format!("Modell: {}", chat.model));
            } else {
                chat.model = args.into();
                info(app, &id, format!("Modell gewechselt zu {args}."));
            }
            Ok(())
        }
        "memory" => {
            let m = memory_path(chat).and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_else(|| "Noch kein Memory. Tippe /init.".into());
            info(app, &id, m);
            Ok(())
        }
        "init" => {
            chat.messages.push(json!({"role": "user", "content": format!(
                "Explore this project (structure, languages, build/run/test commands, architecture, conventions) and create {MEMORY_FILE} \
                 with create_file or write_file: a concise memory for future sessions. {args}")}));
            run(app, chat, cancel, stats).await
        }
        "undo" => {
            let m = undo(chat);
            info(app, &id, m);
            Ok(())
        }
        "help" => {
            let list: Vec<String> = app.commands.lock().unwrap().iter().map(|c| format!("/{} — {}", c.name, c.description)).collect();
            info(app, &id, list.join("\n"));
            Ok(())
        }
        _ => {
            let found = app.commands.lock().unwrap().iter().find(|c| c.name == name).cloned();
            match found {
                Some(c) if c.kind == "skill" => {
                    if !chat.skills.contains(&c.name) {
                        chat.skills.push(c.name.clone());
                    }
                    info(app, &id, format!("Skill /{} ist für diesen Chat aktiv.", c.name));
                    if args.is_empty() {
                        return Ok(());
                    }
                    chat.messages.push(json!({"role": "user", "content": args}));
                    run(app, chat, cancel, stats).await
                }
                Some(c) if c.kind == "command" => {
                    let body = if c.body.contains("$ARGUMENTS") { c.body.replace("$ARGUMENTS", args) } else { format!("{}\n\n{args}", c.body) };
                    chat.messages.push(json!({"role": "user", "content": body.trim()}));
                    run(app, chat, cancel, stats).await
                }
                _ => Err(format!("Unbekannter Befehl /{name}. Tippe /help.")),
            }
        }
    }
}

/// Undo the file changes of the last task.
pub fn undo(chat: &mut Chat) -> String {
    match chat.checkpoints.pop() {
        Some(cp) => tools::restore(&cp),
        None => "Nichts rückgängig zu machen.".into(),
    }
}

async fn run(app: &App, chat: &mut Chat, cancel: &CancellationToken, stats: &mut Stats) -> Result<(), String> {
    if chat.model.is_empty() {
        chat.model = app.settings.lock().unwrap().model.clone();
    }
    if chat.model.is_empty() {
        return Err("Kein Modell gewählt. Installiere eins unter Modelle.".into());
    }
    let mut cp = Checkpoint::new();
    let r = step_loop(app, chat, cancel, stats, &mut cp, false).await;
    if !cp.is_empty() {
        chat.checkpoints.push(cp);
        if chat.checkpoints.len() > 20 {
            chat.checkpoints.remove(0);
        }
    }
    chat.mem_dirty = true;
    let model = chat.model.clone();
    let cpu = cpu_share(app, &model).await;
    if cpu > 0 {
        emit(app, &chat.id, "usage", json!({"cpu": cpu}));
    }
    r
}

type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The model/tool loop. `sub`: helper agent (read-only tools, no events except its card).
fn step_loop<'a>(app: &'a App, chat: &'a mut Chat, cancel: &'a CancellationToken, stats: &'a mut Stats, cp: &'a mut Checkpoint, sub: bool) -> BoxFut<'a, Result<(), String>> {
    Box::pin(async move {
        let s = app.settings.lock().unwrap().clone();
        let read_only = sub || chat.mode == "plan";
        let mut tool_defs = tools::defs(read_only, sub);
        if !read_only {
            tool_defs.extend(app.mcp.read().await.ollama_tools());
        }
        let ctx = ctx_len(app, &chat.model).await;
        let vision = model_info(app, &chat.model).await.1;
        let mut last_prompt = 0u64;
        let max_steps = if sub { 15 } else { s.max_steps };
        let live = !sub;

        for _ in 0..max_steps {
            if cancel.is_cancelled() {
                break;
            }
            if !sub && s.autocompact && last_prompt as f64 > ctx as f64 * 0.8 {
                info(app, &chat.id, "Kontext fast voll – komprimiere und mache automatisch weiter…");
                compact(app, chat, cancel, true).await?;
                last_prompt = 0;
            }
            let mut msgs = vec![json!({"role": "system", "content": system_prompt(app, chat, sub)})];
            msgs.extend(to_prompt(&chat.messages));
            let mut body = json!({"model": chat.model, "messages": msgs, "stream": true, "options": {"num_ctx": ctx}});
            if !tool_defs.is_empty() {
                body["tools"] = json!(tool_defs);
            }
            let (mut content, mut thinking, mut calls) = (String::new(), String::new(), Vec::<Value>::new());
            let mut think_start: Option<Instant> = None;
            let mut think_ms = 0u64;
            let req = app.http.post(format!("{}/api/chat", s.ollama_url)).json(&body).send();
            let resp = tokio::select! {
                r = req => r.map_err(ollama::conn_err)?,
                _ = cancel.cancelled() => break,
            };
            let id = chat.id.clone();
            let r = ollama::ndjson(resp, cancel, |v| {
                let m = &v["message"];
                if let Some(t) = m["thinking"].as_str().filter(|t| !t.is_empty()) {
                    think_start.get_or_insert_with(Instant::now);
                    thinking.push_str(t);
                    if live {
                        emit(app, &id, "thinking", json!({"text": t}));
                    }
                }
                if let Some(t) = m["content"].as_str().filter(|t| !t.is_empty()) {
                    if let Some(ts) = think_start.take() {
                        think_ms = ts.elapsed().as_millis() as u64;
                    }
                    content.push_str(t);
                    if live {
                        emit(app, &id, "token", json!({"text": t}));
                    }
                }
                if let Some(tc) = m["tool_calls"].as_array() {
                    calls.extend(tc.iter().cloned());
                }
                if v["done"] == true {
                    last_prompt = v["prompt_eval_count"].as_u64().unwrap_or(0) + v["eval_count"].as_u64().unwrap_or(0);
                    stats.tokens += v["eval_count"].as_u64().unwrap_or(0);
                    stats.eval_ns += v["eval_duration"].as_u64().unwrap_or(0);
                    if live {
                        emit(app, &id, "usage", json!({"used": last_prompt, "max": ctx}));
                    }
                }
            })
            .await;
            if let Some(ts) = think_start {
                think_ms = ts.elapsed().as_millis() as u64;
            }
            if let Err(e) = r {
                if e.contains("does not support tools") && !tool_defs.is_empty() {
                    tool_defs.clear();
                    info(app, &chat.id, format!("{} kann keine Tools nutzen – Chat ohne Tools.", chat.model));
                    continue;
                }
                return Err(e);
            }
            let mut msg = json!({"role": "assistant", "content": content});
            if !thinking.is_empty() {
                msg["thinking"] = json!(thinking); // display only, never sent back
                msg["think_ms"] = json!(think_ms);
            }
            if !calls.is_empty() {
                msg["tool_calls"] = json!(calls);
            }
            chat.messages.push(msg);
            if calls.is_empty() || cancel.is_cancelled() {
                break;
            }
            run_calls(app, chat, cancel, cp, &calls, read_only, sub, vision).await;
            if !sub && app.store.exists(&chat.id) {
                let _ = app.store.save(chat);
            }
        }
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
async fn run_calls(app: &App, chat: &mut Chat, cancel: &CancellationToken, cp: &mut Checkpoint, calls: &[Value], read_only: bool, sub: bool, vision: bool) {
    let parse = |c: &Value| {
        let name = c["function"]["name"].as_str().unwrap_or("").to_string();
        let mut args = c["function"]["arguments"].clone();
        if let Some(s) = args.as_str() {
            args = serde_json::from_str(s).unwrap_or(json!({}));
        }
        (name, args)
    };
    // Sub-agents of one turn run in parallel.
    let subs: Vec<(usize, String, String)> = calls
        .iter()
        .enumerate()
        .filter_map(|(i, c)| {
            let (n, a) = parse(c);
            (n == "spawn_agent" && !sub).then(|| (i, a["task"].as_str().unwrap_or("").to_string(), a["model"].as_str().unwrap_or("").to_string()))
        })
        .collect();
    let ws = chat.workspace.clone();
    let parent_model = chat.model.clone();
    let chat_id = chat.id.clone();
    let futs = subs.iter().map(|(i, task, model)| {
        let model = if !model.is_empty() { model.clone() } else { Some(app.settings.lock().unwrap().subagent_model.clone()).filter(|m| !m.is_empty()).unwrap_or_else(|| parent_model.clone()) };
        let (ws, chat_id) = (ws.clone(), chat_id.clone());
        async move {
            emit(app, &chat_id, "sub", json!({"index": i, "task": task, "model": model, "state": "start"}));
            let out = run_sub(app, task.clone(), model, ws, cancel.clone()).await;
            emit(app, &chat_id, "sub", json!({"index": i, "task": task, "state": "end", "result": out.chars().take(4000).collect::<String>()}));
            (*i, out)
        }
    });
    let sub_results: Vec<(usize, String)> = futures_util::future::join_all(futs).await;

    for (i, c) in calls.iter().enumerate() {
        let (name, args) = parse(c);
        let out = if let Some((_, r)) = sub_results.iter().find(|(j, _)| *j == i) {
            tools::Out::from(r.clone())
        } else {
            if !sub {
                emit(app, &chat.id, "tool_start", json!({"name": name, "args": args}));
            }
            let mut cx = tools::Ctx { app, chat: &mut *chat, read_only, cp: &mut *cp };
            tokio::select! {
                o = tools::execute(&mut cx, &name, &args) => o,
                _ = cancel.cancelled() => tools::Out::from("Error: stopped by user".to_string()),
            }
        };
        let idx = chat.messages.len();
        if !sub {
            emit(app, &chat.id, "tool_end", json!({"name": name, "id": idx, "result": out.text.chars().take(4000).collect::<String>(), "diff": out.diff, "image": out.image}));
        }
        let mut m = json!({"role": "tool", "tool_name": name, "content": out.text});
        if let Some(d) = &out.diff {
            m["diff"] = json!(d);
        }
        if let Some(img) = &out.image {
            m["image"] = json!(img);
        }
        chat.messages.push(m);
        if let (Some(img), true) = (out.image, vision) {
            chat.messages.push(json!({"role": "user", "content": "[Screenshot of the test browser]", "images": [img], "auto": true}));
        }
    }
}

/// A helper agent with read-only tools on its own temporary chat.
fn run_sub(app: &App, task: String, model: String, ws: Option<String>, cancel: CancellationToken) -> BoxFut<'_, String> {
    Box::pin(async move {
        let mut c = Chat { id: format!("sub{}", store::now()), model, workspace: ws, private: true, mode: "plan".into(), ..Default::default() };
        c.messages.push(json!({"role": "user", "content": task}));
        let mut st = Stats::default();
        let mut cp = Checkpoint::new();
        match step_loop(app, &mut c, &cancel, &mut st, &mut cp, true).await {
            Err(e) => format!("Error: sub-agent failed: {e}"),
            Ok(()) => c.messages.iter().rev().find(|m| m["role"] == "assistant" && m["content"].as_str().is_some_and(|s| !s.trim().is_empty()))
                .and_then(|m| m["content"].as_str()).unwrap_or("(sub-agent returned nothing)").to_string(),
        }
    })
}

/// Flatten messages to plain text turns so any model can summarise them.
fn flatten(messages: &[Value]) -> Vec<Value> {
    to_prompt(messages)
        .into_iter()
        .map(|m| {
            let role = m["role"].as_str().unwrap_or("user").to_string();
            let content = m["content"].as_str().unwrap_or("").to_string();
            match role.as_str() {
                "tool" => json!({"role": "user", "content": format!("[tool {} result]\n{}", m["tool_name"].as_str().unwrap_or(""), content.chars().take(3000).collect::<String>())}),
                _ if m.get("tool_calls").is_some() => json!({"role": "assistant", "content": format!("{content}\n[tool calls: {}]", m["tool_calls"])}),
                _ => json!({"role": role, "content": content}),
            }
        })
        .collect()
}

async fn complete(app: &App, model: &str, messages: Vec<Value>, cancel: &CancellationToken) -> Result<String, String> {
    let s = app.settings.lock().unwrap().clone();
    let ctx = ctx_len(app, model).await;
    let req = app.http.post(format!("{}/api/chat", s.ollama_url)).json(&json!({"model": model, "messages": messages, "stream": false, "think": false, "options": {"num_ctx": ctx}})).send();
    let r: Value = tokio::select! {
        r = req => r.map_err(ollama::conn_err)?.json().await.map_err(|e| e.to_string())?,
        _ = cancel.cancelled() => return Err("abgebrochen".into()),
    };
    if let Some(e) = r["error"].as_str() {
        return Err(e.to_string());
    }
    r["message"]["content"].as_str().filter(|s| !s.trim().is_empty()).map(String::from).ok_or_else(|| "leere Antwort".into())
}

/// Replace the history by a summary. `continuing`: mid-task, so tell the model to go on by itself.
pub async fn compact(app: &App, chat: &mut Chat, cancel: &CancellationToken, continuing: bool) -> Result<(), String> {
    if chat.messages.len() < 2 {
        info(app, &chat.id, "Nichts zu komprimieren.");
        return Ok(());
    }
    let mut msgs = flatten(&chat.messages);
    msgs.push(json!({"role": "user", "content": "Summarize this conversation so far for yourself so you can continue the work. \
        Keep: the user's goals, the current task and how far it is, decisions, file paths, commands run and their outcome, open steps. \
        Be concise. Write in the user's language."}));
    let summary = complete(app, &chat.model, msgs, cancel).await?;
    let before = chat.messages.len();
    let old = std::mem::take(&mut chat.messages);
    chat.archive.extend(old);
    let tail = if continuing { "\n\nContinue the task right where you left off. Do not wait for the user." } else { "" };
    chat.messages.push(json!({"role": "user", "content": format!("[Zusammenfassung des bisherigen Chats]\n{summary}{tail}"), "compact": true}));
    info(app, &chat.id, format!("Komprimiert: {before} Nachrichten → Zusammenfassung."));
    Ok(())
}

/// End of a session: let the model rewrite the project memory file.
pub async fn update_memory(app: &App, chat: &mut Chat) -> Result<bool, String> {
    if !chat.mem_dirty || chat.private || chat.messages.is_empty() {
        return Ok(false);
    }
    let Some(path) = memory_path(chat) else { return Ok(false) };
    let model = Some(app.settings.lock().unwrap().subagent_model.clone()).filter(|m| !m.is_empty()).unwrap_or_else(|| chat.model.clone());
    if model.is_empty() {
        return Ok(false);
    }
    let old = std::fs::read_to_string(&path).unwrap_or_default();
    let conv = flatten(&chat.messages);
    let recent: Vec<Value> = conv.into_iter().rev().take(40).collect::<Vec<_>>().into_iter().rev().collect();
    let mut msgs = vec![json!({"role": "system", "content": "You maintain the project memory file of a coding agent. \
        It must describe: what the project is, how it works (architecture, important files), how to build/run/test, conventions, \
        decisions and open tasks. Merge new knowledge from the conversation into the existing memory, drop outdated facts, \
        keep it under 120 lines of Markdown. Output ONLY the new file content."})];
    msgs.push(json!({"role": "user", "content": format!("Current memory:\n{}\n\n--- conversation follows ---", if old.is_empty() { "(empty)" } else { &old })}));
    msgs.extend(recent);
    msgs.push(json!({"role": "user", "content": "Now output the complete updated memory file."}));
    let new = complete(app, &model, msgs, &CancellationToken::new()).await?;
    let new = new.trim().trim_start_matches("```markdown").trim_start_matches("```md").trim_start_matches("```").trim_end_matches("```").trim();
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, format!("{new}\n")).map_err(|e| e.to_string())?;
    chat.mem_dirty = false;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Fake Ollama: answers /api/chat with scripted bodies in order; `delay_ms` before each body.
    async fn fake_ollama(script: Vec<(u64, String)>, ctx: u64) -> (String, Arc<Mutex<Vec<Value>>>) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let script = Arc::new(Mutex::new(std::collections::VecDeque::from(script)));
        let seen = Arc::new(Mutex::new(vec![]));
        let seen2 = seen.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = l.accept().await else { return };
                let (script, seen) = (script.clone(), seen2.clone());
                tokio::spawn(async move {
                    let mut buf = vec![];
                    let mut tmp = [0u8; 8192];
                    let (head, body) = loop {
                        let n = s.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 { return; }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&buf[..p]).to_string();
                            let len = head.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0))).unwrap_or(0);
                            while buf.len() < p + 4 + len {
                                let n = s.read(&mut tmp).await.unwrap_or(0);
                                if n == 0 { break; }
                                buf.extend_from_slice(&tmp[..n]);
                            }
                            break (head, buf[p + 4..].to_vec());
                        }
                    };
                    let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
                    let (delay, out) = match path.as_str() {
                        "/api/show" => (0, json!({"model_info": {"x.context_length": ctx}, "capabilities": ["tools"]}).to_string()),
                        "/api/ps" | "/api/tags" => (0, "{\"models\":[]}".into()),
                        "/api/generate" => (0, "{\"done\":true}".into()),
                        _ => {
                            seen.lock().unwrap().push(serde_json::from_slice(&body).unwrap_or_default());
                            script.lock().unwrap().pop_front().unwrap_or((0, "{\"message\":{\"content\":\"end\"},\"done\":true}\n".into()))
                        }
                    };
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nConnection: close\r\n\r\n").await;
                    tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                    let _ = s.write_all(out.as_bytes()).await;
                });
            }
        });
        (url, seen)
    }

    fn test_app(url: &str, name: &str) -> (Arc<App>, PathBuf) {
        let d = std::env::temp_dir().join(format!("lama-agent-{name}-{}", store::now()));
        std::fs::create_dir_all(d.join("ws")).unwrap();
        let app = Arc::new(App::new(d.clone(), d.clone(), Box::new(|_, _| {})));
        app.settings.lock().unwrap().ollama_url = url.into();
        app.store.setup("testpass").unwrap();
        (app, d)
    }

    fn new_chat(app: &App, d: &Path) -> String {
        let c = Chat { id: "t1".into(), model: "m".into(), workspace: Some(d.join("ws").display().to_string()), ..Default::default() };
        app.store.save(&c).unwrap();
        c.id
    }

    fn line(v: Value) -> String {
        format!("{v}\n")
    }

    #[tokio::test]
    async fn tool_loop_runs_and_records_duration() {
        let call = line(json!({"message": {"content": "", "tool_calls": [{"function": {"name": "list_dir", "arguments": {"path": "."}}}]}, "done": true, "prompt_eval_count": 10, "eval_count": 5}));
        let fin = line(json!({"message": {"content": "fertig", "thinking": "hmm"}, "done": true, "eval_count": 3}));
        let (url, seen) = fake_ollama(vec![(0, call), (0, fin)], 10_000).await;
        let (app, d) = test_app(&url, "loop");
        std::fs::write(d.join("ws/hello.txt"), "x").unwrap();
        let id = new_chat(&app, &d);
        send(app.clone(), id.clone(), "liste dateien".into(), vec![]).await.unwrap();
        let c = app.store.load(&id).unwrap();
        let roles: Vec<&str> = c.messages.iter().map(|m| m["role"].as_str().unwrap()).collect();
        assert_eq!(roles, ["user", "assistant", "tool", "assistant", "meta"]);
        assert!(c.messages[2]["content"].as_str().unwrap().contains("hello.txt"));
        // num_ctx comes from the model, thinking is never sent back
        let reqs = seen.lock().unwrap();
        assert_eq!(reqs[0]["options"]["num_ctx"], 10_000);
        assert!(!reqs[1].to_string().contains("thinking\":\"hmm"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn autocompact_mid_task_continues_by_itself() {
        let call = line(json!({"message": {"content": "", "tool_calls": [{"function": {"name": "list_dir", "arguments": {"path": "."}}}]}, "done": true, "prompt_eval_count": 95, "eval_count": 1}));
        let summary = json!({"message": {"content": "SUMMARY"}, "done": true}).to_string();
        let fin = line(json!({"message": {"content": "weiter gemacht"}, "done": true}));
        let (url, seen) = fake_ollama(vec![(0, call), (0, summary), (0, fin)], 100).await;
        let (app, d) = test_app(&url, "compact");
        let id = new_chat(&app, &d);
        send(app.clone(), id.clone(), "mach was".into(), vec![]).await.unwrap();
        let c = app.store.load(&id).unwrap();
        assert!(c.messages[0]["content"].as_str().unwrap().contains("SUMMARY"));
        assert!(c.messages[0]["content"].as_str().unwrap().contains("Do not wait"));
        assert_eq!(c.messages.iter().rev().find(|m| m["role"] == "assistant").unwrap()["content"], "weiter gemacht");
        assert!(!c.archive.is_empty(), "old messages are kept for display");
        assert_eq!(seen.lock().unwrap().len(), 3);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn stop_cancels_a_slow_model() {
        let slow = line(json!({"message": {"content": "zu spät"}, "done": true}));
        let (url, _) = fake_ollama(vec![(10_000, slow)], 1000).await;
        let (app, d) = test_app(&url, "stop");
        let id = new_chat(&app, &d);
        let a2 = app.clone();
        let id2 = id.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            if let Some(c) = a2.running.lock().unwrap().get(&id2) {
                c.cancel();
            }
        });
        let t = Instant::now();
        send(app.clone(), id, "hallo".into(), vec![]).await.unwrap();
        assert!(t.elapsed().as_secs() < 3, "stop took {:?}", t.elapsed());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn deleted_chat_is_not_written_back() {
        let slow = line(json!({"message": {"content": "x"}, "done": true}));
        let (url, _) = fake_ollama(vec![(800, slow)], 1000).await;
        let (app, d) = test_app(&url, "del");
        let id = new_chat(&app, &d);
        let a2 = app.clone();
        let id2 = id.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            let _ = a2.delete_chat(&id2);
        });
        let _ = send(app.clone(), id.clone(), "hallo".into(), vec![]).await;
        assert!(app.store.load(&id).is_err());
        assert!(!d.join("chats/t1.lama").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn context_search_stays_on_gpu() {
        let fits = |limit: u64| move |c: u64| async move { Some(c <= limit) };
        let c = fit_search(262_144, fits(30_000)).await;
        assert!((24_576..=30_000).contains(&c), "{c}");
        assert_eq!(fit_search(32_768, fits(u64::MAX)).await, 32_768);
        assert_eq!(fit_search(262_144, fits(1000)).await, 8192);
        assert_eq!(fit_search(262_144, |_| async { None }).await, 262_144);
    }

    #[test]
    fn prompt_shaping() {
        let big = "x\n".repeat(10_000);
        let mut msgs = vec![json!({"role": "user", "content": "a", "images": ["IMG"]})];
        msgs.push(json!({"role": "assistant", "content": "", "thinking": "secret", "tool_calls": []}));
        msgs.push(json!({"role": "tool", "tool_name": "run_command", "content": big.clone(), "diff": "D"}));
        for _ in 0..4 {
            msgs.push(json!({"role": "assistant", "content": "ok"}));
        }
        msgs.push(json!({"role": "user", "content": "b"}));
        msgs.push(json!({"role": "tool", "tool_name": "read_file", "content": big}));
        msgs.push(json!({"role": "meta", "ms": 5}));
        let p = to_prompt(&msgs);
        let s = serde_json::to_string(&p).unwrap();
        assert!(!s.contains("secret") && !s.contains("\"diff\"") && !s.contains("IMG") && !s.contains("meta"));
        assert!(p[2]["content"].as_str().unwrap().starts_with("[old output of run_command"));
        assert!(p.last().unwrap()["content"].as_str().unwrap().contains("middle omitted"));
    }
}
