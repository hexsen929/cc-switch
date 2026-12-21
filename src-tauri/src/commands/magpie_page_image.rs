//! Bounded PNG operations exposed by the isolated Magpie Page bridge.

use std::{
    borrow::Cow,
    io::Cursor,
    path::Path,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use base64::Engine;
use serde_json::{json, Value};
use tauri_plugin_dialog::DialogExt;

const MAX_PNG_BYTES: usize = 16 * 1024 * 1024;
const MAX_PNG_SIDE: u32 = 8192;
const IMAGE_RATE_LIMIT: Duration = Duration::from_millis(500);
static LAST_IMAGE_OPERATION: LazyLock<Mutex<Option<Instant>>> = LazyLock::new(|| Mutex::new(None));

struct DecodedPng {
    width: usize,
    height: usize,
    rgba: Vec<u8>,
    original: Vec<u8>,
}

/// Handles the Page bridge's image.copy and image.save calls. The caller passes
/// a PNG data URL created from a Blob inside the opaque iframe. Paths are
/// selected by the native save dialog, so the page cannot write arbitrary files.
pub async fn handle<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    method: &str,
    params: &Value,
) -> Result<Option<Value>, String> {
    if method != "image.copy" && method != "image.save" {
        return Ok(None);
    }
    check_rate_limit()?;
    let data_url = params
        .get("png")
        .and_then(Value::as_str)
        .ok_or_else(|| "Magpie image operation needs a PNG data URL".to_owned())?;
    let decoded = decode_png_data_url(data_url)?;
    if method == "image.copy" {
        tauri::async_runtime::spawn_blocking(move || {
            let mut clipboard = arboard::Clipboard::new()
                .map_err(|_| "Could not open the system image clipboard".to_owned())?;
            clipboard
                .set_image(arboard::ImageData {
                    width: decoded.width,
                    height: decoded.height,
                    bytes: Cow::Owned(decoded.rgba),
                })
                .map_err(|_| "Could not copy the Magpie page image".to_owned())?;
            Ok::<_, String>(())
        })
        .await
        .map_err(|_| "Magpie image clipboard operation failed".to_owned())??;
        return Ok(Some(json!({"copied": true})));
    }

    let name = safe_png_name(
        params
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("image"),
    );
    let picked = tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .add_filter("PNG image", &["png"])
            .set_file_name(&name)
            .blocking_save_file()
    })
    .await
    .map_err(|_| "Could not open the image save dialog".to_owned())?;
    let Some(picked) = picked else {
        return Ok(Some(json!({"path": ""})));
    };
    let path = picked
        .into_path()
        .map_err(|_| "The selected image path is invalid".to_owned())?;
    if path.extension().is_none() {
        return Err("The selected image path must end in .png".into());
    }
    if !path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("png"))
    {
        return Err("The selected image path must end in .png".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        std::fs::write(&path, decoded.original)
            .map_err(|_| "Could not save the Magpie page image".to_owned())?;
        Ok::<_, String>(path.to_string_lossy().into_owned())
    })
    .await
    .map_err(|_| "Magpie image save operation failed".to_owned())?
    .map(|path| Some(json!({"path": path})))
}

fn check_rate_limit() -> Result<(), String> {
    let mut last = LAST_IMAGE_OPERATION
        .lock()
        .map_err(|_| "Magpie image operation lock is unavailable".to_owned())?;
    let now = Instant::now();
    if last.is_some_and(|previous| now.duration_since(previous) < IMAGE_RATE_LIMIT) {
        return Err("Magpie page image operations are limited to two per second".into());
    }
    *last = Some(now);
    Ok(())
}

