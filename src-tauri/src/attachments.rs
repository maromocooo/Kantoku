//! Screenshot and file attachment storage, macOS clipboard import,
//! prompt-block formatting, and multimodal extraction for overseer & workers.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Maximum size allowed per attached file (25 MiB).
pub const MAX_ATTACHMENT_BYTES: usize = 25 * 1024 * 1024;
/// Maximum image size read back as a base64 data URL for previews / API blocks (15 MiB).
pub const MAX_IMAGE_DATA_BYTES: usize = 15 * 1024 * 1024;
/// Maximum UTF-8 bytes inlined for text files sent to HTTP API brains (without local Read tools).
pub const MAX_TEXT_EXCERPT_BYTES: usize = 32 * 1024;

/// Canonical section header embedded in chat messages when files/screenshots are attached.
pub const ATTACHMENTS_HEADER: &str = "[添付ファイル]";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentRef {
    pub id: String,
    pub name: String,
    pub path: String,
    pub mime_type: String,
    pub size_bytes: u64,
    pub is_image: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedAttachment {
    pub name: String,
    pub path: PathBuf,
    pub mime_type: String,
    pub is_image: bool,
}

/// Base directory where Kantoku stores user-shared screenshots and files.
pub fn attachments_root(state_dir: &Path) -> PathBuf {
    state_dir.join("attachments")
}

/// Save raw bytes (e.g., from clipboard paste or file picker) under `<state_dir>/attachments/<project_id>/`.
pub fn save_attachment_bytes(
    state_dir: &Path,
    project_id: &str,
    raw_name: &str,
    mime_hint: Option<&str>,
    bytes: &[u8],
) -> Result<AttachmentRef, String> {
    if bytes.is_empty() {
        return Err("添付ファイルが空です".into());
    }
    if bytes.len() > MAX_ATTACHMENT_BYTES {
        return Err(format!(
            "添付ファイルが大きすぎます（上限 {}MB）",
            MAX_ATTACHMENT_BYTES / (1024 * 1024)
        ));
    }
    let mime_type = detect_mime_type(raw_name, mime_hint, bytes);
    let is_image = is_supported_image_mime(&mime_type);
    let clean_name = sanitize_attachment_name(raw_name, &mime_type);
    let safe_project = sanitize_path_segment(project_id, "general");
    let dir = attachments_root(state_dir).join(&safe_project);
    fs::create_dir_all(&dir).map_err(|e| format!("添付フォルダを作成できません: {e}"))?;

    let id = Uuid::new_v4().to_string();
    let short_id = &id[..8];
    let stamp = Utc::now().format("%Y%m%d-%H%M%S");
    let file_name = format!("{stamp}-{short_id}-{clean_name}");
    let dest = dir.join(&file_name);
    fs::write(&dest, bytes).map_err(|e| format!("添付ファイルを保存できません: {e}"))?;

    Ok(AttachmentRef {
        id,
        name: clean_name,
        path: dest.to_string_lossy().into_owned(),
        mime_type,
        size_bytes: bytes.len() as u64,
        is_image,
    })
}

/// Save a base64-encoded attachment payload (accepts plain base64 or `data:<mime>;base64,...`).
pub fn save_attachment_base64(
    state_dir: &Path,
    project_id: &str,
    raw_name: &str,
    mime_hint: Option<&str>,
    data_base64: &str,
) -> Result<AttachmentRef, String> {
    let (data_url_mime, b64) = strip_data_url_prefix(data_base64);
    let bytes = base64_decode(b64)?;
    let effective_mime = mime_hint
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "application/octet-stream")
        .or(data_url_mime);
    save_attachment_bytes(state_dir, project_id, raw_name, effective_mime, &bytes)
}

/// Copy an existing local file (e.g., Finder drag & drop or macOS clipboard file URL) into Kantoku's attachment store.
pub fn import_attachment_from_path(
    state_dir: &Path,
    project_id: &str,
    source_path: &Path,
) -> Result<AttachmentRef, String> {
    let meta = fs::metadata(source_path)
        .map_err(|e| format!("添付ファイルを開けません ({}): {e}", source_path.display()))?;
    if !meta.is_file() {
        return Err(format!("通常ファイルではないため添付できません: {}", source_path.display()));
    }
    if meta.len() as usize > MAX_ATTACHMENT_BYTES {
        return Err(format!(
            "添付ファイルが大きすぎます（上限 {}MB）: {}",
            MAX_ATTACHMENT_BYTES / (1024 * 1024),
            source_path.display()
        ));
    }
    let bytes = fs::read(source_path)
        .map_err(|e| format!("添付ファイルを読み込めません ({}): {e}", source_path.display()))?;
    let name = source_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("attachment");
    save_attachment_bytes(state_dir, project_id, name, None, &bytes)
}

