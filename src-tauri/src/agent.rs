//! The agent loop: stream the model, run tool calls, repeat. Plus slash commands and compaction.

use crate::store::{self, Chat};
use crate::{ollama, tools, App};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::{AppHandle, Emitter};

fn emit(h: &AppHandle, chat: &str, kind: &str, extra: Value) {
    let mut v = json!({"chat": chat, "kind": kind});
    if let (Some(o), Value::Object(e)) = (v.as_object_mut(), extra) {
        o.extend(e);
    }
    let _ = h.emit("agent", v);
}

fn system_prompt(app: &App, chat: &Chat) -> String {
    let mut s = format!(
        "You are Lama Code, a careful coding agent running locally through Ollama.\n\
         OS: {}. Workspace folder: {}.\n\
         Use the tools to inspect and change files and to run commands inside the workspace. \
         Paths are relative to the workspace. Unsafe commands are shown to the user for approval; \
         if the user denies one, do not retry it. Use web_search and web_fetch for current information. \
         Keep answers short and concrete. Reply in the user's language.",
        std::env::consts::OS,
        chat.workspace.as_deref().unwrap_or("(none selected — file and command tools are unavailable)")
    );
    let cmds = app.commands.lock().unwrap();
    for name in &chat.skills {
        if let Some(c) = cmds.iter().find(|c| &c.name == name) {
            s.push_str(&format!("\n\n# Active skill: {name}\n{}", c.body));
        }
    }
    s
}

/// Entry point for a user message (plain text or /command).
pub async fn send(app: Arc<App>, h: AppHandle, chat_id: String, text: String) -> Result<(), String> {
    let mut chat = store::load_chat(&app.dir, &chat_id)?;
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut running = app.running.lock().unwrap();
        if running.contains_key(&chat_id) {
            return Err("Dieser Chat läuft noch.".into());
        }
        running.insert(chat_id.clone(), cancel.clone());
    }
    let r = handle(&app, &h, &mut chat, text.trim(), &cancel).await;
    chat.updated = store::now();
    let saved = store::save_chat(&app.dir, &chat);
    app.running.lock().unwrap().remove(&chat_id);
    if let Err(e) = &r {
        emit(&h, &chat_id, "error", json!({"message": e}));
    }
    emit(&h, &chat_id, "done", json!({}));
    saved
}

async fn handle(app: &App, h: &AppHandle, chat: &mut Chat, text: &str, cancel: &AtomicBool) -> Result<(), String> {
    if chat.title.is_empty() {
        chat.title = text.chars().take(48).collect();
    }
    let Some(cmd) = text.strip_prefix('/') else {
        chat.messages.push(json!({"role": "user", "content": text}));
        return run(app, h, chat, cancel).await;
    };
    let (name, args) = cmd.split_once(char::is_whitespace).map(|(a, b)| (a, b.trim())).unwrap_or((cmd, ""));
    let info = |m: String| emit(h, &chat.id, "info", json!({"message": m}));
    match name {
        "compact" => compact(app, h, chat).await,
        "autocompact" => {
            let mut s = app.settings.lock().unwrap();
            s.autocompact = match args {
                "on" => true,
                "off" => false,
                _ => !s.autocompact,
            };
            let on = s.autocompact;
            store::save_settings(&app.dir, &s)?;
            drop(s);
            info(format!("Autocompact ist jetzt {}.", if on { "an" } else { "aus" }));
            Ok(())
        }
        "clear" => {
            chat.messages.clear();
            chat.skills.clear();
            info("Chat geleert.".into());
            Ok(())
        }
        "help" => {
            let list: Vec<String> = app.commands.lock().unwrap().iter().map(|c| format!("/{} — {}", c.name, c.description)).collect();
            info(list.join("\n"));
            Ok(())
        }
        _ => {
            let found = app.commands.lock().unwrap().iter().find(|c| c.name == name).cloned();
            match found {
                Some(c) if c.kind == "skill" => {
                    if !chat.skills.contains(&c.name) {
                        chat.skills.push(c.name.clone());
                    }
                    info(format!("Skill /{} ist für diesen Chat aktiv.", c.name));
                    if args.is_empty() {
                        return Ok(());
                    }
                    chat.messages.push(json!({"role": "user", "content": args}));
                    run(app, h, chat, cancel).await
                }
                Some(c) if c.kind == "command" => {
                    let body = if c.body.contains("$ARGUMENTS") { c.body.replace("$ARGUMENTS", args) } else { format!("{}\n\n{args}", c.body) };
                    chat.messages.push(json!({"role": "user", "content": body.trim()}));
                    run(app, h, chat, cancel).await
                }
                _ => Err(format!("Unbekannter Befehl /{name}. Tippe /help.")),
            }
        }
    }
}

