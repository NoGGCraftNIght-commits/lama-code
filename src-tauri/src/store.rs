//! Settings (plain JSON) and chats (encrypted, read-only files; private chats only in memory).

use crate::crypto::{self, KeyFile};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use x25519_dalek::StaticSecret;

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Settings {
    pub theme: String, // "standard" | "glass"
    pub model: String,
    /// Small model for sub-agents and memory updates; empty = chat model.
    pub subagent_model: String,
    pub workspaces: Vec<String>,
    pub autocompact: bool,
    /// 0 = use the model's full context length.
    pub ctx_override: u32,
    pub ollama_url: String,
    pub max_steps: u32,
    pub browser_headless: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "standard".into(),
            model: String::new(),
            subagent_model: String::new(),
            workspaces: vec![],
            autocompact: true,
            ctx_override: 0,
            ollama_url: "http://127.0.0.1:11434".into(),
            max_steps: 50,
            browser_headless: false,
        }
    }
}

/// Files changed in one task: (absolute path, original content base64 or None if it did not exist).
pub type Checkpoint = Vec<(String, Option<String>)>;

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
pub struct Chat {
    pub id: String,
    pub title: String,
    pub model: String,
    pub workspace: Option<String>,
    /// Ollama-format messages plus display-only fields (thinking, diff, image, role "meta").
    pub messages: Vec<Value>,
    /// Messages replaced by /compact; shown, never sent.
    pub archive: Vec<Value>,
    /// Programs / exact commands / MCP tools / hosts the user allowed for this chat.
    pub allowed: Vec<String>,
    pub allow_writes: bool,
    /// "normal" | "auto" | "plan"
    pub mode: String,
    pub private: bool,
    pub skills: Vec<String>,
    pub todos: Value,
    pub checkpoints: Vec<Checkpoint>,
    /// Something happened since the last memory update.
    pub mem_dirty: bool,
    pub updated: u64,
}

#[derive(Serialize, Clone)]
pub struct ChatMeta {
    pub id: String,
    pub title: String,
    pub updated: u64,
    pub locked: bool,
    pub private: bool,
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() < 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

pub fn load_settings(dir: &Path) -> Settings {
    std::fs::read(dir.join("settings.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn save_settings(dir: &Path, s: &Settings) -> Result<(), String> {
    write_atomic(&dir.join("settings.json"), &serde_json::to_vec_pretty(s).unwrap(), false)
}

pub struct Store {
    dir: PathBuf,
    keys: Mutex<Option<KeyFile>>,
    secret: Mutex<Option<StaticSecret>>,
    /// Chats opened or created this session (all private chats live only here).
    cache: Mutex<HashMap<String, Chat>>,
    deleted: Mutex<HashSet<String>>,
}

impl Store {
    pub fn new(dir: PathBuf) -> Store {
        let keys = std::fs::read(dir.join("keys.json")).ok().and_then(|b| serde_json::from_slice(&b).ok());
        Store { dir, keys: Mutex::new(keys), secret: Mutex::new(None), cache: Default::default(), deleted: Default::default() }
    }

    fn chats_dir(&self) -> PathBuf {
        self.dir.join("chats")
    }

    fn path(&self, id: &str) -> PathBuf {
        self.chats_dir().join(format!("{id}.lama"))
    }

    pub fn status(&self) -> Value {
        serde_json::json!({
            "setup": self.keys.lock().unwrap().is_some(),
            "unlocked": self.secret.lock().unwrap().is_some(),
            "chat_dir": self.chats_dir().display().to_string(),
        })
    }

    /// First start: create the key pair and encrypt old plain-text chats.
    pub fn setup(&self, pw: &str) -> Result<(), String> {
        if self.keys.lock().unwrap().is_some() {
            return Err("Passwort ist schon gesetzt.".into());
        }
        if pw.chars().count() < 6 {
            return Err("Passwort muss mindestens 6 Zeichen haben.".into());
        }
        let kf = crypto::create_keys(pw)?;
        write_atomic(&self.dir.join("keys.json"), &serde_json::to_vec_pretty(&kf).unwrap(), false)?;
        *self.secret.lock().unwrap() = Some(crypto::unlock(&kf, pw)?);
        *self.keys.lock().unwrap() = Some(kf);
        // Migrate v0.1 plain chats.
        for e in std::fs::read_dir(self.chats_dir()).into_iter().flatten().flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) == Some("json") {
                if let Some(c) = std::fs::read(&p).ok().and_then(|b| serde_json::from_slice::<Chat>(&b).ok()) {
                    self.save(&c)?;
                    let _ = std::fs::remove_file(&p);
                }
            }
        }
        Ok(())
    }

    pub fn unlock(&self, pw: &str) -> Result<(), String> {
        let kf = self.keys.lock().unwrap().clone().ok_or("Noch kein Passwort gesetzt.")?;
        *self.secret.lock().unwrap() = Some(crypto::unlock(&kf, pw)?);
        Ok(())
    }

    pub fn lock(&self) {
        *self.secret.lock().unwrap() = None;
        self.cache.lock().unwrap().retain(|_, c| c.private);
    }

    fn read_disk(&self, id: &str) -> Result<Chat, String> {
        let data = std::fs::read(self.path(id)).map_err(|e| e.to_string())?;
        let sec = self.secret.lock().unwrap();
        let sk = sec.as_ref().ok_or("Chats sind gesperrt.")?;
        serde_json::from_slice(&crypto::open(sk, &data)?).map_err(|e| e.to_string())
    }

    pub fn list(&self) -> Vec<ChatMeta> {
        let cache = self.cache.lock().unwrap().clone();
        let deleted = self.deleted.lock().unwrap().clone();
        let mut out: Vec<ChatMeta> = cache
            .values()
            .map(|c| ChatMeta { id: c.id.clone(), title: c.title.clone(), updated: c.updated, locked: false, private: c.private })
            .collect();
        for e in std::fs::read_dir(self.chats_dir()).into_iter().flatten().flatten() {
            let p = e.path();
            let Some(id) = p.file_stem().and_then(|s| s.to_str()).map(String::from) else { continue };
            if p.extension().and_then(|x| x.to_str()) != Some("lama") || cache.contains_key(&id) || deleted.contains(&id) {
                continue;
            }
            let mtime = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64).unwrap_or(0);
            match self.read_disk(&id) {
                Ok(c) => {
                    out.push(ChatMeta { id: c.id.clone(), title: c.title.clone(), updated: c.updated, locked: false, private: false });
                    self.cache.lock().unwrap().insert(id, c);
                }
                Err(_) => out.push(ChatMeta { id, title: String::new(), updated: mtime, locked: true, private: false }),
            }
        }
        out.sort_by(|a, b| b.updated.cmp(&a.updated));
        out
    }