/// Read an image stored strictly under `<state_dir>/attachments/` as a `data:<mime>;base64,...` URL.
pub fn read_attachment_data_url(state_dir: &Path, path: &Path) -> Result<String, String> {
    let root = attachments_root(state_dir);
    let canon_root = fs::canonicalize(&root)
        .map_err(|e| format!("添付フォルダが見つかりません: {e}"))?;
    let canon_file = fs::canonicalize(path)
        .map_err(|e| format!("添付ファイルが見つかりません: {e}"))?;
    if !canon_file.starts_with(&canon_root) {
        return Err("許可された添付フォルダ外のファイルは読み込めません".into());
    }
    let meta = fs::metadata(&canon_file).map_err(|e| format!("ファイル情報を取得できません: {e}"))?;
    if !meta.is_file() {
        return Err("対象がファイルではありません".into());
    }
    if meta.len() as usize > MAX_IMAGE_DATA_BYTES {
        return Err("プレビュー対象のファイルサイズが大きすぎます".into());
    }
    let bytes = fs::read(&canon_file).map_err(|e| format!("ファイルを読み込めません: {e}"))?;
    let name = canon_file.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let mime = detect_mime_type(name, None, &bytes);
    if !is_supported_image_mime(&mime) {
        return Err(format!("画像ではないためプレビューできません ({mime})"));
    }
    Ok(format!("data:{mime};base64,{}", base64_encode(&bytes)))
}

/// Read a screenshot or Finder file(s) from the native macOS clipboard via `NSPasteboard`.
///
/// Used as a native fallback when WKWebView's `paste` event does not expose
/// clipboard images (e.g., TIFF-only pasteboard items) or Finder `Cmd+C` files.
#[cfg(target_os = "macos")]
pub fn paste_clipboard_attachments(state_dir: &Path, project_id: &str) -> Result<Vec<AttachmentRef>, String> {
    use std::process::Command;

    let tmp_dir = std::env::temp_dir().join(format!("kantoku-clip-{}", Uuid::new_v4()));
    fs::create_dir_all(&tmp_dir).map_err(|e| format!("一時フォルダを作成できません: {e}"))?;
    let tmp_png = tmp_dir.join("clipboard.png");
    let script = r#"
ObjC.import('AppKit');
ObjC.import('Foundation');

function run(argv) {
  const outPng = argv[0];
  const pb = $.NSPasteboard.generalPasteboard;
  const opts = $.NSDictionary.dictionaryWithObjectForKey(true, $.NSPasteboardURLReadingFileURLsOnlyKey);
  const urls = pb.readObjectsForClassesOptions($.NSArray.arrayWithObject($.NSURL), opts);
  if (urls && urls.count > 0) {
    const out = [];
    for (let i = 0; i < urls.count; i++) {
      const p = ObjC.unwrap(urls.objectAtIndex(i).path);
      if (p) out.push('FILE:' + p);
    }
    if (out.length > 0) return out.join('\n');
  }
  const img = $.NSImage.alloc.initWithPasteboard(pb);
  if (img && !img.isNil()) {
    const tiff = img.TIFFRepresentation;
    if (tiff && !tiff.isNil()) {
      const rep = $.NSBitmapImageRep.imageRepWithData(tiff);
      if (rep && !rep.isNil()) {
        const png = rep.representationUsingTypeProperties($.NSBitmapImageFileTypePNG, $.NSDictionary.dictionary);
        if (png && !png.isNil() && png.writeToFileAtomically(outPng, true)) {
          return 'IMAGE:' + outPng;
        }
      }
    }
  }
  return '';
}
"#;
    let out = Command::new("/usr/bin/osascript")
        .args(["-l", "JavaScript", "-e", script, "--"])
        .arg(&tmp_png)
        .output();
    let result = match out {
        Ok(o) if o.status.success() => {
            let stdout = String::from_utf8_lossy(&o.stdout);
            let mut items = Vec::new();
            for line in stdout.lines().map(str::trim).filter(|l| !l.is_empty()) {
                if let Some(file_path) = line.strip_prefix("FILE:") {
                    if let Ok(att) = import_attachment_from_path(state_dir, project_id, Path::new(file_path)) {
                        items.push(att);
                    }
                } else if let Some(img_path) = line.strip_prefix("IMAGE:") {
                    if let Ok(bytes) = fs::read(img_path) {
                        let stamp = Utc::now().format("%Y%m%d-%H%M%S");
                        let name = format!("screenshot-{stamp}.png");
                        if let Ok(att) = save_attachment_bytes(state_dir, project_id, &name, Some("image/png"), &bytes) {
                            items.push(att);
                        }
                    }
                }
            }
            Ok(items)
        }
        Ok(_) => Ok(Vec::new()),
        Err(_) => Ok(Vec::new()),
    };
    let _ = fs::remove_dir_all(&tmp_dir);
    result
}