async fn run(app: &App, h: &AppHandle, chat: &mut Chat, cancel: &AtomicBool) -> Result<(), String> {
    let s = app.settings.lock().unwrap().clone();
    if chat.model.is_empty() {
        chat.model = s.model.clone();
    }
    if chat.model.is_empty() {
        return Err("Kein Modell gewählt. Installiere eins unter Modelle.".into());
    }
    let mut tool_defs = tools::builtin();
    tool_defs.extend(app.mcp.read().await.ollama_tools());
    let mut last_prompt = 0u64;

    for _ in 0..s.max_steps {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let mut msgs = vec![json!({"role": "system", "content": system_prompt(app, chat)})];
        msgs.extend(chat.messages.iter().cloned());
        let mut body = json!({"model": chat.model, "messages": msgs, "stream": true, "options": {"num_ctx": s.num_ctx}});
        if !tool_defs.is_empty() {
            body["tools"] = json!(tool_defs);
        }
        let (mut content, mut thinking, mut calls) = (String::new(), String::new(), Vec::<Value>::new());
        let resp = app.http.post(format!("{}/api/chat", s.ollama_url)).json(&body).send().await.map_err(ollama::conn_err)?;
        let r = ollama::ndjson(resp, |v| {
            if cancel.load(Ordering::Relaxed) {
                return false;
            }
            let m = &v["message"];
            if let Some(t) = m["thinking"].as_str().filter(|t| !t.is_empty()) {
                thinking.push_str(t);
                emit(h, &chat.id, "thinking", json!({"text": t}));
            }
            if let Some(t) = m["content"].as_str().filter(|t| !t.is_empty()) {
                content.push_str(t);
                emit(h, &chat.id, "token", json!({"text": t}));
            }
            if let Some(tc) = m["tool_calls"].as_array() {
                calls.extend(tc.iter().cloned());
            }
            if v["done"] == true {
                last_prompt = v["prompt_eval_count"].as_u64().unwrap_or(0) + v["eval_count"].as_u64().unwrap_or(0);
                emit(h, &chat.id, "usage", json!({"used": last_prompt, "max": s.num_ctx}));
            }
            true
        })
        .await;
        if let Err(e) = r {
            if e.contains("does not support tools") && !tool_defs.is_empty() {
                tool_defs.clear();
                emit(h, &chat.id, "info", json!({"message": format!("{} kann keine Tools nutzen – Chat ohne Tools.", chat.model)}));
                continue;
            }
            return Err(e);
        }
        let mut msg = json!({"role": "assistant", "content": content});
        if !thinking.is_empty() {
            msg["thinking"] = json!(thinking);
        }
        if !calls.is_empty() {
            msg["tool_calls"] = json!(calls);
        }
        chat.messages.push(msg);
        if calls.is_empty() {
            break;
        }
        for c in calls {
            let name = c["function"]["name"].as_str().unwrap_or("").to_string();
            let mut args = c["function"]["arguments"].clone();
            if let Some(s) = args.as_str() {
                args = serde_json::from_str(s).unwrap_or(json!({}));
            }
            emit(h, &chat.id, "tool_start", json!({"name": name, "args": args}));
            let out = if cancel.load(Ordering::Relaxed) { "Error: stopped by user".into() } else { tools::execute(app, h, chat, &name, &args).await };
            emit(h, &chat.id, "tool_end", json!({"name": name, "result": out.chars().take(4000).collect::<String>()}));
            chat.messages.push(json!({"role": "tool", "tool_name": name, "content": out}));
        }
        let _ = store::save_chat(&app.dir, chat);
    }
    if s.autocompact && last_prompt as f64 > s.num_ctx as f64 * 0.8 {
        emit(h, &chat.id, "info", json!({"message": "Kontext fast voll – Autocompact läuft…"}));
        compact(app, h, chat).await?;
    }
    Ok(())
}

/// Replace the history by a model-written summary.
pub async fn compact(app: &App, h: &AppHandle, chat: &mut Chat) -> Result<(), String> {
    if chat.messages.len() < 2 {
        emit(h, &chat.id, "info", json!({"message": "Nichts zu komprimieren."}));
        return Ok(());
    }
    let s = app.settings.lock().unwrap().clone();
    let mut msgs: Vec<Value> = chat.messages.iter().map(|m| {
        // Flatten tool traffic to plain text so any model can summarise it.
        let role = m["role"].as_str().unwrap_or("user");
        let content = m["content"].as_str().unwrap_or("");
        match role {
            "tool" => json!({"role": "user", "content": format!("[tool {} result]\n{}", m["tool_name"].as_str().unwrap_or(""), content.chars().take(3000).collect::<String>())}),
            _ if m.get("tool_calls").is_some() => json!({"role": "assistant", "content": format!("{content}\n[tool calls: {}]", m["tool_calls"])}),
            _ => json!({"role": role, "content": content}),
        }
    }).collect();
    msgs.push(json!({"role": "user", "content": "Summarize this conversation so far for yourself so you can continue the work. \
        Keep: the user's goals, decisions, file paths, commands run and their outcome, open tasks. Be concise. Write in the user's language."}));
    let r: Value = app
        .http
        .post(format!("{}/api/chat", s.ollama_url))
        .json(&json!({"model": chat.model, "messages": msgs, "stream": false, "options": {"num_ctx": s.num_ctx}}))
        .send()
        .await
        .map_err(ollama::conn_err)?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    let summary = r["message"]["content"].as_str().filter(|s| !s.trim().is_empty()).ok_or("Zusammenfassung fehlgeschlagen")?;
    let before = chat.messages.len();
    chat.messages = vec![
        json!({"role": "user", "content": format!("[Zusammenfassung des bisherigen Chats]\n{summary}")}),
        json!({"role": "assistant", "content": "Verstanden. Ich mache dort weiter."}),
    ];
    emit(h, &chat.id, "info", json!({"message": format!("Komprimiert: {before} Nachrichten → Zusammenfassung.")}));
    Ok(())
}
