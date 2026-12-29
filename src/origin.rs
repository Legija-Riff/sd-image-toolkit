//! Which AI service a picture came from, judged by its name and embedded metadata.
//! It does not look at the picture itself (except for optional OCR), and cannot read SynthID.

use crate::ops::{free, name, Job};
use regex::Regex;
use std::collections::HashSet;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;

pub const PLATFORMS: [&str; 8] = ["Gemini", "ChatGPT", "Grok", "Qwen", "Other AI", "iPhone", "Suspected AI", "Unknown"];
const OTHER: usize = 4;
pub const IPHONE: usize = 5;
const SUSPECT: usize = 6;
pub const UNKNOWN: usize = 7;
const KINDS: &[&str] = &["png", "jpg", "jpeg", "webp", "tif", "tiff", "bmp", "gif", "heic", "heif", "dng", "avif", "mov", "mp4"];

pub struct Options {
    pub ocr: bool,
    /// Destination folders by platform. Only those with one are searched for; with none, all are.
    pub folders: [String; 8],
    /// Key for OpenAI's provenance check. Files are uploaded only if it is given.
    pub openai_key: Option<String>,
}

/// What the camera wrote into the file.
#[derive(Default)]
pub struct Camera {
    pub make: String,
    pub model: String,
    /// Lens or exposure data, which only a real shot has.
    pub shot: bool,
    pub screenshot: bool,
}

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

/// Reads Make, Model and the signs of a real shot from a TIFF block, as EXIF and DNG are.
fn tiff(data: &[u8], camera: &mut Camera) {
    let big = data.starts_with(b"MM\0*");
    if !big && !data.starts_with(b"II*\0") {
        return;
    }
    let number = |at: usize, size: usize| -> usize {
        let Some(bytes) = data.get(at..at.saturating_add(size)) else { return 0 };
        bytes.iter().enumerate().fold(0, |all, (i, b)| all | (*b as usize) << (8 * if big { size - 1 - i } else { i }))
    };
    let mut folders = vec![number(4, 4)];
    let mut n = 0;
    while n < folders.len() && n < 4 {
        let at = folders[n];
        n += 1;
        for entry in 0..number(at, 2).min(512) {
            let e = at + 2 + entry * 12;
            let (tag, count) = (number(e, 2), number(e + 4, 4));
            let text = || {
                let start = if count <= 4 { e + 8 } else { number(e + 8, 4) };
                let bytes = data.get(start..start.saturating_add(count.min(200))).unwrap_or_default();
                String::from_utf8_lossy(bytes).replace('\0', "").trim().to_string()
            };
            match tag {
                0x010f => camera.make = text(),
                0x0110 => camera.model = text(),
                0x8769 => folders.push(number(e + 8, 4)),
                // Exposure time, F number, lens model.
                0x829a | 0x829d | 0xa434 => camera.shot = true,
                0x9286 => camera.screenshot |= text().contains("Screenshot"),
                _ => {}
            }
        }
    }
}

fn camera(data: &[u8]) -> Camera {
    let mut camera = Camera::default();
    tiff(data, &mut camera);
    // EXIF inside JPEG, HEIC, PNG and WebP starts with a TIFF header.
    let mut tried = 0;
    for at in 0..data.len().saturating_sub(10) {
        let exif = data[at..].starts_with(b"Exif\0\0");
        if exif || data[at..].starts_with(b"eXIf") {
            tiff(&data[at + if exif { 6 } else { 4 }..], &mut camera);
            tried += 1;
            if tried >= 4 || !camera.make.is_empty() {
                break;
            }
        }
    }
    // Videos name the phone in QuickTime metadata.
    let has = |word: &[u8]| data.windows(word.len()).any(|w| w == word);
    if camera.make.is_empty() && has(b"com.apple.quicktime.model") && has(b"iPhone") {
        camera = Camera { make: "Apple".into(), model: "iPhone".into(), shot: true, screenshot: false };
    }
    camera.screenshot |= has(b"<exif:UserComment>") && has(b"Screenshot");
    camera
}

