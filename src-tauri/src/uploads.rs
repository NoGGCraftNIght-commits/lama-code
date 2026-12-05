//! Attachments: images go to the model as images, text files inline, ZIPs are unpacked.

use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde::Deserialize;
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Deserialize, Clone)]
pub struct Attach {
    pub name: String,
    /// A file chosen or dropped by the user.
    pub path: Option<String>,
    /// Pasted image, base64 (no data: prefix).
    pub data: Option<String>,
}

const MAX_ZIP_FILES: usize = 20_000;
const MAX_ZIP_BYTES: u64 = 2_000_000_000;
const MAX_INLINE: usize = 100_000;

fn is_image(name: &str) -> bool {
    let n = name.to_lowercase();
    [".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp"].iter().any(|e| n.ends_with(e))
}

fn upload_dir(ws: Option<&Path>, data_dir: &Path, stem: &str) -> PathBuf {
    let base = ws.map(|w| w.join(".lama").join("uploads")).unwrap_or_else(|| data_dir.join("uploads"));
    base.join(format!("{stem}-{}", crate::store::now()))
}

/// Unpack safely: no paths outside `dest` (zip-slip), file count and size limits.
pub fn unzip(zip_path: &Path, dest: &Path) -> Result<Vec<String>, String> {
    let f = std::fs::File::open(zip_path).map_err(|e| e.to_string())?;
    let mut z = zip::ZipArchive::new(f).map_err(|e| e.to_string())?;
    if z.len() > MAX_ZIP_FILES {
        return Err(format!("ZIP has more than {MAX_ZIP_FILES} entries"));
    }
    let mut total = 0u64;
    let mut names = vec![];
    for i in 0..z.len() {
        let mut e = z.by_index(i).map_err(|e| e.to_string())?;
        let Some(rel) = e.enclosed_name() else { continue }; // skips ../ and absolute paths
        let out = dest.join(&rel);
        if e.is_dir() {
            std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
            continue;
        }
        if let Some(p) = out.parent() {
            std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        let mut buf = vec![];
        // Read at most the remaining budget + 1 so a lying header cannot blow up the disk.
        (&mut e).take(MAX_ZIP_BYTES - total + 1).read_to_end(&mut buf).map_err(|e| e.to_string())?;
        total += buf.len() as u64;
        if total > MAX_ZIP_BYTES {
            return Err("ZIP is larger than 2 GB unpacked".into());
        }
        std::fs::write(&out, buf).map_err(|e| e.to_string())?;
        names.push(rel.to_string_lossy().replace('\\', "/"));
    }
    Ok(names)
}

/// Returns (text to append to the user message, images as base64).
pub fn process(atts: &[Attach], ws: Option<&Path>, data_dir: &Path) -> (String, Vec<String>) {
    let mut text = String::new();
    let mut images = vec![];
    for a in atts {
        if let Some(d) = &a.data {
            images.push(d.clone());
            text.push_str(&format!("\n[Bild angehängt: {}]", a.name));
            continue;
        }
        let Some(p) = a.path.as_deref().map(Path::new) else { continue };
        let name = p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| a.name.clone());
        let r: Result<(), String> = (|| {
            if is_image(&name) {
                let b = std::fs::read(p).map_err(|e| e.to_string())?;
                if b.len() > 20_000_000 {
                    return Err("image larger than 20 MB".into());
                }
                images.push(B64.encode(b));
                text.push_str(&format!("\n[Bild angehängt: {name}]"));
            } else if name.to_lowercase().ends_with(".zip") {
                let stem = name.trim_end_matches(".zip").trim_end_matches(".ZIP");
                let dest = upload_dir(ws, data_dir, stem);
                let files = unzip(p, &dest)?;
                let shown = ws.and_then(|w| dest.strip_prefix(w).ok()).map(|r| r.display().to_string()).unwrap_or_else(|| dest.display().to_string());
                text.push_str(&format!("\n[ZIP {name} entpackt nach {shown} ({} Dateien)]\n", files.len()));
                for f in files.iter().take(100) {
                    text.push_str(&format!("  {f}\n"));
                }
                if files.len() > 100 {
                    text.push_str(&format!("  … {} weitere\n", files.len() - 100));
                }
            } else {
                let b = std::fs::read(p).map_err(|e| e.to_string())?;
                let binary = b.iter().take(4096).any(|&c| c == 0);
                if !binary && b.len() <= MAX_INLINE * 2 {
                    let s = String::from_utf8_lossy(&b);
                    let s: String = s.chars().take(MAX_INLINE).collect();
                    text.push_str(&format!("\n[Datei {name}]\n```\n{s}\n```\n"));
                } else {
                    let dest = upload_dir(ws, data_dir, "datei");
                    std::fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
                    std::fs::copy(p, dest.join(&name)).map_err(|e| e.to_string())?;
                    text.push_str(&format!("\n[Datei {name} gespeichert unter {}]", dest.join(&name).display()));
                }
            }
            Ok(())
        })();
        if let Err(e) = r {
            text.push_str(&format!("\n[Anhang {name} fehlgeschlagen: {e}]"));
        }
    }
    (text, images)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn unzip_blocks_zip_slip() {
        let d = std::env::temp_dir().join(format!("lama-zip-{}", crate::store::now()));
        std::fs::create_dir_all(&d).unwrap();
        let zp = d.join("t.zip");
        let mut w = zip::ZipWriter::new(std::fs::File::create(&zp).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        w.start_file("ok/a.txt", o).unwrap();
        w.write_all(b"hi").unwrap();
        w.start_file("../evil.txt", o).unwrap();
        w.write_all(b"x").unwrap();
        w.finish().unwrap();
        let out = d.join("out");
        let names = unzip(&zp, &out).unwrap();
        assert_eq!(names, vec!["ok/a.txt"]);
        assert!(!d.join("evil.txt").exists());
        let _ = std::fs::remove_dir_all(&d);
    }
}
