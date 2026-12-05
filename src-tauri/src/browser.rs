//! Firefox (Gecko) test browser, driven through geckodriver's WebDriver HTTP API.

use crate::tools::{Ctx, Out};
use serde_json::{json, Value};
use std::time::Duration;

pub struct Browser {
    _driver: tokio::process::Child,
    base: String,
}

const ELEM: &str = "element-6066-11e4-a52e-4f735466cecf";

fn install_hint() -> String {
    let os = if cfg!(target_os = "macos") {
        "brew install geckodriver && brew install --cask firefox"
    } else if cfg!(windows) {
        "winget install Mozilla.Firefox  und  geckodriver.exe von https://github.com/mozilla/geckodriver/releases in den PATH legen"
    } else {
        "Arch: sudo pacman -S firefox geckodriver · Debian/Ubuntu: sudo apt install firefox-esr + geckodriver von https://github.com/mozilla/geckodriver/releases"
    };
    format!("geckodriver/Firefox not found. Tell the user to install them: {os}")
}

async fn wd(http: &reqwest::Client, method: reqwest::Method, url: String, body: Option<Value>) -> Result<Value, String> {
    let mut r = http.request(method, url).timeout(Duration::from_secs(60));
    if let Some(b) = body {
        r = r.json(&b);
    }
    let v: Value = r.send().await.map_err(|e| e.to_string())?.json().await.map_err(|e| e.to_string())?;
    if let Some(e) = v["value"].get("error") {
        return Err(format!("{}: {}", e, v["value"]["message"].as_str().unwrap_or("")));
    }
    Ok(v["value"].clone())
}

async fn start(http: &reqwest::Client, headless: bool) -> Result<Browser, String> {
    let port = std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map_err(|e| e.to_string())?.port();
    let mut c = tokio::process::Command::new("geckodriver");
    c.arg("--port").arg(port.to_string()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    c.creation_flags(0x0800_0000);
    let driver = c.spawn().map_err(|_| install_hint())?;
    let host = format!("http://127.0.0.1:{port}");
    for _ in 0..50 {
        if http.get(format!("{host}/status")).send().await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let args: Vec<&str> = if headless { vec!["-headless"] } else { vec![] };
    let caps = json!({"capabilities": {"alwaysMatch": {"browserName": "firefox", "moz:firefoxOptions": {"args": args}}}});
    let v = wd(http, reqwest::Method::POST, format!("{host}/session"), Some(caps)).await.map_err(|e| format!("{e}. {}", install_hint()))?;
    let sid = v["sessionId"].as_str().ok_or("no session id")?;
    Ok(Browser { _driver: driver, base: format!("{host}/session/{sid}") })
}

fn to_url(cx: &Ctx<'_>, u: &str) -> Result<String, String> {
    if u.starts_with("http://") || u.starts_with("https://") || u.starts_with("about:") {
        return Ok(u.into());
    }
    let ws = cx.chat.workspace.as_ref().ok_or("no workspace selected")?;
    let p = crate::safeguard::resolve(std::path::Path::new(ws), u.trim_start_matches("file://"))?;
    reqwest::Url::from_file_path(&p).map(|u| u.to_string()).map_err(|_| "bad path".into())
}

pub async fn tool(cx: &mut Ctx<'_>, name: &str, a: &Value) -> Result<Out, String> {
    let headless = cx.app.settings.lock().unwrap().browser_headless;
    let http = cx.app.http.clone();
    let mut guard = cx.app.browser.lock().await;
    for attempt in 0..2 {
        if guard.is_none() {
            if name != "browser_open" {
                return Err("no page open; call browser_open first".into());
            }
            *guard = Some(start(&http, headless).await?);
        }
        let base = guard.as_ref().unwrap().base.clone();
        let r = match name {
            "browser_open" => {
                let url = to_url(cx, a["url"].as_str().unwrap_or(""))?;
                wd(&http, reqwest::Method::POST, format!("{base}/url"), Some(json!({"url": url}))).await?;
                let title = wd(&http, reqwest::Method::GET, format!("{base}/title"), None).await.unwrap_or_default();
                Ok(Out::from(format!("opened {url} – title: {}", title.as_str().unwrap_or(""))))
            }
            "browser_screenshot" => wd(&http, reqwest::Method::GET, format!("{base}/screenshot"), None).await.map(|v| Out {
                text: "Screenshot taken.".into(),
                image: v.as_str().map(String::from),
                diff: None,
            }),
            "browser_click" => {
                match wd(&http, reqwest::Method::POST, format!("{base}/element"), Some(json!({"using": "css selector", "value": a["selector"]}))).await {
                    Ok(el) => {
                        let id = el[ELEM].as_str().unwrap_or("");
                        wd(&http, reqwest::Method::POST, format!("{base}/element/{id}/click"), Some(json!({}))).await.map(|_| Out::from("clicked".to_string()))
                    }
                    Err(e) => Err(e),
                }
            }
            "browser_eval" => wd(&http, reqwest::Method::POST, format!("{base}/execute/sync"), Some(json!({"script": "try { return String(eval(arguments[0])); } catch (e) { return 'Error: ' + e; }", "args": [a["script"]]}))).await.map(|v| Out::from(v.as_str().map(String::from).unwrap_or_else(|| v.to_string()))),
            n => return Err(format!("unknown browser tool {n}")),
        };
        match r {
            // The user may have closed the window: start fresh once.
            Err(e) if attempt == 0 && (e.contains("invalid session") || e.contains("error sending") || e.contains("connection")) => {
                *guard = None;
                if name != "browser_open" {
                    return Err("the browser was closed; call browser_open again".into());
                }
            }
            r => return r,
        }
    }
    Err("browser failed".into())
}
