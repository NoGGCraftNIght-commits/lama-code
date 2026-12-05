//! Ollama HTTP API + ollama.com library browsing.

use futures_util::StreamExt;
use serde::Serialize;
use serde_json::{json, Value};

/// Stream NDJSON lines from a response, calling `f` for each parsed object.
/// Stops early (Ok) when `cancel` fires.
pub async fn ndjson(resp: reqwest::Response, cancel: &tokio_util::sync::CancellationToken, mut f: impl FnMut(Value)) -> Result<(), String> {
    if !resp.status().is_success() {
        let code = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("Ollama {code}: {body}"));
    }
    let mut buf = Vec::new();
    let mut stream = resp.bytes_stream();
    loop {
        let chunk = tokio::select! {
            c = stream.next() => match c { Some(c) => c, None => break },
            _ = cancel.cancelled() => return Ok(()),
        };
        buf.extend_from_slice(&chunk.map_err(|e| e.to_string())?);
        while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = buf.drain(..=pos).collect();
            if let Ok(v) = serde_json::from_slice::<Value>(&line) {
                if let Some(e) = v.get("error").and_then(Value::as_str) {
                    return Err(e.to_string());
                }
                f(v);
            }
        }
    }
    Ok(())
}

pub async fn tags(http: &reqwest::Client, base: &str) -> Result<Value, String> {
    http.get(format!("{base}/api/tags")).send().await.map_err(conn_err)?.json().await.map_err(|e| e.to_string())
}

pub async fn delete(http: &reqwest::Client, base: &str, name: &str) -> Result<(), String> {
    let r = http.delete(format!("{base}/api/delete")).json(&json!({ "model": name })).send().await.map_err(conn_err)?;
    if r.status().is_success() { Ok(()) } else { Err(r.text().await.unwrap_or_default()) }
}

pub fn conn_err(e: reqwest::Error) -> String {
    if e.is_connect() {
        "Ollama is not reachable. Start it with `ollama serve`.".into()
    } else {
        e.to_string()
    }
}

#[derive(Serialize, Default)]
pub struct LibModel {
    pub name: String,
    pub description: String,
    pub capabilities: Vec<String>,
    pub sizes: Vec<String>,
    pub downloads: String,
}

/// shortcut: scrapes ollama.com/search because there is no public catalog API; switch if Ollama ships one.
pub async fn library(http: &reqwest::Client, q: &str) -> Result<Vec<LibModel>, String> {
    let html = http
        .get("https://ollama.com/search")
        .query(&[("q", q)])
        .send()
        .await
        .map_err(|e| e.to_string())?
        .text()
        .await
        .map_err(|e| e.to_string())?;
    Ok(parse_library(&html))
}

fn parse_library(html: &str) -> Vec<LibModel> {
    use scraper::{Html, Selector};
    let doc = Html::parse_document(html);
    let sel = |s| Selector::parse(s).unwrap();
    let (item, title, desc, cap, size, dl) = (
        sel("li a[href^='/library/']"),
        sel("h2 span"),
        sel("p"),
        sel("span.text-indigo-600"),
        sel("span.text-blue-600"),
        sel("span[title$='downloads'] > span"),
    );
    let text = |e: scraper::ElementRef| e.text().collect::<String>().trim().to_string();
    doc.select(&item)
        .map(|a| LibModel {
            name: a.select(&title).next().map(text).unwrap_or_else(|| {
                a.value().attr("href").unwrap_or("").trim_start_matches("/library/").to_string()
            }),
            description: a.select(&desc).next().map(text).unwrap_or_default(),
            capabilities: a.select(&cap).map(text).collect(),
            sizes: a.select(&size).map(text).collect(),
            downloads: a.select(&dl).next().map(text).unwrap_or_default(),
        })
        .filter(|m| !m.name.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_library_item() {
        let html = r#"<ul><li><a href="/library/qwen3"><h2><span>qwen3</span></h2>
          <span class="text-indigo-600">tools</span><p>Qwen3 desc</p>
          <span title="45 downloads"><svg></svg><span>45.8M</span></span>
          <span class="text-blue-600">0.6b</span><span class="text-blue-600">8b</span></a></li></ul>"#;
        let m = super::parse_library(html);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].name, "qwen3");
        assert_eq!(m[0].sizes, vec!["0.6b", "8b"]);
        assert_eq!(m[0].capabilities, vec!["tools"]);
        assert_eq!(m[0].downloads, "45.8M");
    }
}
