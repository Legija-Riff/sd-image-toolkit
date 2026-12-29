//! The six tools.

use crate::codec::{self, extension, load};
use anyhow::{bail, Context, Result};
use image::{codecs::jpeg::JpegEncoder, imageops::FilterType, RgbImage};
use rayon::prelude::*;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

pub const IMAGES: &[&str] = &["png", "jpg", "jpeg", "webp", "bmp", "tiff", "tif", "avif", "heic", "heif", "dng"];
const PHONE: &[&str] = &["heic", "heif", "dng"];

#[derive(Clone)]
pub enum Task {
    Resize { max_edge: u32, multiple: u32 },
    Sort { recursive: bool, dry: bool },
    Duplicates { dry: bool },
    Convert { delete: bool },
    LivePhoto { delete: bool },
    Saturation { value: i32 },
}

/// How a running task talks to the window, and hears that it should stop.
pub struct Job<'a> {
    pub log: &'a (dyn Fn(String) + Sync),
    pub progress: &'a (dyn Fn(usize, usize) + Sync),
    pub stop: &'a AtomicBool,
}

impl Job<'_> {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

/// All files with these endings, leaving out what lies in `skip`.
pub fn files(folder: &Path, kinds: &[&str], recursive: bool, skip: Option<&Path>) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = walkdir::WalkDir::new(folder)
        .max_depth(if recursive { usize::MAX } else { 1 })
        .into_iter()
        .filter_entry(|e| skip.is_none_or(|s| !e.path().starts_with(s)))
        .flatten()
        .filter(|e| e.file_type().is_file() && kinds.contains(&extension(e.path()).as_str()))
        .map(|e| e.into_path())
        .collect();
    found.sort();
    found
}

/// A target that neither exists nor was given to another file of this run.
pub fn free(folder: &Path, stem: &str, ext: &str, taken: &mut HashSet<String>) -> PathBuf {
    let mut n = 0;
    loop {
        let name = if n == 0 { format!("{stem}.{ext}") } else { format!("{stem}_{n}.{ext}") };
        let path = folder.join(name);
        // Windows does not tell capital letters apart.
        if !path.exists() && taken.insert(path.to_string_lossy().to_lowercase()) {
            return path;
        }
        n += 1;
    }
}

fn stem(path: &Path) -> String {
    path.file_stem().unwrap_or_default().to_string_lossy().to_string()
}

pub fn name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().to_string()
}

/// The size for Stable Diffusion: long edge within `max_edge`, both sides rounded up to the multiple.
pub fn snapped(w: u32, h: u32, max_edge: u32, multiple: u32) -> (u32, u32) {
    let scale = (max_edge as f64 / w.max(h) as f64).min(1.0);
    let snap = |v: u32| (((v as f64 * scale / multiple as f64) - 1e-9).ceil() as u32 * multiple).max(multiple);
    (snap(w), snap(h))
}

fn save_jpeg(picture: &RgbImage, to: &Path) -> Result<()> {
    let mut out = std::io::BufWriter::new(fs::File::options().write(true).create_new(true).open(to)?);
    JpegEncoder::new_with_quality(&mut out, 95).encode_image(picture)?;
    std::io::Write::flush(&mut out)?;
    Ok(())
}

/// As Pillow's ImageEnhance.Color: away from, or towards, the grey of each pixel.
pub fn saturate(picture: &mut RgbImage, factor: f32) {
    for p in picture.pixels_mut() {
        let grey = (p[0] as f32 * 299.0 + p[1] as f32 * 587.0 + p[2] as f32 * 114.0) / 1000.0;
        for c in &mut p.0 {
            *c = (grey + factor * (*c as f32 - grey)).round().clamp(0.0, 255.0) as u8;
        }
    }
}

