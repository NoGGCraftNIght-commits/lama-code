//! Import MCP servers, skills and slash commands from Claude Code's config.

use serde::Serialize;
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Serialize, Clone)]
pub struct SlashCmd {
    pub name: String,
    pub description: String,
    /// "builtin" | "skill" | "command"
    pub kind: String,
    #[serde(skip)]
    pub body: String,
}

#[derive(Default)]
pub struct Imported {
    /// (name, source label, config)
    pub servers: Vec<(String, String, Value)>,
    pub commands: Vec<SlashCmd>,
}

fn read_json(p: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(p).ok()?).ok()
}

/// Split `---\nfrontmatter\n---\nbody`; returns (description, body).
fn frontmatter(text: &str) -> (String, String) {
    let t = text.trim_start_matches('\u{feff}');
    if let Some(rest) = t.strip_prefix("---") {
        if let Some(end) = rest.find("\n---") {
            let fm = &rest[..end];
            let body = rest[end + 4..].trim_start_matches(['-', '\r', '\n']).to_string();
            let desc = fm
                .lines()
                .find_map(|l| l.trim().strip_prefix("description:"))
                .map(|d| d.trim().trim_matches(['"', '\'']).to_string())
                .unwrap_or_default();
            return (desc, body);
        }
    }
    (String::new(), t.to_string())
}

/// Replace ${CLAUDE_PLUGIN_ROOT} in every string of a JSON value.
fn subst(v: &mut Value, root: &str) {
    match v {
        Value::String(s) => *s = s.replace("${CLAUDE_PLUGIN_ROOT}", root),
        Value::Array(a) => a.iter_mut().for_each(|x| subst(x, root)),
        Value::Object(o) => o.values_mut().for_each(|x| subst(x, root)),
        _ => {}
    }
}

fn add_servers(out: &mut Imported, map: Option<&Value>, source: &str, root: Option<&str>) {
    let Some(map) = map.and_then(Value::as_object) else { return };
    for (name, cfg) in map {
        if out.servers.iter().any(|(n, _, _)| n == name) {
            continue;
        }
        let mut cfg = cfg.clone();
        if let Some(r) = root {
            subst(&mut cfg, r);
        }
        out.servers.push((name.clone(), source.into(), cfg));
    }
}

fn add_md_dir(out: &mut Imported, dir: &Path, prefix: &str) {
    // skills/<name>/SKILL.md
    for e in std::fs::read_dir(dir.join("skills")).into_iter().flatten().flatten() {
        let Ok(text) = std::fs::read_to_string(e.path().join("SKILL.md")) else { continue };
        let (description, body) = frontmatter(&text);
        let name = format!("{prefix}{}", e.file_name().to_string_lossy());
        out.commands.push(SlashCmd { name, description, kind: "skill".into(), body });
    }
    // commands/<name>.md
    for e in std::fs::read_dir(dir.join("commands")).into_iter().flatten().flatten() {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("md") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&p) else { continue };
        let (description, body) = frontmatter(&text);
        let name = format!("{prefix}{}", p.file_stem().unwrap().to_string_lossy());
        out.commands.push(SlashCmd { name, description, kind: "command".into(), body });
    }
}

pub fn import(app_config: &Path) -> Imported {
    let mut out = Imported::default();
    // Lama Code's own servers win over imported ones with the same name.
    add_servers(&mut out, read_json(&app_config.join("mcp.json")).as_ref().and_then(|v| v.get("mcpServers")), "lama-code", None);
    let Some(home) = dirs::home_dir() else { return out };
    let claude: PathBuf = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).unwrap_or_else(|| home.join(".claude"));

    if let Some(cj) = read_json(&home.join(".claude.json")) {
        add_servers(&mut out, cj.get("mcpServers"), "claude", None);
        if let Some(projects) = cj.get("projects").and_then(Value::as_object) {
            for (path, p) in projects {
                add_servers(&mut out, p.get("mcpServers"), &format!("claude project {path}"), None);
            }
        }
    }

    add_md_dir(&mut out, &claude, "");

    let enabled = read_json(&claude.join("settings.json")).and_then(|s| s.get("enabledPlugins").cloned()).unwrap_or(Value::Null);
    if let Some(plugins) = read_json(&claude.join("plugins/installed_plugins.json")).and_then(|v| v.get("plugins").cloned()) {
        for (key, installs) in plugins.as_object().into_iter().flatten() {
            if enabled.get(key).and_then(Value::as_bool) != Some(true) {
                continue;
            }
            let Some(root) = installs.as_array().and_then(|a| a.last()).and_then(|i| i.get("installPath")).and_then(Value::as_str) else { continue };
            let root_p = Path::new(root);
            let plugin = key.split('@').next().unwrap_or(key);
            let src = format!("plugin {plugin}");
            if let Some(m) = read_json(&root_p.join(".mcp.json")) {
                let servers = m.get("mcpServers").cloned().unwrap_or(m);
                add_servers(&mut out, Some(&servers), &src, Some(root));
            }
            if let Some(pj) = read_json(&root_p.join(".claude-plugin/plugin.json")) {
                if pj.get("mcpServers").is_some_and(Value::is_object) {
                    add_servers(&mut out, pj.get("mcpServers"), &src, Some(root));
                }
            }
            add_md_dir(&mut out, root_p, &format!("{plugin}:"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn frontmatter_parses() {
        let (d, b) = super::frontmatter("---\nname: x\ndescription: \"Does X\"\n---\n\n# Body\ntext");
        assert_eq!(d, "Does X");
        assert_eq!(b, "# Body\ntext");
    }
}

#[cfg(test)]
mod smoke {
    /// Runs against the real ~/.claude of whoever runs the tests; must never panic.
    #[test]
    fn import_real_config() {
        let i = super::import(&std::env::temp_dir());
        for c in &i.commands {
            println!("/{} ({})", c.name, c.kind);
        }
        for (n, s, _) in &i.servers {
            println!("mcp {n} from {s}");
        }
    }
}
