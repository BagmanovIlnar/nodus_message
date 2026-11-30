//! Запись и воспроизведение голосовых сообщений (M7) через rodio/cpal.
//! Кодек и контейнер — [`nodus_core::voice`]: записываем моно 16 кГц, играем
//! как есть (rodio сам подгоняет под устройство).
//! ponytail: без уровня громкости и волны — индикатор записи только таймер.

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
