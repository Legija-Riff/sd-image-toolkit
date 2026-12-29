//! Which AI service a picture came from, judged by its name and embedded metadata.
//! It does not look at the picture itself (except for optional OCR), and cannot read SynthID.

use crate::ops::{free, name, Job};
use regex::Regex;
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const PLATFORMS: [&str; 5] = ["Gemini", "ChatGPT", "Grok", "Qwen", "Unknown"];
const KINDS: &[&str] = &["png", "jpg", "jpeg", "webp", "tif", "tiff", "bmp", "gif"];

#[derive(Clone)]
pub struct Finding {
    pub path: PathBuf,
    /// Index into PLATFORMS.
    pub platform: usize,
    pub confidence: &'static str,
    pub evidence: String,
    pub metadata: String,
    pub status: String,
    pub destination: Option<PathBuf>,
}

/// Readable runs of at least `least` characters.
fn printable(data: &[u8], least: usize) -> String {
    data.split(|b| !(0x20..=0x7e).contains(b)).filter(|run| run.len() >= least).map(|run| String::from_utf8_lossy(run).into_owned()).collect::<Vec<_>>().join("\n")
}

fn inflate(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let _ = flate2::read::ZlibDecoder::new(data).take(4_000_000).read_to_end(&mut out);
    out
}

/// The parts of a file that carry metadata: PNG chunks, JPEG segments, WebP chunks.
fn containers(data: &[u8]) -> Vec<String> {
    let mut found = Vec::new();
    // Text stored as UTF-16, as in many EXIF comments, becomes readable without its zeros.
    let mut keep = |part: &[u8]| {
        found.push(printable(part, 3));
        if part.iter().filter(|b| **b == 0).count() > part.len() / 4 {
            found.push(printable(&part.iter().copied().filter(|b| *b != 0).collect::<Vec<_>>(), 3));
        }
    };
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        let mut at = 8;
        while at + 8 <= data.len() {
            let length = u32::from_be_bytes(data[at..at + 4].try_into().unwrap_or_default()) as usize;
            let kind = &data[at + 4..at + 8];
            let Some(part) = data.get(at + 8..at + 8 + length) else { break };
            if [&b"tEXt"[..], b"iTXt", b"eXIf", b"caBX"].contains(&kind) {
                keep(part);
            }
            // Compressed text: a keyword, a zero, the method, then zlib.
            if kind == b"zTXt" || kind == b"iTXt" {
                if let Some(zero) = part.iter().position(|b| *b == 0) {
                    keep(&part[..zero]);
                    if let Some(start) = part[zero..].windows(2).position(|w| w[0] == 0x78 && [0x01, 0x5e, 0x9c, 0xda].contains(&w[1])) {
                        keep(&inflate(&part[zero + start..]));
                    }
                }
            }
            at += 12 + length;
        }
    } else if data.starts_with(&[0xff, 0xd8]) {
        let mut at = 2;
        while at + 4 <= data.len() && data[at] == 0xff && data[at + 1] != 0xda {
            let length = u16::from_be_bytes([data[at + 2], data[at + 3]]) as usize;
            let Some(part) = data.get(at + 4..at + 2 + length) else { break };
            if (0xe0..=0xef).contains(&data[at + 1]) || data[at + 1] == 0xfe {
                keep(part);
            }
            at += 2 + length;
        }
    } else if data.starts_with(b"RIFF") {
        let mut at = 12;
        while at + 8 <= data.len() {
            let length = u32::from_le_bytes(data[at + 4..at + 8].try_into().unwrap_or_default()) as usize;
            let Some(part) = data.get(at + 8..at + 8 + length) else { break };
            if !data[at..at + 4].starts_with(b"VP8") && &data[at..at + 4] != b"ANMF" {
                keep(part);
            }
            at += 8 + length + length % 2;
        }
    }
    found
}

/// Readable text after telling words anywhere in the file, as the Python version collects it.
fn after_keywords(data: &[u8]) -> Vec<String> {
    let words: [&[u8]; 6] = [b"XML:com.adobe.xmp", b"XMP", b"c2pa", b"C2PA", b"Qwen", b"Grok"];
    let mut found = Vec::new();
    let mut at = 0;
    while at < data.len() && found.len() < 20 {
        if words.iter().any(|w| data[at..].starts_with(w)) {
            let end = (at + 3000).min(data.len());
            found.push(printable(&data[at..end], 3));
            at = end;
        } else {
            at += 1;
        }
    }
    found
}

fn quiet(program: &Path) -> Command {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut command = Command::new(program);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    command
}

