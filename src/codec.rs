//! Reading pictures of every kind, and fetching FFmpeg for the video work.

use anyhow::{bail, Context, Result};
use image::{DynamicImage, ImageDecoder, ImageReader};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

const FFMPEG_URL: &str = "https://files.pythonhosted.org/packages/2c/c6/fa760e12a2483469e2bf5058c5faff664acf66cadb4df2ad6205b016a73d/imageio_ffmpeg-0.6.0-py3-none-win_amd64.whl";
const FFMPEG_SHA256: &str = "02fa47c83703c37df6bfe4896aab339013f62bf02c5ebf2dce6da56af04ffc0a";

pub fn extension(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

/// Formats that Windows reads for us, with its HEIF, HEVC, AV1 or Raw image extensions.
fn by_windows(ext: &str) -> bool {
    matches!(ext, "heic" | "heif" | "dng" | "avif")
}

/// A picture, turned the right way up.
pub fn load(path: &Path) -> Result<DynamicImage> {
    let ext = extension(path);
    if by_windows(&ext) {
        return windows_load(path, &ext);
    }
    let mut decoder = ImageReader::open(path)?.with_guessed_format()?.into_decoder()?;
    let turn = decoder.orientation()?;
    let mut picture = DynamicImage::from_decoder(decoder)?;
    picture.apply_orientation(turn);
    Ok(picture)
}

/// Width and height as seen, without decoding the whole picture where that can be helped.
pub fn size(path: &Path) -> Result<(u32, u32)> {
    if by_windows(&extension(path)) {
        let picture = load(path)?;
        return Ok((picture.width(), picture.height()));
    }
    let mut decoder = ImageReader::open(path)?.with_guessed_format()?.into_decoder()?;
    let (w, h) = decoder.dimensions();
    use image::metadata::Orientation::*;
    Ok(match decoder.orientation()? {
        Rotate90 | Rotate270 | Rotate90FlipH | Rotate270FlipH => (h, w),
        _ => (w, h),
    })
}

#[cfg(not(windows))]
fn windows_load(_path: &Path, ext: &str) -> Result<DynamicImage> {
    bail!(".{ext} files can only be read on Windows")
}

#[cfg(windows)]
fn windows_load(path: &Path, ext: &str) -> Result<DynamicImage> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::GENERIC_READ;
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::*;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let help = match ext {
        "dng" => "install 'Raw Image Extension' from the Microsoft Store",
        "avif" => "install 'AV1 Video Extension' from the Microsoft Store",
        _ => "install 'HEIF Image Extensions' and 'HEVC Video Extensions' from the Microsoft Store",
    };
    // SAFETY: plain calls of the Windows Imaging Component with live, correctly sized buffers.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let decoder = factory.CreateDecoderFromFilename(PCWSTR(wide.as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).context(help)?;
        // Without the raw codec Windows would hand out only the small preview inside a DNG.
        if ext == "dng" && decoder.GetContainerFormat()? == GUID_ContainerFormatTiff {
            bail!("only the preview can be read; {help}");
        }
        let frame = decoder.GetFrame(0).context(help)?;
        let converter = factory.CreateFormatConverter()?;
        converter.Initialize(&frame, &GUID_WICPixelFormat24bppRGB, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).context(help)?;
        let (mut w, mut h) = (0, 0);
        converter.GetSize(&mut w, &mut h)?;
        let mut data = vec![0u8; w as usize * h as usize * 3];
        converter.CopyPixels(std::ptr::null(), w * 3, &mut data).context(help)?;
        Ok(DynamicImage::ImageRgb8(image::RgbImage::from_raw(w, h, data).context("bad picture size")?))
    }
}

/// FFmpeg beside the program, fetched and checked the first time it is needed.
pub fn ffmpeg(log: &dyn Fn(String)) -> Result<PathBuf> {
    let folder = std::env::current_exe()?.parent().context("no program folder")?.join("runtime");
    let exe = folder.join("ffmpeg.exe");
    if exe.is_file() {
        return Ok(exe);
    }
    log("Downloading FFmpeg (31 MB, once)…".into());
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
        .build()
        .into();
    let mut data = Vec::new();
    std::io::Read::read_to_end(&mut agent.get(FFMPEG_URL).call()?.into_body().into_reader(), &mut data)?;
    let got: String = Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect();
    if got != FFMPEG_SHA256 {
        bail!("the FFmpeg download is damaged (checksum mismatch)");
    }
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(data))?;
    let name = zip.file_names().find(|n| n.contains("binaries/ffmpeg") && n.ends_with(".exe")).context("no FFmpeg in the download")?.to_string();
    std::fs::create_dir_all(&folder)?;
    let part = folder.join("ffmpeg.part");
    std::io::copy(&mut zip.by_name(&name)?, &mut std::fs::File::create(&part)?)?;
    std::fs::rename(part, &exe)?;
    Ok(exe)
}
