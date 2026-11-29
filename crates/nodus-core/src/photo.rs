//! Сжатие фото при отправке (дополнение к ADR‑025): PNG, WebP и BMP длиннее
//! 2560 px по стороне или тяжелее 1 МиБ пересобираются в JPEG (качество 85) со
//! стороной не больше 2560 — собеседник скачивает меньше, превью быстрее.
//! JPEG не трогаем (уже сжат), GIF — анимация.
//! ponytail: без ориентации EXIF (приложение повернёт само) и без перекодирования
//! в AVIF/WebP; файлы тяжелее 32 МиБ не декодируем — память.

use image::{DynamicImage, GenericImageView, ImageEncoder};
use std::io::Cursor;

pub(crate) const MAX_SIDE: u32 = 2560;
const QUALITY: u8 = 85;
const KEEP_BYTES: usize = 1024 * 1024;
const DECODE_LIMIT: usize = 32 * 1024 * 1024;

/// Пересобранное фото с новым именем; `None` — файл оставляем как есть.
pub(crate) fn compress(name: &str, bytes: &[u8]) -> Result<Option<(String, Vec<u8>)>, String> {
    let lower = name.to_lowercase();
    if !["png", "webp", "bmp"]
        .iter()
        .any(|ext| lower.ends_with(ext))
        || bytes.len() > DECODE_LIMIT
    {
        return Ok(None);
    }
    let img = image::load_from_memory(bytes).map_err(|e| format!("фото не разобралось: {e}"))?;
    let (w, h) = img.dimensions();
    if w <= MAX_SIDE && h <= MAX_SIDE && bytes.len() <= KEEP_BYTES {
        return Ok(None);
    }
    let scaled = fit(img);
    let mut out = Cursor::new(Vec::new());
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, QUALITY)
        .write_image(
            scaled.as_bytes(),
            scaled.width(),
            scaled.height(),
            scaled.color().into(),
        )
        .map_err(|e| format!("JPEG не собрался: {e}"))?;
    let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
    Ok(Some((format!("{stem}.jpg"), out.into_inner())))
}

fn fit(img: DynamicImage) -> DynamicImage {
    let (w, h) = img.dimensions();
    if w.max(h) <= MAX_SIDE {
        return img;
    }
    img.resize(MAX_SIDE, MAX_SIDE, image::imageops::FilterType::Triangle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        // Градиент с шумом: PNG от такого не избавляется, JPEG — тем более.
        let img = image::ImageBuffer::from_fn(w, h, |x, y| {
            image::Rgb([
                (x * 7 % 251) as u8,
                (y * 13 % 241) as u8,
                ((x ^ y) % 256) as u8,
            ])
        });
        let mut out = Vec::new();
        image::codecs::png::PngEncoder::new(&mut Cursor::new(&mut out))
            .write_image(img.as_raw(), w, h, image::ExtendedColorType::Rgb8)
            .unwrap();
        out
    }

    /// Большой PNG пересобирается в JPEG со стороной 2560 и меньшим размером;
    /// маленький, JPEG и чужой формат не трогаются; битый PNG — ошибка.
    #[test]
    fn big_photo_shrinks_to_jpeg() {
        let big = png(2700, 1600);
        let (name, bytes) = compress("Маки в Киргизии.png", &big)
            .unwrap()
            .expect("пересобран");
        assert_eq!(name, "Маки в Киргизии.jpg");
        let img = image::load_from_memory(&bytes).unwrap();
        assert_eq!(img.dimensions(), (2560, 1517));
        assert!(bytes.len() < big.len(), "{} < {}", bytes.len(), big.len());

        assert_eq!(compress("маленький.png", &png(100, 100)).unwrap(), None);
        assert_eq!(compress("готовый.jpg", &big).unwrap(), None);
        assert_eq!(compress("док.pdf", &[0; 10]).unwrap(), None);
        assert!(compress("битый.png", &[1, 2, 3]).is_err());
    }
}