/// Short sides and long sides of iPhone screens, for screenshots.
fn iphone_screen(w: u32, h: u32) -> bool {
    let size = (w.min(h), w.max(h));
    [(640, 1136), (750, 1334), (828, 1792), (1080, 1920), (1080, 2340), (1125, 2436), (1170, 2532), (1179, 2556), (1206, 2622), (1242, 2208), (1242, 2688), (1260, 2736), (1284, 2778), (1290, 2796), (1320, 2868)].contains(&size)
}

/// A guess from size and form alone. Weak: it only ever says "suspected".
fn guess(w: u32, h: u32, camera: &Camera, name: &str) -> Option<String> {
    if w == 0 || camera.shot || !camera.make.is_empty() || camera.screenshot || iphone_screen(w, h) {
        return None;
    }
    let size = (w.min(h), w.max(h));
    let typical = [(512, 512), (768, 768), (1024, 1024), (2048, 2048), (512, 768), (832, 1216), (896, 1152), (768, 1344), (640, 1536), (1024, 1536), (1024, 1792), (1248, 1824), (1696, 2528), (1536, 2752), (1792, 2400), (2816, 1536)];
    let mut score = 1;
    let mut why = vec!["no camera data".to_string()];
    if typical.contains(&size) {
        score += 2;
        why.push(format!("{w}x{h} is a usual generator size"));
    } else if w % 64 == 0 && h % 64 == 0 {
        score += 1;
        why.push("both sides are multiples of 64".into());
    }
    if Regex::new(r"(?i)^([0-9a-f]{8}-[0-9a-f]{4}-|comfyui_|\d{5}-\d{6,})").is_ok_and(|r| r.is_match(name)) {
        score += 1;
        why.push("file name looks machine made".into());
    }
    (score >= 3).then(|| format!("Guess only: {}", why.join(", ")))
}

