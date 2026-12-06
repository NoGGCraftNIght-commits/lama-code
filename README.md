# Lama Code

Ein lokaler KI-Coding-Agent für **Ollama** – als Desktop-App für Linux, macOS und Windows.
Ähnlich wie Claude Code, aber mit deinen eigenen Modellen auf deinem Rechner.

- Modelle von ollama.com durchsuchen und mit einem Klick installieren
- Arbeitsordner festlegen, in denen der Agent arbeiten darf
- Befehle ausführen – mit strengem Sicherheits-Check und Nachfrage
- Internet-Zugriff per Tool (`web_search`, `web_fetch`)
- Chats links in der Seitenleiste – **verschlüsselt und schreibgeschützt** gespeichert, dazu **private Chats**, die nie gespeichert werden
- MCP-Server, Skills und Slash-Commands – **automatisch aus Claude Code importiert**
- `/compact` und `/autocompact` – mitten in einer Aufgabe macht die KI danach **von selbst weiter**
- Dateiänderungen als **Diff: grün hinzugefügt, rot entfernt**, mit **Rückgängig**
- Modi **Normal**, **Auto** (keine Nachfragen außer bei sehr gefährlichen Befehlen) und **Plan** (nur lesen und planen)
- **Sub-Agenten** auf kleinen Modellen, **Projekt-Memory** (`.lama/MEMORY.md`), **Firefox-Testbrowser** mit Screenshots
- Dateien, ZIPs und Bilder **anhängen**, `@datei` erwähnen, Nachrichten in die **Warteschlange** stellen, echter **Stopp**
- Gedanken der KI als aufklappbarer Block, Dauer jeder Aufgabe am Ende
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

Neues Release: Tag pushen (`git tag v0.2.1 && git push --tags`), die Action baut und hängt alles an.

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
2. Beim ersten Start ein **Passwort für die Chats** festlegen (siehe unten). Ohne dieses Passwort sind gespeicherte Chats für immer unlesbar.
3. **Einstellungen → Arbeitsordner → Ordner hinzufügen…** und einen Projektordner wählen.
4. **Modelle**: z. B. `qwen3` suchen und eine Größe (`8b`) installieren. Der Fortschritt läuft mit.
5. **Neuer Chat** (Ctrl/Cmd + N) oder **privater Chat** (Auge-Knopf, Ctrl/Cmd + Shift + N), oben Ordner, Modell und Modus wählen, losschreiben.

Im Eingabefeld: `/` für Befehle, `@` für Dateien des Arbeitsordners, Büroklammer oder Hineinziehen für Anhänge, Bild einfügen mit Ctrl+V.
Während die KI arbeitet, kommen neue Nachrichten in die Warteschlange und laufen danach automatisch. **Stopp** oder Esc bricht sofort ab, auch während das Modell lädt oder ein Befehl läuft.

## So funktioniert es

### Der Agent

Bei jeder Nachricht schickt Lama Code den Verlauf plus einen System-Prompt an Ollama (`/api/chat`, gestreamt).
Ruft das Modell ein Tool auf, führt die App es aus, hängt das Ergebnis an und fragt das Modell erneut –
bis es fertig ist (max. Schritte einstellbar, Standard 50). Am Ende steht, wie lange die Aufgabe gedauert hat.

Kontext: Lama Code nimmt die volle Kontextlänge des Modells (aus `/api/show`), außer du stellst unter Einstellungen etwas anderes ein.
Oben steht, wie voll der Kontext ist und wie viel vom Modell auf der CPU läuft (dann passt es nicht ganz in den Grafikspeicher).
Damit der Kontext klein bleibt, gehen alte Tool-Ausgaben nur als Einzeiler ans Modell, lange Ausgaben gekürzt (die KI holt sich Details mit `read_output`), und Gedanken werden nie zurückgeschickt.

Eingebaute Tools:

| Tool | Was es tut |
|------|-----------|
| `run_command` | Shell-Befehl im Arbeitsordner (`sh -c` bzw. `cmd /C`), Timeout 5 min |
| `read_file`, `list_dir`, `read_output` | Datei lesen, Ordner auflisten, gekürzte Ausgabe nachlesen |
| `edit_file`, `write_file` | Datei ändern (fragt nach, zeigt den Diff) |
| `create_file`, `delete_file` | Neue Datei anlegen; löschen geht ohne Nachfrage nur für Dateien, die die KI selbst angelegt hat |
| `check` | Projekt prüfen (`cargo check`, `tsc`, `go vet`, `ruff`) – nur Fehler, viel billiger als ein Build |
| `todo_write` | Aufgabenliste, die über dem Eingabefeld erscheint |
| `spawn_agent` | Sub-Agent auf einem kleinen Modell, nur Lese-Tools; mehrere laufen parallel |
| `browser_open`, `browser_screenshot`, `browser_click`, `browser_eval` | Firefox-Testbrowser über `geckodriver`; Screenshots erscheinen im Chat und gehen an Vision-Modelle |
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

**Auto-Modus** (`/auto` oder Schalter oben): keine Nachfragen. Blockiert bleiben nur sehr gefährliche Befehle wie `sudo rm -rf /`, Forkbombs, `shutdown`/`reboot`, `mkfs` oder `dd` auf Geräte – außer du erlaubst sie im Dialog.
**Plan-Modus** (`/plan`): nur Lese-Tools, die KI schlägt einen Plan vor. `/normal` schaltet zurück.

**Rückgängig** (Knopf oben oder `/undo`) stellt die Dateien wieder her, die die letzte Aufgabe geändert hat.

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
| `/compact` | Das Modell fasst den Verlauf zusammen. Die alten Nachrichten bleiben sichtbar (aufklappbar), gehen aber nicht mehr ans Modell. |
| `/autocompact [on\|off]` | Automatisch komprimieren, wenn der Kontext über 80 % liegt – auch mitten in einer Aufgabe, danach geht es von selbst weiter. |
| `/clear` | Verlauf und aktive Skills des Chats leeren. |
| `/auto`, `/plan`, `/normal` | Modus wechseln. |
| `/model <name>` | Modell des Chats wechseln. |
| `/init` | Projekt untersuchen und `.lama/MEMORY.md` anlegen. |
| `/memory` | Projekt-Memory anzeigen. |
| `/undo` | Dateiänderungen der letzten Aufgabe zurücknehmen. |
| `/help` | Alle Befehle inkl. importierter Skills anzeigen. |
| `/<plugin>:<skill>` | Skill aktivieren, optional mit Text dahinter. |

Tippe `/` im Eingabefeld für das Menü (Pfeiltasten, Tab).

### Projekt-Memory

Jeder Arbeitsordner hat `.lama/MEMORY.md`: was das Projekt ist, wie es funktioniert, Build/Test-Befehle, Konventionen, offene Aufgaben.
Die Datei steht in jedem System-Prompt. Am Ende einer Sitzung (Chat wechseln, neuer Chat, App schließen) aktualisiert die KI sie selbst.
Private Chats ändern das Memory nie. Das Modell dafür (und für Sub-Agenten) stellst du unter **Einstellungen → Agent** ein, am besten ein kleines.

### Testbrowser

Für `browser_*` braucht Lama Code Firefox und `geckodriver` (Arch: `sudo pacman -S firefox geckodriver`, macOS: `brew install geckodriver`).
Fehlen sie, sagt die KI dir den Installationsbefehl. Unter **Einstellungen** kannst du den Browser unsichtbar (headless) laufen lassen.

### Modelle

**Modelle** zeigt installierte Modelle (mit Löschen) und die Bibliothek von ollama.com mit Fähigkeiten (`tools`, `vision`, `thinking`) und Größen.
Ein Klick auf eine Größe startet `ollama pull` mit Fortschrittsbalken.
Hinweis: ollama.com hat keine offizielle Katalog-API; die Suche liest die Webseite aus.