#[cfg(not(target_os = "macos"))]
pub fn paste_clipboard_attachments(_state_dir: &Path, _project_id: &str) -> Result<Vec<AttachmentRef>, String> {
    Ok(Vec::new())
}

// ---------------------------------------------------------------------------
// Message block formatting & prompt extraction
// ---------------------------------------------------------------------------

/// Format human-readable file size (`248KB`, `1.4MB`, `812B`).
pub fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("{}KB", (bytes + 512) / 1024)
    } else {
        format!("{:.1}MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Append a canonical `[添付ファイル]` block onto `content`.
/// If `content` is empty and `attachments` is non-empty, returns just the block.
pub fn append_attachments_to_message(content: &str, attachments: &[AttachmentRef]) -> String {
    let trimmed = content.trim();
    if attachments.is_empty() {
        return trimmed.to_string();
    }
    let mut block = String::from(ATTACHMENTS_HEADER);
    for att in attachments {
        let safe_name = att.name.replace(['\r', '\n'], " ");
        block.push_str(&format!(
            "\n- [{} | {}] {} (`{}`)",
            att.mime_type,
            format_size(att.size_bytes),
            safe_name,
            att.path
        ));
    }
    if trimmed.is_empty() {
        block
    } else {
        format!("{trimmed}\n\n{block}")
    }
}

/// True when `text` contains a canonical `[添付ファイル]` block.
pub fn has_attachments_block(text: &str) -> bool {
    text.lines().any(|l| l.trim() == ATTACHMENTS_HEADER)
}

/// Strip the canonical `[添付ファイル]` section from `text` (used before intent classification
/// so filenames do not trigger false keyword matches).
pub fn strip_attachments_block(text: &str) -> String {
    let mut out = Vec::new();
    let mut in_block = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed == ATTACHMENTS_HEADER {
            in_block = true;
            continue;
        }
        if in_block {
            if trimmed.starts_with("- [") && trimmed.ends_with("`)") {
                continue;
            }
            if trimmed.is_empty() {
                in_block = false;
                continue;
            }
            in_block = false;
        }
        out.push(line);
    }
    out.join("\n").trim().to_string()
}

/// Extract every existing attached file referenced by canonical `[添付ファイル]` lines
/// anywhere inside `text` (including prompts that include conversation history or plan requests).
pub fn extract_existing_attachments(text: &str) -> Vec<ExtractedAttachment> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for line in text.lines() {
        let Some(att) = parse_attachment_line(line) else {
            continue;
        };
        if !att.path.is_file() {
            continue;
        }
        if seen.insert(att.path.clone()) {
            out.push(att);
        }
    }
    out
}

/// Unique parent directories of existing attached files referenced in `text`.
pub fn extract_attachment_dirs(text: &str) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
    for att in extract_existing_attachments(text) {
        if let Some(parent) = att.path.parent() {
            if parent.is_dir() && seen.insert(parent.to_path_buf()) {
                dirs.push(parent.to_path_buf());
            }
        }
    }
    dirs
}

/// Parse one line of the form:
/// `- [image/png | 248KB] screenshot.png (`/abs/path/file.png`)`
pub fn parse_attachment_line(line: &str) -> Option<ExtractedAttachment> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix("- [")?;
    let close_bracket = rest.find(']')?;
    let meta = &rest[..close_bracket];
    let mime_type = meta.split('|').next()?.trim().to_string();
    let after_meta = rest[close_bracket + 1..].trim();
    let path_marker = after_meta.rfind("(`")?;
    if !after_meta.ends_with("`)") {
        return None;
    }
    let name = after_meta[..path_marker].trim().to_string();
    let raw_path = &after_meta[path_marker + 2..after_meta.len() - 2];
    if raw_path.trim().is_empty() {
        return None;
    }
    let path = PathBuf::from(raw_path.trim());
    let is_image = is_supported_image_mime(&mime_type);
    Some(ExtractedAttachment {
        name: if name.is_empty() {
            path.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("attachment")
                .to_string()
        } else {
            name
        },
        path,
        mime_type,
        is_image,
    })
}

