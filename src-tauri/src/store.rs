use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Settings {
    pub theme: String, // "standard" | "glass"
    pub model: String,
    pub workspaces: Vec<String>,
    pub autocompact: bool,
    pub num_ctx: u32,
    pub ollama_url: String,
    pub max_steps: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "standard".into(),
            model: String::new(),
            workspaces: vec![],
            autocompact: true,
            num_ctx: 16384,
            ollama_url: "http://127.0.0.1:11434".into(),
            max_steps: 30,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
pub struct Chat {
    pub id: String,
    pub title: String,
    pub model: String,
    pub workspace: Option<String>,
    /// Ollama-format messages: {role, content, tool_calls?, tool_name?}
    pub messages: Vec<Value>,
    /// Programs / exact commands / MCP tools the user allowed for this chat.
    pub allowed: Vec<String>,
    pub allow_writes: bool,
    /// Active skill names (their text goes into the system prompt).
    pub skills: Vec<String>,
    pub updated: u64,
}

#[derive(Serialize)]
pub struct ChatMeta {
    pub id: String,
    pub title: String,
    pub updated: u64,
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn chats_dir(dir: &Path) -> PathBuf {
    dir.join("chats")
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

pub fn load_settings(dir: &Path) -> Settings {
    std::fs::read(dir.join("settings.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_settings(dir: &Path, s: &Settings) -> Result<(), String> {
    write_atomic(&dir.join("settings.json"), &serde_json::to_vec_pretty(s).unwrap())
}

pub fn list_chats(dir: &Path) -> Vec<ChatMeta> {
    #[derive(Deserialize)]
    struct Head {
        id: String,
        #[serde(default)]
        title: String,
        #[serde(default)]
        updated: u64,
    }
    let mut out: Vec<ChatMeta> = std::fs::read_dir(chats_dir(dir))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| std::fs::read(e.path()).ok())
        .filter_map(|b| serde_json::from_slice::<Head>(&b).ok())
        .map(|h| ChatMeta { id: h.id, title: h.title, updated: h.updated })
        .collect();
    out.sort_by(|a, b| b.updated.cmp(&a.updated));
    out
}

pub fn load_chat(dir: &Path, id: &str) -> Result<Chat, String> {
    if !valid_id(id) {
        return Err("bad chat id".into());
    }
    let b = std::fs::read(chats_dir(dir).join(format!("{id}.json"))).map_err(|e| e.to_string())?;
    serde_json::from_slice(&b).map_err(|e| e.to_string())
}

pub fn save_chat(dir: &Path, c: &Chat) -> Result<(), String> {
    if !valid_id(&c.id) {
        return Err("bad chat id".into());
    }
    let d = chats_dir(dir);
    std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
    write_atomic(&d.join(format!("{}.json", c.id)), &serde_json::to_vec(c).unwrap())
}

pub fn delete_chat(dir: &Path, id: &str) -> Result<(), String> {
    if !valid_id(id) {
        return Err("bad chat id".into());
    }
    std::fs::remove_file(chats_dir(dir).join(format!("{id}.json"))).map_err(|e| e.to_string())
}

/// Write to a temp file then rename, so a crash never leaves a half-written chat.
fn write_atomic(path: &Path, data: &[u8]) -> Result<(), String> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, data).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}
