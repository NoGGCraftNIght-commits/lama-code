# Voraussetzungen

## Für alle

| Was | Version | Wofür |
|-----|---------|-------|
| [Ollama](https://ollama.com/download) | 0.5 oder neuer (Tool-Calling) | führt die Modelle aus |
| Ein Modell mit **Tools**-Support | z. B. `qwen3`, `qwen3-coder`, `llama3.1`, `mistral-nemo`, `gpt-oss` | der Agent braucht Function Calling |
| Internet | – | Modell-Bibliothek, `web_search`, `web_fetch` |
| Firefox + [geckodriver](https://github.com/mozilla/geckodriver/releases) | optional | Testbrowser (`browser_*`-Tools) |
| Python 3.8+ | optional | `lama_decrypt.py`, um Chats ohne die App zu lesen |

Ollama muss laufen (`ollama serve` oder die Ollama-Desktop-App). Standard-URL: `http://127.0.0.1:11434` (änderbar in den Einstellungen).

## Zum Selberbauen

| Was | Version |
|-----|---------|
| [Rust](https://rustup.rs) | stable, 1.77+ |
| Tauri CLI (nur für Installer) | `cargo install tauri-cli --version "^2" --locked` |

Kein Node.js, npm oder Bundler nötig: die Oberfläche ist reines HTML/CSS/JS.

### Linux

Debian / Ubuntu:

```sh
sudo apt install libwebkit2gtk-4.1-dev libsoup-3.0-dev libgtk-3-dev librsvg2-dev build-essential
```

Arch / CachyOS / Manjaro:

```sh
sudo pacman -S webkit2gtk-4.1 libsoup3 gtk3 librsvg base-devel
```

Fedora:

```sh
sudo dnf install webkit2gtk4.1-devel libsoup3-devel gtk3-devel librsvg2-devel
```

### macOS

- macOS 11 oder neuer
- Xcode Command Line Tools: `xcode-select --install`

### Windows

- Windows 10 oder 11
- [Microsoft C++ Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/) („Desktopentwicklung mit C++“)
- WebView2-Runtime (bei Windows 11 und aktuellem Windows 10 schon dabei)

## Optional

- **MCP-Server** aus Claude Code starten oft mit `npx` oder `uvx`. Dafür Node.js bzw. `uv` installieren.
- **Glass-Theme**: echte Unschärfe auf macOS (Vibrancy) und Windows 11 (Mica) / Windows 10 (Acrylic). Unter Linux ein CSS-Ersatz.
