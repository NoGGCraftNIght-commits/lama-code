#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod agent;
mod browser;
mod claude_import;
mod crypto;
mod mcp;
mod ollama;
mod safeguard;
mod store;
mod tools;
mod uploads;

use claude_import::SlashCmd;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use store::{Chat, Settings, Store};
use tauri::{Emitter, Manager, State};
use tokio_util::sync::CancellationToken;

pub type Emit = Box<dyn Fn(&str, Value) + Send + Sync>;

pub struct App {
    pub dir: PathBuf,
    pub cfg_dir: PathBuf,
    pub settings: Mutex<Settings>,
    pub http: reqwest::Client,
    pub mcp: tokio::sync::RwLock<mcp::Manager>,
    pub commands: Mutex<Vec<SlashCmd>>,
    pub pending: Mutex<HashMap<u64, (String, tokio::sync::oneshot::Sender<String>)>>,
    pub next_perm: AtomicU64,
    pub running: Mutex<HashMap<String, CancellationToken>>,
    pub store: Store,
    pub emit: Emit,
    /// model -> (context length, vision)
    pub model_cache: Mutex<HashMap<String, (u64, bool)>>,
    /// model -> context that fits in VRAM (measured once per run).
    pub ctx_fit: Mutex<HashMap<String, u64>>,
    pub browser: tokio::sync::Mutex<Option<browser::Browser>>,
}

