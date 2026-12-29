# SD Image Toolkit (Rust)

Native Windows version of the Python toolkit: Resize & Snap, Sort by aspect ratio, Remove duplicates, Convert HEIC/DNG to PNG, Live Photo frame, Saturation, AI Origin.

Differences from the Python version:

- Resize writes all results straight into the output folder. Equal names get `_1`, `_2`.
- Existing files are never overwritten.
- HEIC, HEIF, DNG and AVIF are read by Windows: install the matching image extensions from the Microsoft Store.
- FFmpeg for Live Photos is downloaded on first use into `runtime/` beside the program.

Build: `cargo build --release`. The font licences are in `assets/`; keep them with copies of the program.

AI Origin sorts pictures into Gemini, ChatGPT, Grok, Qwen or Unknown by file name and embedded metadata. It cannot read SynthID, and metadata can be missing or changed. ExifTool (on PATH) and Tesseract OCR are used if installed.