/// The output of a helper program, if it is installed.
fn output(program: &str, arguments: &[&str], file: &Path) -> Option<String> {
    let out = quiet(Path::new(program)).args(arguments).arg(file).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn tesseract() -> Option<&'static str> {
    ["tesseract", r"C:\Program Files\Tesseract-OCR\tesseract.exe"].into_iter().find(|p| quiet(Path::new(p)).arg("--version").output().is_ok())
}

/// The words Grok or Qwen, seen in the picture. A weak clue only.
fn visible_marks(program: &str, path: &Path) -> Vec<&'static str> {
    let Ok(picture) = crate::codec::load(path) else { return Vec::new() };
    let small = std::env::temp_dir().join(format!("sd-ocr-{}.png", std::process::id()));
    let picture = if picture.width().max(picture.height()) > 1800 { picture.thumbnail(1800, 1800) } else { picture };
    if picture.to_rgb8().save(&small).is_err() {
        return Vec::new();
    }
    let out = quiet(Path::new(program)).arg(&small).args(["stdout", "--psm", "11"]).output();
    let _ = fs::remove_file(&small);
    let text = out.map(|o| String::from_utf8_lossy(&o.stdout).to_lowercase()).unwrap_or_default();
    let words: Vec<&str> = text.split(|c: char| !c.is_alphanumeric()).collect();
    ["Grok", "Qwen"].into_iter().filter(|w| words.contains(&w.to_lowercase().as_str())).collect()
}

/// Platform, evidence level and the reason. The file name counts before the metadata.
pub fn classify(metadata: &str, marks: &[&str], file_name: &str) -> (usize, &'static str, String) {
    let lower = file_name.to_lowercase();
    let rules = [
        r"gemini(?:[_ -]generated[_ -]image)?|nano[_ -]?banana|imagen",
        r"chatgpt|chat[_ -]?gpt|openai[_ -]?generated|dall[_ -]?e",
        r"grok(?:[_ -]?(?:imagine|generated[_ -]?image))?",
        r"qwen(?:[_ -]?(?:image|generated[_ -]?image))?",
    ];
    for (n, rule) in rules.iter().enumerate() {
        if Regex::new(&format!("(?:^|[^a-z0-9])(?:{rule})(?:[^a-z0-9]|$)")).is_ok_and(|r| r.is_match(&lower)) {
            return (n, "High", format!("Recognized {} filename pattern: {file_name}", PLATFORMS[n]));
        }
    }
    let text = metadata.to_lowercase();
    let markers: [(usize, &[&str]); 4] = [
        (0, &["gemini-generated-image", "gemini_generated_image", "nano banana", "nano_banana", "gemini-3-pro-image", "gemini-2.5-flash-image", "gemini-3.1-flash-image", "google media processing services"]),
        (1, &["openai opco", "gpt-image", "chatgpt", "dall-e", "dall·e"]),
        (3, &["qwen-image", "qwen_image", "qwen image", "qwen-ai", "tongyi"]),
        (2, &["grok imagine"]),
    ];
    // "xai" and "x.ai" count only as whole words, not inside other text.
    let grok = Regex::new(r"(?:^|[^a-z0-9])(?:xai|x\.ai)(?:[^a-z0-9]|$)").is_ok_and(|r| r.is_match(&text));
    for (n, words) in markers {
        if words.iter().any(|w| text.contains(w)) || (n == 2 && grok) {
            return (n, "Medium", format!("Recognized {} model or issuer metadata marker", PLATFORMS[n]));
        }
    }
    if let Some(mark) = marks.first() {
        let n = if *mark == "Grok" { 2 } else { 3 };
        return (n, "Low", format!("OCR saw the word '{mark}' in the image (weak visible-mark clue)"));
    }
    (4, "None", "No reliable origin marker found".into())
}

fn inspect(path: PathBuf, ocr: Option<&str>) -> Finding {
    let mut data = Vec::new();
    let read = fs::File::open(&path).and_then(|f| f.take(64 * 1024 * 1024).read_to_end(&mut data));
    let mut parts = Vec::new();
    if let Ok((w, h)) = crate::codec::size(&path) {
        parts.push(format!("Dimensions: {w} x {h}"));
    }
    parts.extend(containers(&data));
    parts.extend(output("exiftool", &["-json", "-G1", "-a", "-s"], &path));
    parts.extend(after_keywords(&data));
    let metadata = parts.join("\n");
    let marks = ocr.map_or_else(Vec::new, |p| visible_marks(p, &path));
    let (platform, confidence, mut evidence) = classify(&metadata, &marks, &name(&path));
    let mut status = "Ready".to_string();
    if let Err(e) = read {
        (evidence, status) = (format!("Could not read the image: {e}"), "ERROR".into());
    }
    Finding { path, platform, confidence, evidence, metadata: metadata.chars().take(30_000).collect(), status, destination: None }
}