impl App {
    pub fn new(dir: PathBuf, cfg_dir: PathBuf, emit: Emit) -> App {
        App {
            settings: Mutex::new(store::load_settings(&dir)),
            ctx_fit: Mutex::new(std::fs::read(dir.join("ctx_fit.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()),
            store: Store::new(dir.clone()),
            dir,
            cfg_dir,
            http: reqwest::Client::builder()
                .user_agent("Mozilla/5.0 (compatible; LamaCode/0.2)")
                .redirect(tools::redirect_policy())
                .build()
                .expect("http client"),
            mcp: Default::default(),
            commands: Mutex::new(builtin_cmds()),
            pending: Default::default(),
            next_perm: AtomicU64::new(1),
            running: Default::default(),
            emit,
            model_cache: Default::default(),
            browser: Default::default(),
        }
    }

    /// Stop a chat's run and deny its open permission prompts.
    pub fn stop(&self, chat: &str) {
        if let Some(c) = self.running.lock().unwrap().get(chat) {
            c.cancel();
        }
        let mut p = self.pending.lock().unwrap();
        let ids: Vec<u64> = p.iter().filter(|(_, (c, _))| c == chat).map(|(id, _)| *id).collect();
        for id in ids {
            if let Some((_, tx)) = p.remove(&id) {
                let _ = tx.send("deny".into());
            }
        }
    }

    pub fn delete_chat(&self, id: &str) -> Result<(), String> {
        self.stop(id);
        self.store.delete(id)
    }
}

type S<'a> = State<'a, Arc<App>>;

fn builtin_cmds() -> Vec<SlashCmd> {
    [
        ("compact", "Verlauf zusammenfassen, um Kontext zu sparen"),
        ("autocompact", "Automatisches Komprimieren an/aus (on|off)"),
        ("auto", "Auto-Modus: alles ohne Nachfrage, außer sehr gefährlichen Befehlen"),
        ("plan", "Plan-Modus: nur lesen und einen Plan vorschlagen"),
        ("normal", "Normaler Modus mit Nachfragen"),
        ("model", "Modell anzeigen oder wechseln: /model <name>"),
        ("memory", "Projekt-Memory (.lama/MEMORY.md) anzeigen"),
        ("init", "Projekt analysieren und Memory anlegen"),
        ("undo", "Dateiänderungen der letzten Aufgabe zurücknehmen"),
        ("clear", "Chat-Verlauf leeren"),
        ("help", "Alle Befehle anzeigen"),
    ]
    .into_iter()
    .map(|(n, d)| SlashCmd { name: n.into(), description: d.into(), kind: "builtin".into(), body: String::new() })
    .collect()
}

/// (Re)load Claude Code plugins, skills and MCP servers.
async fn load_plugins(app: Arc<App>) {
    let imp = claude_import::import(&app.cfg_dir);
    let mut cmds = builtin_cmds();
    cmds.extend(imp.commands);
    *app.commands.lock().unwrap() = cmds;
    let m = mcp::Manager::start(imp.servers, app.http.clone()).await;
    *app.mcp.write().await = m;
}

#[tauri::command]
fn get_settings(app: S) -> Settings {
    app.settings.lock().unwrap().clone()
}

/// Merge only the given fields, so a stale UI copy never overwrites other settings.
#[tauri::command]
fn patch_settings(app: S, window: tauri::WebviewWindow, patch: Value) -> Result<Settings, String> {
    let mut s = app.settings.lock().unwrap();
    let mut v = serde_json::to_value(&*s).unwrap();
    if let (Some(o), Some(p)) = (v.as_object_mut(), patch.as_object()) {
        for (k, val) in p {
            o.insert(k.clone(), val.clone());
        }
    }
    let new: Settings = serde_json::from_value(v).map_err(|e| e.to_string())?;
    if new.theme != s.theme {
        apply_theme(&window, &new.theme);
    }
    store::save_settings(&app.dir, &new)?;
    *s = new.clone();
    Ok(new)
}

#[tauri::command]
fn store_status(app: S) -> Value {
    app.store.status()
}

#[tauri::command]
fn setup_password(app: S, password: String) -> Result<(), String> {
    app.store.setup(&password)
}

#[tauri::command]
fn unlock(app: S, password: String) -> Result<(), String> {
    app.store.unlock(&password)
}

#[tauri::command]
fn lock(app: S) {
    app.store.lock()
}

#[tauri::command]
fn list_chats(app: S) -> Vec<store::ChatMeta> {
    app.store.list()
}

#[tauri::command]
fn load_chat(app: S, id: String) -> Result<Chat, String> {
    app.store.load(&id)
}

#[tauri::command]
fn new_chat(app: S, workspace: Option<String>, private: bool) -> Result<Chat, String> {
    let s = app.settings.lock().unwrap().clone();
    let c = Chat {
        id: format!("{:x}", store::now()),
        model: s.model,
        workspace: workspace.filter(|w| s.workspaces.contains(w)).or_else(|| s.workspaces.first().cloned()),
        mode: "normal".into(),
        private,
        updated: store::now(),
        ..Default::default()
    };
    app.store.save(&c)?;
    Ok(c)
}

/// Update chat fields the UI may change.
#[tauri::command]
fn update_chat(app: S, id: String, title: Option<String>, model: Option<String>, workspace: Option<String>, mode: Option<String>) -> Result<Chat, String> {
    if app.running.lock().unwrap().contains_key(&id) {
        return Err("Chat läuft gerade.".into());
    }
    let mut c = app.store.load(&id)?;
    if let Some(t) = title {
        c.title = t;
    }
    if let Some(m) = model {
        c.model = m;
    }
    if let Some(m) = mode.filter(|m| ["normal", "auto", "plan"].contains(&m.as_str())) {
        c.mode = m;
    }
    if let Some(w) = workspace {
        if !app.settings.lock().unwrap().workspaces.contains(&w) {
            return Err("Ordner ist kein freigegebener Arbeitsordner.".into());
        }
        c.workspace = Some(w);
        c.allowed.clear();
        c.allow_writes = false;
    }
    app.store.save(&c)?;
    Ok(c)
}

#[tauri::command]
fn delete_chat(app: S, id: String) -> Result<(), String> {
    app.delete_chat(&id)
}

#[tauri::command]
fn send_message(app: S, chat: String, text: String, attachments: Option<Vec<uploads::Attach>>) {
    let app = app.inner().clone();
    tauri::async_runtime::spawn(async move {
        let _ = agent::send(app, chat, text, attachments.unwrap_or_default()).await;
    });
}

#[tauri::command]
fn stop(app: S, chat: String) {
    app.stop(&chat)
}

#[tauri::command]
fn permission_reply(app: S, id: u64, decision: String) {
    if let Some((_, tx)) = app.pending.lock().unwrap().remove(&id) {
        let _ = tx.send(decision);
    }
}

#[tauri::command]
fn undo(app: S, chat: String) -> Result<String, String> {
    if app.running.lock().unwrap().contains_key(&chat) {
        return Err("Chat läuft gerade.".into());
    }
    let mut c = app.store.load(&chat)?;
    let m = agent::undo(&mut c);
    c.messages.push(json!({"role": "meta", "undo": m}));
    app.store.save(&c)?;
    Ok(m)
}

/// End of a session (chat switched, new chat, app closing): update the project memory.
#[tauri::command]
fn end_session(app: S, chat: String) {
    let app = app.inner().clone();
    tauri::async_runtime::spawn(async move {
        if app.running.lock().unwrap().contains_key(&chat) {
            return;
        }
        let Ok(mut c) = app.store.load(&chat) else { return };
        match agent::update_memory(&app, &mut c).await {
            Ok(true) => {
                let _ = app.store.save(&c);
                (app.emit)("agent", json!({"chat": chat, "kind": "memory", "message": "Projekt-Memory aktualisiert."}));
            }
            Ok(false) => {}
            Err(e) => (app.emit)("agent", json!({"chat": chat, "kind": "memory", "message": format!("Memory-Update fehlgeschlagen: {e}")})),
        }
    });
}

/// Files of the chat's workspace for @-mentions.
#[tauri::command]
fn list_files(app: S, chat: String) -> Vec<String> {
    let Ok(c) = app.store.load(&chat) else { return vec![] };
    let Some(ws) = c.workspace.map(PathBuf::from) else { return vec![] };
    let skip = [".git", "node_modules", "target", ".lama", "dist", "build", ".venv", "venv", "__pycache__"];
    let mut out = vec![];
    let mut stack = vec![ws.clone()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if skip.contains(&name.as_str()) {
                continue;
            }
            let p = e.path();
            let rel = p.strip_prefix(&ws).unwrap_or(&p).to_string_lossy().replace('\\', "/");
            if p.is_dir() {
                stack.push(p);
                out.push(format!("{rel}/"));
            } else {
                out.push(rel);
            }
            if out.len() >= 5000 {
                return out;
            }
        }
    }
    out.sort();
    out
}

#[tauri::command]
async fn models(app: S<'_>) -> Result<Value, String> {
    let base = app.settings.lock().unwrap().ollama_url.clone();
    ollama::tags(&app.http, &base).await
}

#[tauri::command]
async fn delete_model(app: S<'_>, name: String) -> Result<(), String> {
    let base = app.settings.lock().unwrap().ollama_url.clone();
    ollama::delete(&app.http, &base, &name).await
}

#[tauri::command]
async fn library(app: S<'_>, q: String) -> Result<Vec<ollama::LibModel>, String> {
    ollama::library(&app.http, &q).await
}

#[tauri::command]
async fn pull_model(app: S<'_>, name: String) -> Result<(), String> {
    let base = app.settings.lock().unwrap().ollama_url.clone();
    let resp = app.http.post(format!("{base}/api/pull")).json(&json!({"model": name, "stream": true})).send().await.map_err(ollama::conn_err)?;
    let app = app.inner().clone();
    ollama::ndjson(resp, &CancellationToken::new(), |v| {
        (app.emit)("pull", json!({"name": name, "status": v["status"], "completed": v["completed"], "total": v["total"]}));
    })
    .await
}

#[tauri::command]
fn slash_commands(app: S) -> Vec<SlashCmd> {
    app.commands.lock().unwrap().clone()
}

#[tauri::command]
async fn mcp_status(app: S<'_>) -> Result<Vec<mcp::Status>, String> {
    Ok(app.mcp.read().await.status.clone())
}

#[tauri::command]
async fn reload_plugins(app: S<'_>) -> Result<Vec<mcp::Status>, String> {
    load_plugins(app.inner().clone()).await;
    Ok(app.mcp.read().await.status.clone())
}

#[tauri::command]
fn config_dir(app: S) -> String {
    app.cfg_dir.join("mcp.json").display().to_string()
}

#[tauri::command]
fn platform() -> &'static str {
    std::env::consts::OS
}

fn apply_theme(window: &tauri::WebviewWindow, theme: &str) {
    let glass = theme == "glass";
    // Glass draws its own macOS-style title bar on Linux/Windows.
    #[cfg(not(target_os = "macos"))]
    let _ = window.set_decorations(!glass);
    #[cfg(target_os = "macos")]
    {
        use window_vibrancy::*;
        if glass {
            let _ = apply_vibrancy(window, NSVisualEffectMaterial::Sidebar, None, Some(12.0));
        } else {
            let _ = clear_vibrancy(window);
        }
    }
    #[cfg(target_os = "windows")]
    {
        use window_vibrancy::*;
        if glass {
            if apply_mica(window, None).is_err() {
                let _ = apply_acrylic(window, Some((255, 255, 255, 60)));
            }
        } else {
            let _ = clear_mica(window);
            let _ = clear_acrylic(window);
        }
    }
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|a| {
            let dir = a.path().app_data_dir()?;
            let cfg_dir = a.path().app_config_dir()?;
            std::fs::create_dir_all(&dir)?;
            std::fs::create_dir_all(&cfg_dir)?;
            let h = a.handle().clone();
            let app = Arc::new(App::new(dir, cfg_dir, Box::new(move |ev, v| {
                let _ = h.emit(ev, v);
            })));
            if let Some(w) = a.get_webview_window("main") {
                apply_theme(&w, &app.settings.lock().unwrap().theme);
            }
            a.manage(app.clone());
            let h = a.handle().clone();
            tauri::async_runtime::spawn(async move {
                load_plugins(app).await;
                let _ = h.emit("plugins-loaded", ());
            });
            Ok(())
        })
        .on_window_event(|w, e| {
            // Closing: write the project memory of this session first (max 90 s).
            if let tauri::WindowEvent::CloseRequested { api, .. } = e {
                let app = w.state::<Arc<App>>().inner().clone();
                let dirty = app.store.dirty_chats();
                if dirty.is_empty() {
                    return;
                }
                api.prevent_close();
                let _ = w.emit("closing", ());
                let h = w.app_handle().clone();
                tauri::async_runtime::spawn(async move {
                    let job = async {
                        for mut c in dirty {
                            if agent::update_memory(&app, &mut c).await.unwrap_or(false) {
                                let _ = app.store.save(&c);
                            }
                        }
                    };
                    let _ = tokio::time::timeout(std::time::Duration::from_secs(90), job).await;
                    h.exit(0);
                });
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_settings, patch_settings, store_status, setup_password, unlock, lock, list_chats, load_chat, new_chat,
            update_chat, delete_chat, send_message, stop, permission_reply, undo, end_session, list_files, models,
            delete_model, library, pull_model, slash_commands, mcp_status, reload_plugins, config_dir, platform
        ])
        .run(tauri::generate_context!())
        .expect("error while running Lama Code");
}