    pub fn load(&self, id: &str) -> Result<Chat, String> {
        if !valid_id(id) || self.deleted.lock().unwrap().contains(id) {
            return Err("Chat nicht gefunden.".into());
        }
        if let Some(c) = self.cache.lock().unwrap().get(id) {
            return Ok(c.clone());
        }
        let c = self.read_disk(id)?;
        self.cache.lock().unwrap().insert(id.into(), c.clone());
        Ok(c)
    }

    pub fn exists(&self, id: &str) -> bool {
        !self.deleted.lock().unwrap().contains(id)
    }

    /// Save; a deleted chat is never written again, a private one never touches the disk.
    pub fn save(&self, c: &Chat) -> Result<(), String> {
        if !valid_id(&c.id) {
            return Err("bad chat id".into());
        }
        if self.deleted.lock().unwrap().contains(&c.id) {
            return Ok(());
        }
        self.cache.lock().unwrap().insert(c.id.clone(), c.clone());
        if c.private {
            return Ok(());
        }
        let kf = self.keys.lock().unwrap().clone().ok_or("Bitte zuerst ein Passwort festlegen.")?;
        let sealed = crypto::seal(&kf, &serde_json::to_vec(c).unwrap())?;
        let d = self.chats_dir();
        std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700));
        }
        write_atomic(&self.path(&c.id), &sealed, true)
    }

    /// Non-private chats of this session whose memory update is pending.
    pub fn dirty_chats(&self) -> Vec<Chat> {
        self.cache.lock().unwrap().values().filter(|c| c.mem_dirty && !c.private && c.workspace.is_some()).cloned().collect()
    }

    pub fn delete(&self, id: &str) -> Result<(), String> {
        if !valid_id(id) {
            return Err("bad chat id".into());
        }
        self.deleted.lock().unwrap().insert(id.into());
        self.cache.lock().unwrap().remove(id);
        let p = self.path(id);
        if p.exists() {
            make_writable(&p);
            std::fs::remove_file(&p).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

fn make_writable(p: &Path) {
    if let Ok(m) = std::fs::metadata(p) {
        let mut perm = m.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        let _ = std::fs::set_permissions(p, perm);
    }
}

/// Write to a temp file then rename, so a crash never leaves a half-written file.
/// `readonly`: the final file is read-only (0400 on Unix).
fn write_atomic(path: &Path, data: &[u8], readonly: bool) -> Result<(), String> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("tmp");
    make_writable(&tmp);
    std::fs::write(&tmp, data).map_err(|e| e.to_string())?;
    if readonly {
        let mut perm = std::fs::metadata(&tmp).map_err(|e| e.to_string())?.permissions();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            perm.set_mode(0o400);
        }
        #[cfg(not(unix))]
        perm.set_readonly(true);
        std::fs::set_permissions(&tmp, perm).map_err(|e| e.to_string())?;
    }
    if cfg!(windows) && path.exists() {
        make_writable(path);
    }
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lama-store-{name}-{}", now()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn encrypted_readonly_private_and_deleted() {
        let d = tmpdir("a");
        let s = Store::new(d.clone());
        let c = Chat { id: "c1".into(), title: "Geheim".into(), ..Default::default() };
        assert!(s.save(&c).is_err(), "no keys yet");
        s.setup("passwort1").unwrap();
        s.save(&c).unwrap();
        let raw = std::fs::read(d.join("chats/c1.lama")).unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains("Geheim"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(d.join("chats/c1.lama")).unwrap().permissions().mode() & 0o777, 0o400);
        }
        // overwrite a read-only file works
        s.save(&Chat { title: "Neu".into(), ..c.clone() }).unwrap();
        // a fresh store is locked until the password is given
        let s2 = Store::new(d.clone());
        assert!(s2.list()[0].locked);
        assert!(s2.unlock("falsch").is_err());
        s2.unlock("passwort1").unwrap();
        assert_eq!(s2.load("c1").unwrap().title, "Neu");
        // private chats never hit the disk
        s2.save(&Chat { id: "p1".into(), private: true, ..Default::default() }).unwrap();
        assert!(!d.join("chats/p1.lama").exists());
        // a deleted chat is not written back by a late save
        s2.delete("c1").unwrap();
        s2.save(&Chat { id: "c1".into(), ..Default::default() }).unwrap();
        assert!(!d.join("chats/c1.lama").exists());
        let _ = std::fs::remove_dir_all(&d);
    }
}