/// Platform, evidence level and the reason. A real camera shot comes first, then the file name, then the metadata.
pub fn classify(metadata: &str, camera: &Camera, marks: &[&str], file_name: &str, size: (u32, u32), heuristics: bool) -> (usize, &'static str, String) {
    let lower = file_name.to_lowercase();
    let text = metadata.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| text.contains(w));
    let iphone = camera.make.eq_ignore_ascii_case("apple") && camera.model.starts_with("iPhone");
    if iphone && camera.shot {
        let edited = if has(&["compositewithtrainedalgorithmicmedia"]) { "; partly edited with AI" } else { "" };
        return (IPHONE, "High", format!("Camera data: {}{edited}", camera.model));
    }
    let rules = [
        r"gemini(?:[_ -]generated[_ -]image)?|nano[_ -]?banana|imagen",
        r"chatgpt|chat[_ -]?gpt|openai[_ -]?generated|dall[_ -]?e",
        r"grok(?:[_ -]?(?:imagine|generated[_ -]?image))?",
        r"qwen(?:[_ -]?(?:image|generated[_ -]?image))?",
        r"comfyui|midjourney|stable[_ -]?diffusion|sdxl|flux|leonardo|firefly|ideogram|novelai",
    ];
    for (n, rule) in rules.iter().enumerate() {
        if Regex::new(&format!("(?:^|[^a-z0-9])(?:{rule})(?:[^a-z0-9]|$)")).is_ok_and(|r| r.is_match(&lower)) {
            return (n, "High", format!("Recognized {} filename pattern: {file_name}", PLATFORMS[n]));
        }
    }
    let synthid = if has(&["synthid"]) { "; Content Credentials declare a SynthID watermark" } else { "" };
    let ai = has(&["trainedalgorithmicmedia", "made with google ai", "edited with google ai"]);
    // "xai" and "x.ai" count only as whole words, not inside other text.
    let grok = Regex::new(r"(?:^|[^a-z0-9])(?:xai|x\.ai)(?:[^a-z0-9]|$)").is_ok_and(|r| r.is_match(&text));
    let vendor = if has(&["gemini-generated-image", "gemini_generated_image", "nano banana", "nano_banana", "gemini-3", "gemini-2.5-flash-image", "google media processing services", "made with google ai"]) || (ai && has(&["google llc", "google c2pa"])) {
        Some(0)
    } else if has(&["openai opco", "gpt-image", "chatgpt", "dall-e", "dall·e"]) {
        Some(1)
    } else if has(&["qwen-image", "qwen_image", "qwen image", "qwen-ai", "tongyi"]) {
        Some(3)
    } else if has(&["grok imagine"]) || grok {
        Some(2)
    } else {
        None
    };
    if let Some(n) = vendor {
        return (n, "Medium", format!("Recognized {} model or issuer metadata marker{synthid}", PLATFORMS[n]));
    }
    // What local generators and other services write.
    let tools: [(&str, &[&str]); 7] = [
        ("Stable Diffusion settings", &["negative prompt:", "cfg scale:", "sd-metadata", "invokeai"]),
        ("ComfyUI workflow", &["\"class_type\"", "ksampler"]),
        ("Midjourney", &["midjourney"]),
        ("FLUX", &["black forest labs", "flux.1", "flux.2"]),
        ("NovelAI", &["novelai"]),
        ("Adobe Firefly", &["firefly"]),
        ("AI source declared in metadata", &["trainedalgorithmicmedia"]),
    ];
    if let Some((tool, _)) = tools.iter().find(|t| has(t.1)) {
        return (OTHER, "Medium", format!("{tool}{synthid}"));
    }
    if let Some(mark) = marks.first() {
        let n = if *mark == "Grok" { 2 } else { 3 };
        return (n, "Low", format!("OCR saw the word '{mark}' in the image (weak visible-mark clue)"));
    }
    if iphone {
        return (IPHONE, "Medium", format!("Made on {} (no shot data: screenshot or saved copy)", camera.model));
    }
    let phone_name = Regex::new(r"^img_(e)?\d{4}").is_ok_and(|r| r.is_match(&lower));
    if camera.screenshot && (phone_name || iphone_screen(size.0, size.1)) {
        return (IPHONE, "Medium", "Screenshot with iPhone name or screen size".into());
    }
    if phone_name && lower.ends_with("png") && iphone_screen(size.0, size.1) {
        return (IPHONE, "Low", "iPhone screenshot name and screen size".into());
    }
    if phone_name && ["heic", "heif", "mov", "aae"].iter().any(|e| lower.ends_with(e)) {
        return (IPHONE, "Low", "iPhone style name and format, but no camera data".into());
    }
    if heuristics && !lower.ends_with(".mov") && !lower.ends_with(".mp4") {
        if let Some(why) = guess(size.0, size.1, camera, file_name) {
            return (SUSPECT, "Low", why);
        }
    }
    (UNKNOWN, "None", "No reliable origin marker found".into())
}

/// OpenAI's provenance check: C2PA and the SynthID watermark, of OpenAI's images only.
fn ask_openai(key: &str, path: &Path, data: &[u8]) -> anyhow::Result<Option<String>> {
    let kind = match crate::codec::extension(path).as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        _ => return Ok(None),
    };
    if data.len() > 50 * 1024 * 1024 {
        return Ok(None);
    }
    let boundary = "sd-image-toolkit-boundary-7f3a9c";
    let mut body = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"image\"\r\nContent-Type: {kind}\r\n\r\n").into_bytes();
    body.extend_from_slice(data);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
        .http_status_as_error(false)
        .timeout_global(Some(std::time::Duration::from_secs(90)))
        .build()
        .into();
    for _ in 0..3 {
        let response = agent
            .post("https://api.openai.com/v1/content_provenance_checks")
            .header("Authorization", &format!("Bearer {key}"))
            .header("Content-Type", &format!("multipart/form-data; boundary={boundary}"))
            .send(&body[..])?;
        let status = response.status().as_u16();
        if status == 429 {
            let wait = response.headers().get("retry-after").and_then(|v| v.to_str().ok()?.parse().ok()).unwrap_or(20u64);
            std::thread::sleep(std::time::Duration::from_secs(wait.min(120)));
            continue;
        }
        anyhow::ensure!(status == 200, "OpenAI answered with HTTP {status}");
        let mut text = String::new();
        response.into_body().into_reader().take(1_000_000).read_to_string(&mut text)?;
        return Ok(detected(&text));
    }
    anyhow::bail!("OpenAI rate limit reached")
}