fn decode_png_data_url(data_url: &str) -> Result<DecodedPng, String> {
    let data = data_url
        .strip_prefix("data:image/png;base64,")
        .ok_or_else(|| "Magpie page image must be a base64 PNG".to_owned())?;
    if data.len() > MAX_PNG_BYTES.saturating_mul(4).div_ceil(3) + 4 {
        return Err("Magpie page PNG exceeds 16 MiB".into());
    }
    let original = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|_| "Magpie page PNG is not valid base64".to_owned())?;
    if original.is_empty() || original.len() > MAX_PNG_BYTES {
        return Err("Magpie page PNG must be between 1 byte and 16 MiB".into());
    }
    let mut decoder = png::Decoder::new_with_limits(
        Cursor::new(&original),
        png::Limits {
            bytes: MAX_PNG_BYTES,
        },
    );
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|_| "Magpie page PNG header is invalid".to_owned())?;
    let info = reader.info();
    if info.width == 0
        || info.height == 0
        || info.width > MAX_PNG_SIDE
        || info.height > MAX_PNG_SIDE
    {
        return Err("Magpie page PNG dimensions must be between 1 and 8192 pixels".into());
    }
    let width = info.width as usize;
    let height = info.height as usize;
    let pixel_bytes = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| "Magpie page PNG dimensions overflowed".to_owned())?;
    if pixel_bytes > MAX_PNG_BYTES {
        return Err("Decoded Magpie page PNG exceeds 16 MiB".into());
    }
    let frame_size = reader
        .output_buffer_size()
        .ok_or_else(|| "Decoded Magpie page PNG exceeds its memory limit".to_owned())?;
    if frame_size > MAX_PNG_BYTES {
        return Err("Decoded Magpie page PNG exceeds 16 MiB".into());
    }
    let mut frame = vec![0; frame_size];
    let frame_info = reader
        .next_frame(&mut frame)
        .map_err(|_| "Magpie page PNG pixels are invalid".to_owned())?;
    reader
        .finish()
        .map_err(|_| "Magpie page PNG stream is invalid".to_owned())?;
    let rgba = to_rgba(
        &frame[..frame_info.buffer_size()],
        frame_info.color_type,
        width,
        height,
    )?;
    Ok(DecodedPng {
        width,
        height,
        rgba,
        original,
    })
}

fn to_rgba(
    pixels: &[u8],
    color_type: png::ColorType,
    width: usize,
    height: usize,
) -> Result<Vec<u8>, String> {
    let channel_count = match color_type {
        png::ColorType::Grayscale => 1,
        png::ColorType::Rgb => 3,
        png::ColorType::Indexed => {
            return Err("Indexed Magpie page PNG should be expanded by the decoder".into())
        }
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgba => 4,
    };
    let expected = width
        .checked_mul(height)
        .and_then(|count| count.checked_mul(channel_count))
        .ok_or_else(|| "Magpie page PNG dimensions overflowed".to_owned())?;
    if pixels.len() != expected {
        return Err("Magpie page PNG pixel buffer has an invalid size".into());
    }
    let mut rgba = Vec::with_capacity(width * height * 4);
    for pixel in pixels.chunks_exact(channel_count) {
        match color_type {
            png::ColorType::Grayscale => {
                rgba.extend_from_slice(&[pixel[0], pixel[0], pixel[0], 255])
            }
            png::ColorType::Rgb => rgba.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 255]),
            png::ColorType::GrayscaleAlpha => {
                rgba.extend_from_slice(&[pixel[0], pixel[0], pixel[0], pixel[1]])
            }
            png::ColorType::Rgba => rgba.extend_from_slice(pixel),
            png::ColorType::Indexed => unreachable!("indexed colors rejected above"),
        }
    }
    Ok(rgba)
}

fn safe_png_name(raw: &str) -> String {
    let base = Path::new(raw)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("image")
        .trim();
    let base = base.strip_suffix(".png").unwrap_or(base);
    let safe: String = base
        .chars()
        .filter(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
        .take(80)
        .collect();
    format!("{}.png", if safe.is_empty() { "image" } else { &safe })
}

#[cfg(test)]
mod tests {
    use super::{safe_png_name, to_rgba};

    #[test]
    fn png_names_are_basenames_with_safe_characters() {
        assert_eq!(safe_png_name("../private stuff.png"), "privatestuff.png");
        assert_eq!(safe_png_name("my-render.png"), "my-render.png");
        assert_eq!(safe_png_name(""), "image.png");
    }

    #[test]
    fn png_pixel_formats_convert_to_rgba() {
        assert_eq!(
            to_rgba(&[7], png::ColorType::Grayscale, 1, 1).unwrap(),
            vec![7, 7, 7, 255]
        );
        assert_eq!(
            to_rgba(&[1, 2, 3], png::ColorType::Rgb, 1, 1).unwrap(),
            vec![1, 2, 3, 255]
        );
    }
}
