# SD Image Toolkit (Rust)

Native Windows version of the Python toolkit: Resize & Snap, Sort by aspect ratio, Remove duplicates, Convert HEIC/DNG to PNG, Live Photo frame, Saturation, AI Origin.

Differences from the Python version:

- Resize writes all results straight into the output folder. Equal names get `_1`, `_2`.
- Existing files are never overwritten.
- HEIC, HEIF, DNG and AVIF are read by Windows: install the matching image extensions from the Microsoft Store.
- FFmpeg for Live Photos is downloaded on first use into `runtime/` beside the program.

Build: `cargo build --release`. The font licences are in `assets/`; keep them with copies of the program.

## AI Origin

Only the destination fields that are filled are searched for and listed; with all empty, everything is. A destination for Suspected AI turns the heuristic guess on.

Sorts photos and videos into Gemini, ChatGPT, Grok, Qwen, Other AI, iPhone, Suspected AI or Unknown, in this order of evidence: iPhone camera data, file name, embedded metadata (including generator settings and Content Credentials), optional OCR, optional heuristic guess.

- SynthID cannot be read locally. The optional OpenAI check uploads unknown and suspected images to OpenAI, needs an API key, and recognizes OpenAI images only.
- The heuristic uses size and file name only. Check "Suspected AI" by eye.
- Copies whose metadata was stripped (messengers, social media) stay Unknown.
- An iPhone photo's `.AAE` edit file moves with it. ExifTool and Tesseract are used if installed.