/// The signals that the answer reports as found.
pub fn detected(answer: &str) -> Option<String> {
    let json: serde_json::Value = serde_json::from_str(answer).ok()?;
    let found: Vec<&str> = json["results"].as_array()?.iter().filter(|r| r["outcome"] == "detected").filter_map(|r| r["type"].as_str()).collect();
    (!found.is_empty()).then(|| format!("OpenAI verification detected: {}", found.join(" + ")))
}

fn inspect(path: PathBuf, ocr: Option<&str>, heuristics: bool) -> (Finding, Vec<u8>) {
    let ext = crate::codec::extension(&path);
    let video = ext == "mov" || ext == "mp4";
    let mut data = Vec::new();
    let read = fs::File::open(&path).and_then(|mut f| {
        const PIECE: u64 = 24 * 1024 * 1024;
        let length = f.metadata()?.len();
        // Videos keep their metadata at the start or at the end.
        if video && length > 2 * PIECE {
            (&mut f).take(PIECE).read_to_end(&mut data)?;
            f.seek(SeekFrom::End(-(PIECE as i64)))?;
        }
        f.take(64 * 1024 * 1024).read_to_end(&mut data)
    });
    // These would have to be decoded whole just for their size.
    let size = if video || ["heic", "heif", "dng", "avif"].contains(&ext.as_str()) { (0, 0) } else { crate::codec::size(&path).unwrap_or((0, 0)) };
    let mut parts = vec![format!("Dimensions: {} x {}", size.0, size.1)];
    let camera = camera(&data);
    parts.push(format!("Camera: {} {}", camera.make, camera.model));
    if !video {
        parts.extend(containers(&data));
        // A camera shot is already decided, so the slow extra tool is not needed.
        if !(camera.shot && camera.model.starts_with("iPhone")) {
            parts.extend(output("exiftool", &["-json", "-G1", "-a", "-s"], &path));
        }
        parts.extend(after_keywords(&data));
    }
    let metadata = parts.join("\n");
    let marks = ocr.filter(|_| !video && !camera.shot).map_or_else(Vec::new, |p| visible_marks(p, &path));
    let (platform, confidence, mut evidence) = classify(&metadata, &camera, &marks, &name(&path), size, heuristics);
    let mut status = "Ready".to_string();
    if let Err(e) = read {
        (evidence, status) = (format!("Could not read the file: {e}"), "ERROR".into());
    }
    (Finding { path, platform, confidence, evidence, metadata: metadata.chars().take(30_000).collect(), status, destination: None }, data)
}

pub fn scan(source: &Path, options: &Options, job: &Job, found: &dyn Fn(Finding)) -> anyhow::Result<()> {
    anyhow::ensure!(source.is_dir(), "choose an existing source folder");
    let any = options.folders.iter().any(|f| !f.trim().is_empty());
    let wanted: [bool; 8] = std::array::from_fn(|n| !any || !options.folders[n].trim().is_empty());
    let ocr = options.ocr && (wanted[2] || wanted[3]);
    let program = ocr.then(tesseract).flatten();
    if ocr && program.is_none() {
        (job.log)("WARNING: Tesseract is not installed, so no OCR is done.".into());
    }
    let mut list = crate::ops::files(source, KINDS, true, None);
    // What already lies in a destination inside the source is left alone.
    let done: Vec<PathBuf> = options.folders.iter().map(|f| PathBuf::from(f.trim())).filter(|f| !f.as_os_str().is_empty() && f != source && f.starts_with(source)).collect();
    list.retain(|p| !done.iter().any(|d| p.starts_with(d)));
    let looking: Vec<&str> = PLATFORMS.iter().zip(wanted).filter(|(_, w)| *w).map(|(p, _)| *p).collect();
    (job.log)(format!("Scanning {} file(s) for: {}", list.len(), if any { looking.join(", ") } else { "everything (no destination set)".into() }));
    let mut counts = [0; PLATFORMS.len()];
    let mut key = options.openai_key.as_deref();
    for (n, path) in list.iter().enumerate() {
        if job.stop.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        let (mut finding, data) = inspect(path.clone(), program, wanted[SUSPECT]);
        // Only what is still open is sent away, never a recognized photo.
        if let Some(k) = key.filter(|_| wanted[1] && (finding.platform == UNKNOWN || finding.platform == SUSPECT)) {
            match ask_openai(k, path, &data) {
                Ok(Some(why)) => (finding.platform, finding.confidence, finding.evidence) = (1, "High", why),
                Ok(None) => {}
                Err(e) => {
                    (job.log)(format!("WARNING: online check stopped: {e}"));
                    key = None;
                }
            }
        }
        if wanted[finding.platform] {
            counts[finding.platform] += 1;
            found(finding);
        }
        (job.progress)(n + 1, list.len());
    }
    let summary: Vec<String> = PLATFORMS.iter().zip(counts).zip(wanted).filter(|(_, w)| *w).map(|((p, c), _)| format!("{p}: {c}")).collect();
    (job.log)(format!("Scan complete: {}", summary.join(" | ")));
    Ok(())
}

