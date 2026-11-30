//! Запись и воспроизведение голосовых сообщений (M7) через rodio/cpal.
//! Кодек и контейнер — [`nodus_core::voice`]: записываем моно 16 кГц, играем
//! как есть (rodio сам подгоняет под устройство). Звонки (M8) — Opus: 20 мс
//! моно 16 кГц, 24 кбит/с (≈60 байт на кадр вместо 320 у µ-law).
//! ponytail: без эхоподавления — macOS даёт его системным voice‑processing, но
//! cpal не умеет VPIO; пока — наушники.

use nodus_core::voice;
use rodio::buffer::SamplesBuffer;
use rodio::microphone::MicrophoneBuilder;
use rodio::{DeviceSinkBuilder, Player};
use std::num::{NonZeroU16, NonZeroU32};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Идущая запись с микрофона; `finish` останавливает и возвращает PCM 16 кГц.
pub struct Capture {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<Result<Vec<i16>, String>>>,
}

impl Capture {
    pub fn start() -> Result<Self, String> {
        let mic = MicrophoneBuilder::new()
            .default_device()
            .map_err(|e| format!("Микрофон не найден: {e}"))?
            .default_config()
            .map_err(|e| format!("Микрофон не настроен: {e}"))?
            .open_stream()
            .map_err(|e| format!("Микрофон не открылся: {e}"))?;
        let cfg = mic.config();
        let (rate, channels) = (cfg.sample_rate.get(), cfg.channel_count.get());
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        // Страховка от бесконечной записи, если таймер не сработал: 6 минут.
        let max_raw = rate as usize * channels as usize * 360;
        let thread = std::thread::Builder::new()
            .name("nodus-voice-rec".into())
            .spawn(move || {
                let mut raw = Vec::new();
                for s in mic {
                    raw.push(s);
                    if flag.load(Ordering::Relaxed) || raw.len() > max_raw {
                        break;
                    }
                }
                let pcm = voice::to_mono(&raw, channels);
                Ok(voice::resample(&pcm, rate, voice::RATE))
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }

    /// Остановить запись: PCM моно 16 кГц.
    pub fn finish(mut self) -> Result<Vec<i16>, String> {
        self.stop.store(true, Ordering::Relaxed);
        self.thread
            .take()
            .expect("поток записи есть")
            .join()
            .map_err(|_| "поток записи умер".to_string())?
    }
}

/// Разобранный контейнер в файл `.nvoice` (то, что уходит как вложение).
pub fn encode(pcm: &[i16]) -> Result<Vec<u8>, String> {
    let ulaw: Vec<u8> = pcm.iter().map(|&s| voice::linear_to_ulaw(s)).collect();
    voice::encode(&ulaw, voice::RATE)
}

/// Играющее голосовое: позиция, пауза, конец.
pub struct Playing {
    _sink: rodio::MixerDeviceSink,
    player: Player,
}

impl Playing {
    pub fn start(bytes: &[u8]) -> Result<Self, String> {
        let (ulaw, rate) = voice::decode(bytes)?;
        let pcm: Vec<f32> = ulaw
            .iter()
            .map(|&u| voice::ulaw_to_linear(u) as f32 / 32768.0)
            .collect();
        let buffer = SamplesBuffer::new(
            NonZeroU16::new(1).expect("1 ≠ 0"),
            NonZeroU32::new(rate).ok_or("частота 0")?,
            pcm,
        );
        let sink = DeviceSinkBuilder::open_default_sink().map_err(|e| format!("Динамик: {e}"))?;
        let player = Player::connect_new(sink.mixer());
        player.append(buffer);
        Ok(Self {
            _sink: sink,
            player,
        })
    }

    pub fn position_ms(&self) -> u32 {
        self.player.get_pos().as_millis() as u32
    }

    pub fn paused(&self) -> bool {
        self.player.is_paused()
    }

    pub fn toggle(&self) {
        if self.player.is_paused() {
            self.player.play();
        } else {
            self.player.pause();
        }
    }

    pub fn done(&self) -> bool {
        self.player.empty()
    }
}

/// Опытное значение: 20 мс моно 16 кГц = 320 отсчётов.
pub const OPUS_FRAME: usize = voice::RATE as usize / 50;

fn opus_encoder() -> Result<opus::Encoder, String> {
    let mut enc = opus::Encoder::new(voice::RATE, opus::Channels::Mono, opus::Application::Voip)
        .map_err(|e| e.to_string())?;
    enc.set_bitrate(opus::Bitrate::Bits(24_000))
        .map_err(|e| e.to_string())?;
    enc.set_complexity(5).map_err(|e| e.to_string())?;
    Ok(enc)
}

/// Поток с микрофона для звонка: Opus 16 кГц моно, кадры по 20 мс; заканчивается,
/// когда получатель (подписка) исчезает.
pub fn mic_chunks() -> iced::futures::channel::mpsc::UnboundedReceiver<Vec<u8>> {
    let (tx, rx) = iced::futures::channel::mpsc::unbounded();
    std::thread::Builder::new()
        .name("nodus-call-mic".into())
        .spawn(move || {
            let mic = match MicrophoneBuilder::new()
                .default_device()
                .map_err(|e| e.to_string())
                .and_then(|b| b.default_config().map_err(|e| e.to_string()))
                .and_then(|b| b.open_stream().map_err(|e| e.to_string()))
            {
                Ok(mic) => mic,
                Err(_) => return,
            };
            let Ok(mut enc) = opus_encoder() else {
                return;
            };
            let cfg = mic.config();
            let (rate, channels) = (cfg.sample_rate.get(), cfg.channel_count.get());
            let chunk = (rate as usize * channels as usize / 50).max(1);
            let mut raw = Vec::with_capacity(chunk * 2);
            for s in mic {
                raw.push(s);
                if raw.len() >= chunk {
                    let pcm = voice::to_mono(&raw, channels);
                    let mut pcm = voice::resample(&pcm, rate, voice::RATE);
                    raw.clear();
                    // Ровно 20 мс (устройство может дать 44,1 кГц → 319/321).
                    pcm.resize(OPUS_FRAME, 0);
                    if let Ok(frame) = enc.encode_vec(&pcm, 400)
                        && tx.unbounded_send(frame).is_err()
                    {
                        return;
                    }
                }
            }
        })
        .expect("не удалось запустить поток микрофона");
    rx
}

/// Воспроизведение звонка: куски складываются в очередь подряд.
pub struct StreamPlayer {
    _sink: rodio::MixerDeviceSink,
    player: Player,
    /// Opus‑декодер.
    opus: std::sync::Mutex<opus::Decoder>,
}

impl StreamPlayer {
    pub fn new() -> Result<Self, String> {
        let sink = DeviceSinkBuilder::open_default_sink().map_err(|e| format!("Динамик: {e}"))?;
        let player = Player::connect_new(sink.mixer());
        let opus = opus::Decoder::new(voice::RATE, opus::Channels::Mono)
            .map_err(|e| format!("Opus: {e}"))?;
        Ok(Self {
            _sink: sink,
            player,
            opus: std::sync::Mutex::new(opus),
        })
    }

    fn play(&self, pcm: Vec<i16>) {
        let pcm: Vec<f32> = pcm.iter().map(|&s| s as f32 / 32768.0).collect();
        let buffer = SamplesBuffer::new(
            NonZeroU16::new(1).expect("1 ≠ 0"),
            NonZeroU32::new(voice::RATE).expect("RATE ≠ 0"),
            pcm,
        );
        self.player.append(buffer);
    }

    /// Кадр Opus от собеседника.
    pub fn push(&self, frame: &[u8]) {
        let Ok(mut dec) = self.opus.lock() else {
            return;
        };
        let mut out = vec![0i16; OPUS_FRAME * 2];
        if dec.decode(frame, &mut out, false).is_ok() {
            self.play(out);
        }
    }

    /// µ-law 16 кГц — старый формат (до Opus).
    pub fn push_ulaw(&self, ulaw: &[u8]) {
        let pcm: Vec<i16> = ulaw.iter().map(|&u| voice::ulaw_to_linear(u)).collect();
        self.play(pcm);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Opus: кадр 20 мс кодируется в десятки байт и декодируется в те же 320 отсчётов.
    #[test]
    fn opus_frame_roundtrip() {
        let mut enc = opus_encoder().unwrap();
        let pcm: Vec<i16> = (0..OPUS_FRAME)
            .map(|i| ((i as f32 * 0.1).sin() * 8000.0) as i16)
            .collect();
        let frame = enc.encode_vec(&pcm, 400).unwrap();
        assert!(
            frame.len() < 120 && !frame.is_empty(),
            "{} байт",
            frame.len()
        );
        let mut dec = opus::Decoder::new(voice::RATE, opus::Channels::Mono).unwrap();
        let mut out = vec![0i16; OPUS_FRAME * 2];
        let n = dec.decode(&frame, &mut out, false).unwrap();
        assert_eq!(n, OPUS_FRAME);
        assert!(out[..n].iter().any(|&s| s.abs() > 100), "не тишина");
    }
}
