//! Голосовые сообщения (M7): запись с микрофона → PCM → моно 16 кГц → µ-law
//! (байт на отсчёт, как в цифровой телефонии, G.711) → deflate. Контейнер:
//! «NODUS-VOICE1», частота u32 LE, затем сжатые байты µ-law. Около 1 МиБ за
//! минуту — файл как файл: шифруется на диске и едет по соединению окнами.
//! ponytail: без Opus (для `audiopus` нужны cmake или системная libopus — их нет
//! на машине сборки); когда появятся — сменить кодек здесь, провод не меняется:
//! принимающий знает только вид файла и длительность.

use std::io::{Read, Write};

pub const HEADER: &[u8] = b"NODUS-VOICE1";
/// Частота контейнера.
pub const RATE: u32 = 16_000;
/// Предел записи — 5 минут, как в Telegram.
pub const MAX_MS: u32 = 5 * 60_000;
/// Расширение файла голосового сообщения.
pub const EXT: &str = "nvoice";

/// Контейнер целиком: заголовок, частота, µ-law сжатый.
pub fn encode(ulaw: &[u8], rate: u32) -> Result<Vec<u8>, String> {
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    e.write_all(ulaw).map_err(|e| e.to_string())?;
    let body = e.finish().map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(HEADER.len() + 4 + body.len());
    out.extend_from_slice(HEADER);
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// Разобрать контейнер: (`µ-law`, частота).
pub fn decode(data: &[u8]) -> Result<(Vec<u8>, u32), String> {
    if data.len() < HEADER.len() + 4 || &data[..HEADER.len()] != HEADER {
        return Err("не голосовое сообщение Nodus".into());
    }
    let rate = u32::from_le_bytes(
        data[HEADER.len()..HEADER.len() + 4]
            .try_into()
            .expect("4 байта"),
    );
    let mut d = flate2::read::ZlibDecoder::new(&data[HEADER.len() + 4..]);
    let mut ulaw = Vec::new();
    d.read_to_end(&mut ulaw)
        .map_err(|e| format!("голосовое сообщение испорчено: {e}"))?;
    Ok((ulaw, rate))
}

/// Длительность в миллисекундах по числу отсчётов.
pub fn duration_ms(samples: usize, rate: u32) -> u32 {
    (samples as u64 * 1000 / rate.max(1) as u64) as u32
}

/// Это файл голосового сообщения (по имени)?
pub fn is_voice(name: &str) -> bool {
    name.to_lowercase().ends_with(&format!(".{EXT}"))
}

/// Формат «M:SS» или «MM:SS».
pub fn clock(ms: u32) -> String {
    let (m, s) = (ms / 60_000, ms / 1000 % 60);
    format!("{m}:{s:02}")
}

const BIAS: i32 = 0x84;
const CLIP: i32 = 32635;
const SEG_END: [i32; 8] = [0x3F, 0x7F, 0xFF, 0x1FF, 0x3FF, 0x7FF, 0xFFF, 0x1FFF];

/// G.711 µ-law (реализация Sun Microsystems, без таблицы).
pub fn linear_to_ulaw(pcm: i16) -> u8 {
    let mut v = (pcm as i32) >> 2;
    let mask = if v < 0 {
        v = -v;
        0x7F
    } else {
        0xFF
    };
    v = v.min(CLIP) + (BIAS >> 2);
    let seg = SEG_END.iter().position(|&e| v <= e).unwrap_or(8);
    if seg >= 8 {
        return 0x7F ^ mask;
    }
    let uval = ((seg as u8) << 4) | ((v >> (seg + 1)) & 0x0F) as u8;
    uval ^ mask
}

/// G.711 µ-law → линейный.
pub fn ulaw_to_linear(u: u8) -> i16 {
    let u = !u as i32;
    let mut t = ((u & 0x0F) << 3) + BIAS;
    t <<= (u & 0x70) >> 4;
    (if u & 0x80 != 0 { BIAS - t } else { t - BIAS }) as i16
}

/// Многоканальный f32 (формат cpal) → моно i16.
pub fn to_mono(samples: &[f32], channels: u16) -> Vec<i16> {
    samples
        .chunks(channels.max(1) as usize)
        .map(|frame| {
            let avg = frame.iter().sum::<f32>() / frame.len() as f32;
            (avg.clamp(-1.0, 1.0) * 32767.0).round() as i16
        })
        .collect()
}

/// Линейная передискретизация моно i16.
pub fn resample(pcm: &[i16], from: u32, to: u32) -> Vec<i16> {
    if from == to || pcm.is_empty() {
        return pcm.to_vec();
    }
    let n = pcm.len() as u64 * to as u64 / from as u64;
    (0..n)
        .map(|i| {
            let pos = i as f64 * from as f64 / to as f64;
            let k = (pos as usize).min(pcm.len() - 1);
            let frac = pos - k as f64;
            let a = pcm[k] as f64;
            let b = pcm[(k + 1).min(pcm.len() - 1)] as f64;
            (a + (b - a) * frac).round() as i16
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ulaw_roundtrip_keeps_signal() {
        for pcm in [-32768i16, -3000, -132, -1, 0, 1, 131, 2999, 32767] {
            let back = ulaw_to_linear(linear_to_ulaw(pcm));
            let err = (back as i32 - pcm as i32).abs();
            // Шаг квантования растёт с амплитудой: ошибка не больше шага сегмента.
            assert!(
                err <= 16 + (pcm.unsigned_abs() as i32 >> 5) * 2,
                "{pcm} → {back}"
            );
        }
    }

    #[test]
    fn container_roundtrip() {
        let pcm: Vec<i16> = (0..1600)
            .map(|i| ((i as f32 * 0.1).sin() * 8000.0) as i16)
            .collect();
        let ulaw: Vec<u8> = pcm.iter().map(|&s| linear_to_ulaw(s)).collect();
        let file = encode(&ulaw, RATE).unwrap();
        assert_eq!(duration_ms(ulaw.len(), RATE), 100);
        let (back, rate) = decode(&file).unwrap();
        assert_eq!((rate, back.len()), (RATE, ulaw.len()));
        assert!(decode(b"PNG.....").is_err());
        assert!(
            decode(&file[..file.len() - 7]).is_err(),
            "обрезанное не разбирается"
        );
    }

    #[test]
    fn mono_and_resample() {
        let stereo = [0.5f32, -0.5, 1.0, 1.0];
        assert_eq!(to_mono(&stereo, 2), vec![0, 32767]);
        let pcm = vec![0i16, 1000, 2000, 3000];
        assert_eq!(resample(&pcm, 16_000, 8_000), vec![0, 2000]);
        assert_eq!(resample(&pcm, 16_000, 32_000).len(), 8);
        assert_eq!(clock(65_000), "1:05");
        assert_eq!(clock(5_000), "0:05");
        assert!(is_voice("голос.nvoice"));
        assert!(!is_voice("photo.png"));
    }
}