/// Which files go where. Fails if a chosen folder does not exist.
pub fn plan(results: &[Finding], folders: &[String; 8]) -> Result<Vec<(usize, PathBuf)>, String> {
    let mut list = Vec::new();
    for (n, f) in results.iter().enumerate() {
        let folder = folders[f.platform].trim();
        if f.destination.is_some() || folder.is_empty() {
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
                for sidecar in ["AAE", "aae"] {
                    let from = f.path.with_extension(sidecar);
                    let beside = to.with_extension(sidecar);
                    if f.platform == IPHONE && from.is_file() && !beside.exists() {
                        if let Err(e) = fs::rename(&from, &beside) {
                            log.push(format!("WARNING: {} stayed behind: {e}", from.display()));
                        }
                    }
                }
                (f.status, f.destination) = ("Moved".into(), Some(to));
                done += 1;
            }
            Err(e) => {
                f.status = "ERROR".into();
                log.push(format!("ERROR: {}: {e}", f.path.display()));
            }
        }
    }
    log.push(format!("{} {done} file(s).", if dry { "Previewed" } else { "Moved" }));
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

    fn judge(metadata: &str, camera: &Camera, name: &str, size: (u32, u32)) -> usize {
        classify(metadata, camera, &[], name, size, true).0
    }

    #[test]
    fn names_markers_and_guesses() {
        let none = Camera::default();
        assert_eq!(judge("made by chatgpt", &none, "Gemini_Generated_Image_1.png", (0, 0)), 0);
        assert_eq!(judge("credit: xAI", &none, "a.png", (0, 0)), 2);
        assert_eq!(judge("maxaimum", &none, "a.png", (500, 333)), UNKNOWN);
        assert_eq!(judge("Steps: 20, CFG scale: 7", &none, "a.png", (0, 0)), OTHER);
        assert_eq!(judge("", &none, "a.png", (1024, 1024)), SUSPECT);
        assert_eq!(judge("", &none, "IMG_0042.PNG", (1170, 2532)), IPHONE);
        assert_eq!(judge("", &none, "shot.png", (1170, 2532)), UNKNOWN);
    }

    #[test]
    fn finds_an_iphone_in_exif() {
        // A little TIFF block: Make, Model and an exposure time.
        let mut data = b"xxExif\0\0MM\0*\0\0\0\x08\0\x03".to_vec();
        for (tag, count, value) in [(0x010fu16, 6u32, 50u32), (0x0110, 10, 56), (0x829a, 1, 0)] {
            data.extend(tag.to_be_bytes());
            data.extend(2u16.to_be_bytes());
            data.extend(count.to_be_bytes());
            data.extend(value.to_be_bytes());
        }
        data.extend([0; 4]);
        data.extend(b"Apple\0iPhone 15\0");
        let camera = camera(&data);
        assert_eq!((camera.model.as_str(), camera.shot), ("iPhone 15", true));
        assert_eq!(judge("", &camera, "IMG_1.JPG", (4032, 3024)), IPHONE);
    }

    #[test]
    fn reads_the_answer_of_openai() {
        let answer = r#"{"results":[{"type":"c2pa","outcome":"not_detected"},{"type":"synthid","outcome":"detected"}]}"#;
        assert!(detected(answer).unwrap().contains("synthid"));
    }
}