/// Read a bounded UTF-8 text excerpt for HTTP API providers that do not have a local `Read` tool.
pub fn read_text_excerpt(path: &Path, mime_type: &str) -> Option<String> {
    if is_supported_image_mime(mime_type) || mime_type == "application/pdf" {
        return None;
    }
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let truncated = bytes.len() > MAX_TEXT_EXCERPT_BYTES;
    let slice = if truncated {
        &bytes[..MAX_TEXT_EXCERPT_BYTES]
    } else {
        &bytes[..]
    };
    // Reject binary files containing NUL bytes.
    if slice.contains(&0) {
        return None;
    }
    let mut text = String::from_utf8_lossy(slice).into_owned();
    if truncated {
        text.push_str("\n…（以下省略）");
    }
    Some(text)
}

/// Read an image file as `(mime_type, base64_data)` for multimodal HTTP API requests.
pub fn read_image_base64(path: &Path, mime_hint: &str) -> Option<(String, String)> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() as usize > MAX_IMAGE_DATA_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let mime = detect_mime_type(name, Some(mime_hint), &bytes);
    if !is_supported_image_mime(&mime) {
        return None;
    }
    Some((mime, base64_encode(&bytes)))
}

// ---------------------------------------------------------------------------
// MIME / filename helpers & RFC 4648 Base64
// ---------------------------------------------------------------------------

pub fn is_supported_image_mime(mime: &str) -> bool {
    matches!(
        mime.to_ascii_lowercase().as_str(),
        "image/png" | "image/jpeg" | "image/jpg" | "image/webp" | "image/gif"
    )
}

fn detect_mime_type(name: &str, hint: Option<&str>, bytes: &[u8]) -> String {
    // 1. Magic-byte detection for common visual formats.
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return "image/png".into();
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return "image/jpeg".into();
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return "image/gif".into();
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return "image/webp".into();
    }
    if bytes.starts_with(b"%PDF-") {
        return "application/pdf".into();
    }
    // 2. Explicit non-generic MIME hint.
    if let Some(h) = hint.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = h.to_ascii_lowercase();
        if lower == "image/jpg" {
            return "image/jpeg".into();
        }
        if lower != "application/octet-stream" {
            return lower;
        }
    }
    // 3. Extension fallback.
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("png") => "image/png".into(),
        Some("jpg" | "jpeg") => "image/jpeg".into(),
        Some("gif") => "image/gif".into(),
        Some("webp") => "image/webp".into(),
        Some("svg") => "image/svg+xml".into(),
        Some("pdf") => "application/pdf".into(),
        Some("md" | "markdown") => "text/markdown".into(),
        Some("json" | "jsonl") => "application/json".into(),
        Some("csv") => "text/csv".into(),
        Some("html" | "htm") => "text/html".into(),
        Some("css") => "text/css".into(),
        Some("txt" | "log" | "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "sh" | "toml" | "yaml" | "yml" | "sql" | "xml") => {
            "text/plain".into()
        }
        _ => {
            if !bytes.contains(&0) && std::str::from_utf8(bytes).is_ok() {
                "text/plain".into()
            } else {
                "application/octet-stream".into()
            }
        }
    }
}

fn extension_for_mime(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "application/pdf" => "pdf",
        "text/markdown" => "md",
        "application/json" => "json",
        "text/plain" => "txt",
        _ => "bin",
    }
}

fn sanitize_path_segment(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(64)
        .collect();
    if cleaned.is_empty() {
        fallback.into()
    } else {
        cleaned
    }
}

fn sanitize_attachment_name(raw: &str, mime_type: &str) -> String {
    let base = Path::new(raw)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .trim();
    let cleaned: String = base
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '`' | '(' | ')' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let cleaned = cleaned.trim_matches(['.', ' ', '_']).to_string();
    if cleaned.is_empty() {
        let ext = extension_for_mime(mime_type);
        let prefix = if is_supported_image_mime(mime_type) {
            "screenshot"
        } else {
            "attachment"
        };
        return format!("{prefix}.{ext}");
    }
    let truncated: String = cleaned.chars().take(80).collect();
    if Path::new(&truncated).extension().is_none() {
        format!("{truncated}.{}", extension_for_mime(mime_type))
    } else {
        truncated
    }
}