/// Runs the same work on many files at once.
fn parallel(job: &Job, list: &[(PathBuf, PathBuf)], work: impl Fn(&Path, &Path) -> Result<String> + Sync) {
    let (done, failed) = (AtomicUsize::new(0), AtomicUsize::new(0));
    list.par_iter().for_each(|(from, to)| {
        if job.stopped() {
            return;
        }
        match to.parent().map_or(Ok(()), fs::create_dir_all).map_err(Into::into).and_then(|_| work(from, to)) {
            Ok(line) => (job.log)(format!("OK: {line}")),
            Err(e) => {
                failed.fetch_add(1, Ordering::Relaxed);
                (job.log)(format!("ERROR: {}: {e:#}", name(from)));
            }
        }
        (job.progress)(done.fetch_add(1, Ordering::Relaxed) + 1, list.len());
    });
    let (done, failed) = (done.into_inner(), failed.into_inner());
    (job.log)(format!("--- COMPLETE: {} OK, {failed} failed, {} not done ---", done - failed, list.len() - done));
}

/// Where each file goes, keeping the subfolders.
fn mirrored(list: Vec<PathBuf>, input: &Path, output: &Path, suffix: &str, ext: &str) -> Vec<(PathBuf, PathBuf)> {
    let mut taken = HashSet::new();
    list.into_iter()
        .map(|from| {
            let folder = output.join(from.parent().and_then(|p| p.strip_prefix(input).ok()).unwrap_or(Path::new("")));
            let to = free(&folder, &format!("{}{suffix}", stem(&from)), ext, &mut taken);
            (from, to)
        })
        .collect()
}

pub fn run(task: &Task, input: &Path, output: &Path, job: &Job) -> Result<()> {
    if !input.is_dir() {
        bail!("select a valid input folder");
    }
    let needs_output = !matches!(task, Task::Sort { .. } | Task::Duplicates { .. });
    if needs_output && output.as_os_str().is_empty() {
        bail!("select an output folder");
    }
    // Results inside the input folder are not read again, unless both folders are the same.
    let skip = (!output.as_os_str().is_empty() && output != input).then_some(output);
    match *task {
        Task::Resize { max_edge, multiple } => {
            // Everything goes straight into the output folder.
            let mut taken = HashSet::new();
            let list: Vec<_> = files(input, IMAGES, true, skip)
                .into_iter()
                .map(|from| {
                    let to = free(output, &format!("{}_resized", stem(&from)), "jpg", &mut taken);
                    (from, to)
                })
                .collect();
            (job.log)(format!("Resizing {} images", list.len()));
            parallel(job, &list, |from, to| {
                let picture = load(from)?.to_rgb8();
                let (w, h) = picture.dimensions();
                let (nw, nh) = snapped(w, h, max_edge.max(1), multiple.max(1));
                save_jpeg(&image::imageops::resize(&picture, nw, nh, FilterType::Lanczos3), to)?;
                Ok(format!("{w}x{h} -> {nw}x{nh} | {}", name(to)))
            });
        }
        Task::Saturation { value } => {
            let factor = (1.0 + value as f32 / 100.0).clamp(0.0, 3.0);
            let list = mirrored(files(input, IMAGES, true, skip), input, output, &format!("_sat{value}"), "jpg");
            (job.log)(format!("Saturation factor {factor:.2} on {} images", list.len()));
            parallel(job, &list, |from, to| {
                let mut picture = load(from)?.to_rgb8();
                saturate(&mut picture, factor);
                save_jpeg(&picture, to)?;
                Ok(name(to))
            });
        }
        Task::Convert { delete } => {
            let list = mirrored(files(input, PHONE, true, skip), input, output, "", "png");
            (job.log)(format!("Converting {} HEIC / HEIF / DNG files", list.len()));
            parallel(job, &list, |from, to| {
                load(from)?.save(to)?;
                if delete {
                    fs::remove_file(from)?;
                }
                Ok(format!("{} -> {}", name(from), name(to)))
            });
        }
        Task::LivePhoto { delete } => {
            let list = mirrored(files(input, &["mov"], true, skip), input, output, "", "png");
            if list.is_empty() {
                (job.log)("No .mov files found.".into());
                return Ok(());
            }
            let ffmpeg = codec::ffmpeg(&|line| (job.log)(line))?;
            parallel(job, &list, |from, to| {
                best_frame(&ffmpeg, from, to)?;
                if delete {
                    fs::remove_file(from)?;
                }
                Ok(format!("{} -> {}", name(from), name(to)))
            });
        }
        Task::Sort { recursive, dry } => sort(input, output, recursive, dry, job)?,
        Task::Duplicates { dry } => duplicates(input, dry, job),
    }
    Ok(())
}