### Designs

**Einstellungen → Aussehen**:

- **Standard** – dunkel, ruhig, Akzent in Orange; folgt im hellen System-Modus einem hellen Schema.
- **Glass** – durchscheinende Flächen mit Unschärfe, SF-Schrift, Auswahl in Blau wie im Finder. Echte Fenster-Transparenz auf macOS (Vibrancy) und Windows (Mica/Acrylic), unter Linux ein farbiger Hintergrund mit CSS-Blur. Unter Linux und Windows zeichnet Glass eine eigene Titelleiste mit den drei macOS-Ampel-Knöpfen.

### Wo liegen die Daten?

| | Linux | macOS | Windows |
|-|-------|-------|---------|
| Chats & Einstellungen | `~/.local/share/dev.lamacode.app/` | `~/Library/Application Support/dev.lamacode.app/` | `%APPDATA%\dev.lamacode.app\` |
| `mcp.json` | `~/.config/dev.lamacode.app/` | `~/Library/Application Support/dev.lamacode.app/` | `%APPDATA%\dev.lamacode.app\` |

### Verschlüsselte Chats

Chats liegen als `chats/<id>.lama` in einem gesperrten Ordner (`0700`), jede Datei schreibgeschützt (`0400`) und verschlüsselt (X25519 + ChaCha20-Poly1305, Schlüssel per scrypt aus deinem Passwort).

- **Schreiben** geht ohne Passwort: die App braucht dafür nur den öffentlichen Schlüssel.
- **Lesen** geht nur mit Passwort. Nach dem Start entsperrst du die Chats einmal; vorher erscheinen sie links mit Schloss. **Einstellungen → Chats sperren** sperrt sie wieder.
- Ohne die App liest du einen Chat mit dem Skript `lama_decrypt.py`. Es liegt bewusst **nicht** in diesem Repository. Kopiere die `.lama`-Datei heraus und starte `python3 lama_decrypt.py chat.lama`. Nach der Passwort-Eingabe entsteht daneben `chat.md`. Das Skript braucht keine Pakete.
- **Passwort vergessen = Chats weg.** Es gibt kein Zurücksetzen.
- Alte Chats aus v0.1 werden beim Festlegen des Passworts verschlüsselt.

**Private Chats** (Auge-Knopf) liegen nur im Arbeitsspeicher und sind beim Schließen der App weg.

## Projektaufbau

```
src-tauri/src/
  main.rs           Tauri-Setup, Befehle für die UI, Glass-Effekt
  agent.rs          Agent-Schleife, Slash-Befehle, /compact, Sub-Agenten, Memory (Tests mit Fake-Ollama)
  tools.rs          eingebaute Tools + Rechte-Abfrage
  safeguard.rs      Befehls- und Pfad-Prüfung (Tests)
  ollama.rs         Ollama-API, Bibliothek-Suche (Tests)
  mcp.rs            MCP-Client stdio/HTTP (Tests)
  claude_import.rs  Import aus Claude Code (Tests)
  store.rs          Einstellungen (JSON), verschlüsselte Chats, private Chats (Tests)
  crypto.rs         Verschlüsselung der Chats (Tests)
  uploads.rs        Anhänge: Bilder, Textdateien, ZIP sicher entpacken (Tests)
  browser.rs        Firefox-Testbrowser über geckodriver
ui/                 index.html, style.css, app.js (ohne Framework)
```

Tests: `cd src-tauri && cargo test`

## Grenzen

- Keine Code-Signierung/Notarisierung der Installer (macOS fragt beim ersten Start nach).
- Claude-Code-Hooks und Agents werden nicht importiert, nur MCP-Server, Skills und Commands.
- Die Nachrichten-Warteschlange lebt in der Oberfläche: schließt du die App, sind wartende Nachrichten weg.
- Kleine Modelle (< 4B) nutzen Tools oft unzuverlässig; `qwen3:8b` oder größer empfohlen.
