#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod agent;
mod claude_import;
mod mcp;
mod ollama;
mod safeguard;
mod store;
mod tools;

use claude_import::SlashCmd;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex};
use store::{Chat, Settings};
use tauri::{Emitter, Manager, State};

pub struct App {
    pub dir: PathBuf,
    pub cfg_dir: PathBuf,
    pub settings: Mutex<Settings>,
    pub http: reqwest::Client,
    pub mcp: tokio::sync::RwLock<mcp::Manager>,
    pub commands: Mutex<Vec<SlashCmd>>,
    pub pending: Mutex<HashMap<u64, (String, tokio::sync::oneshot::Sender<String>)>>,
    pub next_perm: AtomicU64,
    pub running: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

type S<'a> = State<'a, Arc<App>>;

fn builtin_cmds() -> Vec<SlashCmd> {
    [
        ("compact", "Verlauf zusammenfassen, um Kontext zu sparen"),
        ("autocompact", "Automatisches Komprimieren an/aus (on|off)"),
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

#[tauri::command]
fn save_settings(app: S, window: tauri::WebviewWindow, settings: Settings) -> Result<(), String> {
    apply_theme(&window, &settings.theme);
    store::save_settings(&app.dir, &settings)?;
    *app.settings.lock().unwrap() = settings;
    Ok(())
}

#[tauri::command]
fn list_chats(app: S) -> Vec<store::ChatMeta> {
    store::list_chats(&app.dir)
}

#[tauri::command]
fn load_chat(app: S, id: String) -> Result<Chat, String> {
    store::load_chat(&app.dir, &id)
}

#[tauri::command]
fn new_chat(app: S, workspace: Option<String>) -> Result<Chat, String> {
    let s = app.settings.lock().unwrap().clone();
    let c = Chat {
        id: format!("{:x}", store::now()),
        model: s.model,
        workspace: workspace.filter(|w| s.workspaces.contains(w)).or_else(|| s.workspaces.first().cloned()),
        updated: store::now(),
        ..Default::default()
    };
    store::save_chat(&app.dir, &c)?;
    Ok(c)
}

/// Update chat fields the UI may change (title, model, workspace).
#[tauri::command]
fn update_chat(app: S, id: String, title: Option<String>, model: Option<String>, workspace: Option<String>) -> Result<Chat, String> {
    if app.running.lock().unwrap().contains_key(&id) {
        return Err("Chat läuft gerade.".into());
    }
    let mut c = store::load_chat(&app.dir, &id)?;
    if let Some(t) = title {
        c.title = t;
    }
    if let Some(m) = model {
        c.model = m;
    }
    if let Some(w) = workspace {
        let allowed = app.settings.lock().unwrap().workspaces.contains(&w);
        if !allowed {
            return Err("Ordner ist kein freigegebener Arbeitsordner.".into());
        }
        c.workspace = Some(w);
        c.allowed.clear();
        c.allow_writes = false;
    }
    store::save_chat(&app.dir, &c)?;
    Ok(c)
}

#[tauri::command]
fn delete_chat(app: S, id: String) -> Result<(), String> {
    store::delete_chat(&app.dir, &id)
}

#[tauri::command]
async fn send_message(app: S<'_>, h: tauri::AppHandle, chat: String, text: String) -> Result<(), String> {
    let app = app.inner().clone();
    tauri::async_runtime::spawn(async move {
        let _ = agent::send(app, h, chat, text).await;
    });
    Ok(())
}

#[tauri::command]
fn stop(app: S, chat: String) {
    if let Some(c) = app.running.lock().unwrap().get(&chat) {
        c.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    // Deny any open permission prompt of this chat so the loop can end.
    let mut p = app.pending.lock().unwrap();
    let ids: Vec<u64> = p.iter().filter(|(_, (c, _))| c == &chat).map(|(id, _)| *id).collect();
    for id in ids {
        if let Some((_, tx)) = p.remove(&id) {
            let _ = tx.send("deny".into());
        }
    }
}

#[tauri::command]
fn permission_reply(app: S, id: u64, decision: String) {
    if let Some((_, tx)) = app.pending.lock().unwrap().remove(&id) {
        let _ = tx.send(decision);
    }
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
async fn pull_model(app: S<'_>, h: tauri::AppHandle, name: String) -> Result<(), String> {
    let base = app.settings.lock().unwrap().ollama_url.clone();
    let resp = app.http.post(format!("{base}/api/pull")).json(&json!({"model": name, "stream": true})).send().await.map_err(ollama::conn_err)?;
    ollama::ndjson(resp, |v| {
        let _ = h.emit("pull", json!({"name": name, "status": v["status"], "completed": v["completed"], "total": v["total"]}));
        true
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

fn apply_theme(window: &tauri::WebviewWindow, theme: &str) {
    let _ = window;
    let glass = theme == "glass";
    #[cfg(target_os = "macos")]
    {
        use window_vibrancy::*;
        if glass {
            let _ = apply_vibrancy(window, NSVisualEffectMaterial::Sidebar, None, None);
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
    let _ = glass;
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|a| {
            let dir = a.path().app_data_dir()?;
            let cfg_dir = a.path().app_config_dir()?;
            std::fs::create_dir_all(&dir)?;
            std::fs::create_dir_all(&cfg_dir)?;
            let settings = store::load_settings(&dir);
            if let Some(w) = a.get_webview_window("main") {
                apply_theme(&w, &settings.theme);
            }
            let app = Arc::new(App {
                dir,
                cfg_dir,
                settings: Mutex::new(settings),
                http: reqwest::Client::builder().user_agent("Mozilla/5.0 (compatible; LamaCode/0.1)").build()?,
                mcp: Default::default(),
                commands: Mutex::new(builtin_cmds()),
                pending: Default::default(),
                next_perm: AtomicU64::new(1),
                running: Default::default(),
            });
            a.manage(app.clone());
            let h = a.handle().clone();
            tauri::async_runtime::spawn(async move {
                load_plugins(app).await;
                let _ = h.emit("plugins-loaded", ());
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_settings, save_settings, list_chats, load_chat, new_chat, update_chat, delete_chat, send_message, stop,
            permission_reply, models, delete_model, library, pull_model, slash_commands, mcp_status, reload_plugins, config_dir
        ])
        .run(tauri::generate_context!())
        .expect("error while running Lama Code");
}