fn quiet(program: &Path) -> Command {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut command = Command::new(program);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    command
}

/// The frame Apple marked, if the file says so plainly, or else the middle one.
fn best_frame(ffmpeg: &Path, from: &Path, to: &Path) -> Result<()> {
    let info = quiet(ffmpeg).args(["-hide_banner", "-i"]).arg(from).output().context("cannot start FFmpeg")?;
    let info = String::from_utf8_lossy(&info.stderr).to_string();
    let after = |key: &str| info.lines().find(|l| l.to_lowercase().contains(key)).and_then(|l| l.split_once(':')).map(|(_, v)| v.trim().to_string());
    let length = after("duration").and_then(|d| {
        d.split(',').next()?.split(':').try_fold(0.0, |all, part| part.parse::<f64>().ok().map(|p| all * 60.0 + p))
    });
    let length = length.context("cannot read the length of the video")?;
    let marked = after("still-image-time").and_then(|v| v.parse::<f64>().ok()).filter(|t| *t >= 0.0);
    let at = marked.unwrap_or(length / 2.0).min((length - 0.05).max(0.0));
    let status = quiet(ffmpeg).args(["-v", "error", "-nostdin", "-n", "-ss", &format!("{at:.3}"), "-i"]).arg(from).args(["-frames:v", "1"]).arg(to).status()?;
    if !status.success() || !to.is_file() {
        bail!("no frame could be read");
    }
    Ok(())
}

/// The name of the aspect ratio folder.
pub fn ratio_folder(w: u32, h: u32) -> String {
    if w == 0 || h == 0 {
        return "invalid".into();
    }
    let wide = w >= h;
    let ratio = w.max(h) as f64 / w.min(h) as f64;
    let common = [(1, 1), (4, 3), (3, 2), (5, 4), (16, 9), (16, 10), (21, 9), (32, 9), (64, 27)];
    let off = |(a, b): &(u32, u32)| (ratio - *a as f64 / *b as f64).abs();
    let best = common.iter().min_by(|x, y| off(x).total_cmp(&off(y))).copied().unwrap_or((1, 1));
    if off(&best) <= 0.03 {
        let (a, b) = best;
        return if wide { format!("{a}-{b}") } else { format!("{b}-{a}") };
    }
    let (mut a, mut b) = (w, h);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    // Long side first, as the Python version names them.
    let (long, short) = (w.max(h) / a, w.min(h) / a);
    format!("custom-{long}-{short}")
}

fn sort(input: &Path, output: &Path, recursive: bool, dry: bool, job: &Job) -> Result<()> {
    let output = if output.as_os_str().is_empty() { input.join("organized_by_ratio") } else { output.to_path_buf() };
    let list = files(input, IMAGES, recursive, (output != input).then_some(output.as_path()));
    (job.log)(format!("Found {} images to sort{}", list.len(), if dry { " (dry run)" } else { "" }));
    let (mut moved, mut skipped) = (0, 0);
    for (n, from) in list.iter().enumerate() {
        if job.stopped() {
            break;
        }
        let folder = size(from);
        let target = output.join(&folder).join(name(from));
        if target.exists() {
            skipped += 1;
            (job.log)(format!("Skipped, already in {folder}/: {}", name(from)));
        } else if dry {
            (job.log)(format!("Would move -> {folder}/: {}", name(from)));
        } else {
            let result = fs::create_dir_all(output.join(&folder)).and_then(|_| {
                // A rename does not work from one drive to another.
                fs::rename(from, &target).or_else(|_| fs::copy(from, &target).and_then(|_| fs::remove_file(from)))
            });
            match result {
                Ok(()) => {
                    moved += 1;
                    (job.log)(format!("Moved -> {folder}/: {}", name(from)));
                }
                Err(e) => (job.log)(format!("Failed to move {}: {e}", name(from))),
            }
        }
        (job.progress)(n + 1, list.len());
    }
    (job.log)(format!("--- SORT COMPLETE: {moved} moved, {skipped} skipped ---"));
    Ok(())
}