pub fn scan(source: &Path, ocr: bool, job: &Job, found: &dyn Fn(Finding)) -> anyhow::Result<()> {
    anyhow::ensure!(source.is_dir(), "choose an existing source folder");
    let program = ocr.then(tesseract).flatten();
    if ocr && program.is_none() {
        (job.log)("WARNING: Tesseract is not installed, so no OCR is done.".into());
    }
    let list = crate::ops::files(source, KINDS, true, None);
    (job.log)(format!("Scanning {} image(s)…", list.len()));
    let mut counts = [0; 5];
    for (n, path) in list.iter().enumerate() {
        if job.stop.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        let finding = inspect(path.clone(), program);
        counts[finding.platform] += 1;
        found(finding);
        (job.progress)(n + 1, list.len());
    }
    let summary: Vec<String> = PLATFORMS.iter().zip(counts).map(|(p, c)| format!("{p}: {c}")).collect();
    (job.log)(format!("Scan complete: {}", summary.join(" | ")));
    Ok(())
}

/// Which files go where. Fails if a chosen folder does not exist.
pub fn plan(results: &[Finding], folders: &[String; 5], unknown: bool) -> Result<Vec<(usize, PathBuf)>, String> {
    let mut list = Vec::new();
    for (n, f) in results.iter().enumerate() {
        let folder = folders[f.platform].trim();
        if f.destination.is_some() || folder.is_empty() || (f.platform == 4 && !unknown) {
            continue;
        }
        let folder = PathBuf::from(folder);
        if !folder.is_dir() {
            return Err(format!("Choose an existing destination folder for {}", PLATFORMS[f.platform]));
        }
        // Not into its own folder.
        if f.path.parent().and_then(|p| p.canonicalize().ok()) != folder.canonicalize().ok() {
            list.push((n, folder));
        }
    }
    Ok(list)
}

/// Moves without ever writing over a file.
pub fn carry_out(results: &mut [Finding], plan: &[(usize, PathBuf)], dry: bool, log: &mut Vec<String>) {
    let mut taken = HashSet::new();
    let mut done = 0;
    for (n, folder) in plan {
        let f = &mut results[*n];
        let stem = f.path.file_stem().unwrap_or_default().to_string_lossy().to_string();
        let ext = f.path.extension().unwrap_or_default().to_string_lossy().to_string();
        let to = free(folder, &stem, &ext, &mut taken);
        if dry {
            f.status = format!("Preview -> {}", to.display());
            done += 1;
            continue;
        }
        // A rename does not work from one drive to another.
        let moved = fs::rename(&f.path, &to).or_else(|_| {
            let mut from = fs::File::open(&f.path)?;
            let mut out = fs::File::options().write(true).create_new(true).open(&to)?;
            std::io::copy(&mut from, &mut out)?;
            fs::remove_file(&f.path)
        });
        match moved {
            Ok(()) => {
                (f.status, f.destination) = ("Moved".into(), Some(to));
                done += 1;
            }
            Err(e) => {
                f.status = "ERROR".into();
                log.push(format!("ERROR: {}: {e}", f.path.display()));
            }
        }
    }
    log.push(format!("{} {done} image(s).", if dry { "Previewed" } else { "Moved" }));
}

pub fn csv(results: &[Finding]) -> String {
    let cell = |text: &str| format!("\"{}\"", text.replace('"', "\"\""));
    let mut out = String::from("\u{feff}file,platform,confidence,evidence,destination,error\r\n");
    for r in results {
        let error = if r.status == "ERROR" { r.evidence.as_str() } else { "" };
        let destination = r.destination.as_ref().map_or(String::new(), |d| d.display().to_string());
        let row = [&r.path.display().to_string(), PLATFORMS[r.platform], r.confidence, &r.evidence, &destination, error].map(cell);
        out.push_str(&row.join(","));
        out.push_str("\r\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_counts_first_and_short_words_stay_whole() {
        assert_eq!(classify("made by chatgpt", &[], "Gemini_Generated_Image_1.png").0, 0);
        assert_eq!(classify("Software: DALL-E", &[], "a.png").0, 1);
        assert_eq!(classify("credit: xAI", &[], "a.png").0, 2);
        assert_eq!(classify("maxaimum", &[], "a.png").0, 4);
    }

    #[test]
    fn reads_png_text() {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        let text = b"parameters\0model: qwen-image";
        png.extend((text.len() as u32).to_be_bytes());
        png.extend(b"tEXt");
        png.extend(text);
        png.extend([0; 4]);
        assert_eq!(classify(&containers(&png).join("\n"), &[], "a.png").0, 3);
    }
}
