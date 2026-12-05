# Lama Code

Ein lokaler KI-Coding-Agent für **Ollama** – als Desktop-App für Linux, macOS und Windows.
Ähnlich wie Claude Code, aber mit deinen eigenen Modellen auf deinem Rechner.

- Modelle von ollama.com durchsuchen und mit einem Klick installieren
- Arbeitsordner festlegen, in denen der Agent arbeiten darf
- Befehle ausführen – mit strengem Sicherheits-Check und Nachfrage
- Internet-Zugriff per Tool (`web_search`, `web_fetch`)
- Chats links in der Seitenleiste, gespeichert auf deinem Rechner
- MCP-Server, Skills und Slash-Commands – **automatisch aus Claude Code importiert**
- `/compact` und `/autocompact`
- Zwei Designs: **Standard** (ruhig, wie Claude Code / Codex) und **Glass** (durchscheinend wie macOS)
- Schnell: Rust-Backend, UI ohne Framework, Release-Build mit LTO

Voraussetzungen: siehe [requirements.md](requirements.md).

## Download

Fertige Dateien unter [Releases](https://github.com/NoGGCraftNIght-commits/lama-code/releases):

| System | Datei |
|--------|-------|
| Linux | `.AppImage` (ausführbar machen: `chmod +x`, starten), `.deb` |
| Windows | `.exe` (Installer) oder `.msi` |
| macOS (Apple Silicon) | `Lama-Code-macOS.app.zip` (entpacken, `Lama Code.app` in Programme ziehen) oder `.dmg` |

macOS: die App ist nicht signiert. Beim ersten Start Rechtsklick → Öffnen, oder `xattr -dr com.apple.quarantine "/Applications/Lama Code.app"`.

Neues Release: Tag pushen (`git tag v0.1.1 && git push --tags`), die Action baut und hängt alles an.

## Aus dem Quellcode starten

```sh
git clone https://github.com/NoGGCraftNIght-commits/lama-code
cd lama-code/src-tauri
cargo run --release
```

Installer bauen (`.deb`, `.rpm`, `.AppImage`, `.dmg`, `.msi`, `.exe`):

```sh
cargo install tauri-cli --version "^2" --locked
cd src-tauri
cargo tauri build
```

Die Dateien liegen dann in `src-tauri/target/release/bundle/`.
Die GitHub Action `.github/workflows/build.yml` baut sie für alle drei Systeme automatisch.

## Erste Schritte

1. Ollama starten (`ollama serve`).
2. **Einstellungen → Arbeitsordner → Ordner hinzufügen…** und einen Projektordner wählen.
3. **Modelle**: z. B. `qwen3` suchen und eine Größe (`8b`) installieren. Der Fortschritt läuft mit.
4. **Neuer Chat** (Ctrl/Cmd + N), oben Ordner und Modell wählen, losschreiben.

## So funktioniert es

### Der Agent

Bei jeder Nachricht schickt Lama Code den Verlauf plus einen System-Prompt an Ollama (`/api/chat`, gestreamt).
Ruft das Modell ein Tool auf, führt die App es aus, hängt das Ergebnis an und fragt das Modell erneut –
bis es fertig ist (max. Schritte einstellbar, Standard 30). Mit **Stopp** brichst du jederzeit ab.

Eingebaute Tools:

| Tool | Was es tut |
|------|-----------|
| `run_command` | Shell-Befehl im Arbeitsordner (`sh -c` bzw. `cmd /C`), Timeout 5 min |
| `read_file` | Datei im Arbeitsordner lesen |
| `write_file` | Datei im Arbeitsordner schreiben (fragt nach) |
| `list_dir` | Ordner auflisten |
| `web_search` | Websuche über DuckDuckGo |
| `web_fetch` | Webseite laden und als Text zurückgeben |
| `mcp__<server>__<tool>` | jedes Tool eines verbundenen MCP-Servers |

Kann ein Modell keine Tools, chattet Lama Code automatisch ohne Tools weiter.

### Sicherheit (Safeguard)

Standard ist **Nachfragen**. Ohne Nachfrage läuft nur, was sicher nur liest:

- Erlaubt ohne Frage: `ls`, `cat`, `head`, `tail`, `grep`, `rg`, `find` (ohne `-exec`/`-delete`), `git status|log|diff|show|…`, `pwd`, `wc`, `tree` und ähnliche – **und** nur, wenn alle Pfade im Arbeitsordner liegen.
- Alles mit Pipes, Umleitungen, Variablen oder Verkettung (`| > < ; & $ \``) → Nachfrage.
- Jedes andere Programm (`cargo`, `python`, `npm`, `git commit`, …) → Nachfrage.
- Gefährliches (`rm`, `sudo`, `dd`, `mkfs`, `curl … | sh`, `git push --force`, `/etc/`, `~/.ssh`, …) → **rote Warnung**, nur „Einmal erlauben“ oder „Ablehnen“.
- Dateien: Pfade werden aufgelöst (auch Symlinks). Alles außerhalb des Arbeitsordners wird abgelehnt.
- Datei schreiben, MCP-Tools und Zugriffe aufs lokale Netzwerk fragen ebenfalls nach.

Im Dialog: **Einmal erlauben**, **Für diesen Chat erlauben** (merkt sich das Programm bzw. Tool für diesen Chat) oder **Ablehnen**.
Lehnst du ab, bekommt das Modell gesagt, dass es den Befehl nicht wiederholen soll.

Code: [`src-tauri/src/safeguard.rs`](src-tauri/src/safeguard.rs) (mit Tests).

### Claude-Code-Import (Plugins, Skills, MCP)

Beim Start (und mit **Plugins & MCP → Neu laden**) liest Lama Code:

| Quelle | Was |
|--------|-----|
| `~/.claude.json` → `mcpServers` und `projects.*.mcpServers` | MCP-Server |
| `~/.claude/settings.json` → `enabledPlugins` | welche Plugins aktiv sind |
| `~/.claude/plugins/installed_plugins.json` | wo die Plugins liegen |
| `<plugin>/.mcp.json`, `<plugin>/.claude-plugin/plugin.json` | MCP-Server der Plugins (`${CLAUDE_PLUGIN_ROOT}` wird ersetzt) |
| `<plugin>/skills/*/SKILL.md`, `~/.claude/skills/*/SKILL.md` | Skills → `/plugin:skill` |
| `<plugin>/commands/*.md`, `~/.claude/commands/*.md` | Slash-Commands (`$ARGUMENTS` wird ersetzt) |

`CLAUDE_CONFIG_DIR` wird beachtet. Eigene Server kommen in `mcp.json` im Konfig-Ordner von Lama Code
(Pfad steht unter **Plugins & MCP**), gleiches Format wie bei Claude Code:

```json
{ "mcpServers": {
    "files": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "/home/me/code"] },
    "remote": { "type": "http", "url": "https://example.com/mcp", "headers": { "Authorization": "Bearer …" } }
} }
```

Transporte: `stdio` und Streamable HTTP. Altes SSE-only wird nicht unterstützt.

Ein **Skill** (z. B. `/ponytail:ponytail`) wird für den Chat aktiviert: sein Text kommt in den System-Prompt.
Ein **Command** wird als Nachricht an das Modell geschickt.

### Slash-Befehle

| Befehl | Wirkung |
|--------|---------|
| `/compact` | Das Modell fasst den Verlauf zusammen; der Verlauf wird durch die Zusammenfassung ersetzt. |
| `/autocompact [on\|off]` | Automatisch komprimieren, wenn der Kontext über 80 % von `num_ctx` liegt. |
| `/clear` | Verlauf und aktive Skills des Chats leeren. |
| `/help` | Alle Befehle inkl. importierter Skills anzeigen. |
| `/<plugin>:<skill>` | Skill aktivieren, optional mit Text dahinter. |

Tippe `/` im Eingabefeld für das Menü (Pfeiltasten, Tab).

### Modelle

**Modelle** zeigt installierte Modelle (mit Löschen) und die Bibliothek von ollama.com mit Fähigkeiten (`tools`, `vision`, `thinking`) und Größen.
Ein Klick auf eine Größe startet `ollama pull` mit Fortschrittsbalken.
Hinweis: ollama.com hat keine offizielle Katalog-API; die Suche liest die Webseite aus.

### Designs

**Einstellungen → Aussehen**:

- **Standard** – dunkel, ruhig, Akzent in Orange; folgt im hellen System-Modus einem hellen Schema.
- **Glass** – durchscheinende Flächen mit Unschärfe. Echte Fenster-Transparenz auf macOS (Vibrancy) und Windows (Mica/Acrylic), unter Linux ein farbiger Hintergrund mit CSS-Blur.

### Wo liegen die Daten?

| | Linux | macOS | Windows |
|-|-------|-------|---------|
| Chats & Einstellungen | `~/.local/share/dev.lamacode.app/` | `~/Library/Application Support/dev.lamacode.app/` | `%APPDATA%\dev.lamacode.app\` |
| `mcp.json` | `~/.config/dev.lamacode.app/` | `~/Library/Application Support/dev.lamacode.app/` | `%APPDATA%\dev.lamacode.app\` |

Chats sind JSON-Dateien (`chats/<id>.json`), werden atomar geschrieben und verlassen deinen Rechner nicht.

## Projektaufbau

```
src-tauri/src/
  main.rs           Tauri-Setup, Befehle für die UI, Glass-Effekt
  agent.rs          Agent-Schleife, Slash-Befehle, /compact
  tools.rs          eingebaute Tools + Rechte-Abfrage
  safeguard.rs      Befehls- und Pfad-Prüfung (Tests)
  ollama.rs         Ollama-API, Bibliothek-Suche (Tests)
  mcp.rs            MCP-Client stdio/HTTP (Tests)
  claude_import.rs  Import aus Claude Code (Tests)
  store.rs          Chats und Einstellungen als JSON
ui/                 index.html, style.css, app.js (ohne Framework)
```

Tests: `cd src-tauri && cargo test`

## Grenzen

- Keine Code-Signierung/Notarisierung der Installer (macOS fragt beim ersten Start nach).
- Claude-Code-Hooks und Agents werden nicht importiert, nur MCP-Server, Skills und Commands.
- Kleine Modelle (< 4B) nutzen Tools oft unzuverlässig; `qwen3:8b` oder größer empfohlen.