fn strip_data_url_prefix(raw: &str) -> (Option<&str>, &str) {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("data:") {
        if let Some((meta, payload)) = rest.split_once(',') {
            let mime = meta.split(';').next().map(str::trim).filter(|s| !s.is_empty());
            return (mime, payload);
        }
    }
    (None, trimmed)
}

const B64_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_ALPHABET[((triple >> 18) & 0x3F) as usize] as char);
        out.push(B64_ALPHABET[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64_ALPHABET[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(B64_ALPHABET[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity((input.len() / 4) * 3);
    let mut buf = [0u8; 4];
    let mut count = 0usize;
    let mut padding = 0usize;
    for byte in input.bytes() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        let val = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => {
                padding += 1;
                0
            }
            _ => return Err("Base64 データに不正な文字が含まれています".into()),
        };
        buf[count] = val;
        count += 1;
        if count == 4 {
            let triple = ((buf[0] as u32) << 18)
                | ((buf[1] as u32) << 12)
                | ((buf[2] as u32) << 6)
                | (buf[3] as u32);
            out.push(((triple >> 16) & 0xFF) as u8);
            if padding < 2 {
                out.push(((triple >> 8) & 0xFF) as u8);
            }
            if padding == 0 {
                out.push((triple & 0xFF) as u8);
            }
            count = 0;
            padding = 0;
        }
    }
    if count != 0 {
        return Err("Base64 データの長さが不正です".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TINY_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    #[test]
    fn base64_round_trips_binary_and_text() {
        for sample in [b"".as_slice(), b"a", b"ab", b"abc", b"hello world!", TINY_PNG] {
            let enc = base64_encode(sample);
            let dec = base64_decode(&enc).unwrap();
            assert_eq!(dec, sample);
        }
    }

    #[test]
    fn save_format_extract_and_read_data_url_enforce_confinement() {
        let dir = tempfile::tempdir().unwrap();
        let b64 = format!("data:image/png;base64,{}", base64_encode(TINY_PNG));
        let att = save_attachment_base64(dir.path(), "proj-1", "screen shot.png", None, &b64).unwrap();
        assert!(att.is_image);
        assert_eq!(att.mime_type, "image/png");
        assert!(Path::new(&att.path).is_file());

        // Reading back as a data URL succeeds for stored attachment...
        let data_url = read_attachment_data_url(dir.path(), Path::new(&att.path)).unwrap();
        assert!(data_url.starts_with("data:image/png;base64,"));

        // ...but rejects files outside `<state_dir>/attachments/`.
        let outside = dir.path().join("secret.png");
        fs::write(&outside, TINY_PNG).unwrap();
        assert!(read_attachment_data_url(dir.path(), &outside).is_err());

        // Message formatting & extraction round-trip cleanly.
        let msg = append_attachments_to_message("この画面のズレを直して", std::slice::from_ref(&att));
        assert!(has_attachments_block(&msg));
        assert_eq!(strip_attachments_block(&msg), "この画面のズレを直して");
        let extracted = extract_existing_attachments(&msg);
        assert_eq!(extracted.len(), 1);
        assert_eq!(extracted[0].path, PathBuf::from(&att.path));
        assert!(extracted[0].is_image);
    }

    #[test]
    fn attachment_only_message_strips_to_empty_and_preserves_extraction() {
        let dir = tempfile::tempdir().unwrap();
        let att = save_attachment_bytes(dir.path(), "p1", "error.log", Some("text/plain"), b"panic: boom\n").unwrap();
        assert!(!att.is_image);
        assert_eq!(att.mime_type, "text/plain");
        let msg = append_attachments_to_message("   ", std::slice::from_ref(&att));
        assert!(msg.starts_with(ATTACHMENTS_HEADER));
        assert_eq!(strip_attachments_block(&msg), "");
        let extracted = extract_existing_attachments(&msg);
        assert_eq!(extracted.len(), 1);
        assert_eq!(read_text_excerpt(&extracted[0].path, &extracted[0].mime_type).as_deref(), Some("panic: boom\n"));
    }
}