fn size(path: &Path) -> String {
    codec::size(path).map_or_else(|_| "corrupted".into(), |(w, h)| ratio_folder(w, h))
}

fn hash(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut hasher = Sha256::new();
    std::io::copy(&mut fs::File::open(path)?, &mut hasher)?;
    Ok(hasher.finalize().to_vec())
}

fn duplicates(input: &Path, dry: bool, job: &Job) {
    let list = files(input, IMAGES, true, None);
    let mut by_size: HashMap<u64, usize> = HashMap::new();
    let sizes: Vec<u64> = list.iter().map(|p| fs::metadata(p).map_or(0, |m| m.len())).collect();
    sizes.iter().for_each(|s| *by_size.entry(*s).or_default() += 1);
    // Only files of equal size can be equal.
    let candidates: Vec<(&PathBuf, u64)> = list.iter().zip(sizes).filter(|(_, s)| by_size[s] > 1).collect();
    (job.log)(format!("Scanning {} images, {} to compare. {}", list.len(), candidates.len(), if dry { "Dry run." } else { "Duplicates WILL be deleted." }));
    let done = AtomicUsize::new(0);
    let hashed: Vec<_> = candidates
        .par_iter()
        .map(|(path, size)| {
            let hash = if job.stopped() { None } else { hash(path).ok() };
            (job.progress)(done.fetch_add(1, Ordering::Relaxed) + 1, candidates.len());
            (*path, *size, hash)
        })
        .collect();
    let mut seen: HashMap<Vec<u8>, &PathBuf> = HashMap::new();
    let (mut count, mut bytes) = (0, 0);
    for (path, size, hash) in hashed {
        if job.stopped() {
            break;
        }
        let Some(hash) = hash else { continue };
        let Some(first) = seen.get(&hash) else {
            seen.insert(hash, path);
            continue;
        };
        count += 1;
        bytes += size;
        let what = if dry { "would be deleted".to_string() } else { fs::remove_file(path).map_or_else(|e| format!("error: {e}"), |_| "DELETED".into()) };
        (job.log)(format!("[DUPE] {} -> copy of {}: {what}", path.display(), first.display()));
    }
    (job.log)(format!("--- Duplicates: {count} | {:.2} MB ---", bytes as f64 / 1_048_576.0));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_snap_as_in_python() {
        assert_eq!(snapped(4032, 3024, 1920, 64), (1920, 1472));
        assert_eq!(snapped(500, 300, 1920, 64), (512, 320));
        assert_eq!(ratio_folder(1920, 1080), "16-9");
        assert_eq!(ratio_folder(1080, 1920), "9-16");
    }

    #[test]
    fn resize_puts_everything_in_one_folder() {
        let root = std::env::temp_dir().join(format!("sd-{}", std::process::id()));
        let (input, output) = (root.join("in"), root.join("out"));
        for folder in ["a", "b"] {
            fs::create_dir_all(input.join(folder)).unwrap();
            RgbImage::new(300, 200).save(input.join(folder).join("x.png")).unwrap();
        }
        let stop = AtomicBool::new(false);
        let job = Job { log: &|line| println!("{line}"), progress: &|_, _| {}, stop: &stop };
        run(&Task::Resize { max_edge: 128, multiple: 64 }, &input, &output, &job).unwrap();
        let mut names: Vec<_> = fs::read_dir(&output).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        assert_eq!(names, ["x_resized.jpg", "x_resized_1.jpg"]);
        assert_eq!(image::image_dimensions(output.join("x_resized.jpg")).unwrap(), (128, 128));
        run(&Task::Duplicates { dry: false }, &input, Path::new(""), &job).unwrap();
        assert_eq!(files(&input, IMAGES, true, None).len(), 1);
        fs::remove_dir_all(root).unwrap();
    }
}
