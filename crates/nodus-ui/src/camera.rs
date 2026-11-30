//! Камера для видео в звонках (M8, ADR‑031). macOS — AVFoundation через objc2:
//! кадры 320×240 BGRA → RGB → JPEG (≈6 КиБ, до 10 кадров/с) уходят собеседнику
//! по каналу чата (`Command::CallVideo`). Другие платформы — честное
//! «видео недоступно». ponytail: без выбора камеры, без своего превью (в окне
//! показываем то, что приходит), без аппаратного кодирования — JPEG хватит на
//! 320×240; Linux (V4L2) и Windows (Media Foundation) — когда появится машина
//! для проверки. Сессия живёт в главном потоке (objc2 считает её MainThreadOnly):
//! `startRunning` на секунду подмораживает окно при включении камеры.

use std::sync::mpsc::Receiver;

/// Идущая съёмка: кадры JPEG — из приёмника, что вернул `start`; камера
/// (и съёмка) живёт, пока жив объект, — заканчивается вместе с звонком.
pub struct Camera {
    /// Остановить сессию и отпустить объекты (главный поток).
    stop: Option<Box<dyn FnOnce()>>,
}

impl Camera {
    /// `(камера, приёмник кадров)`; приёмник кончается, когда камера упала.
    pub fn start() -> Result<(Self, Receiver<Vec<u8>>), String> {
        let (frames, stop) = platform::start()?;
        Ok((Self { stop: Some(stop) }, frames))
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            stop();
        }
    }
}

/// Как часто снимаем (кадров в секунду).
pub const FPS: u32 = 10;

type Started = (Receiver<Vec<u8>>, Box<dyn FnOnce()>);

#[cfg(not(target_os = "macos"))]
mod platform {
    use super::Started;

    pub fn start() -> Result<Started, String> {
        Err("видео на этой платформе пока недоступно (только macOS)".into())
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::{FPS, Started};
    use dispatch2::DispatchQueue;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
    use objc2::{AnyThread, DefinedClass, define_class, msg_send};
    use objc2_av_foundation::{
        AVCaptureConnection, AVCaptureDevice, AVCaptureDeviceInput, AVCaptureOutput,
        AVCaptureSession, AVCaptureSessionPreset320x240, AVCaptureVideoDataOutput,
        AVCaptureVideoDataOutputSampleBufferDelegate, AVMediaTypeVideo,
    };
    use objc2_core_media::CMSampleBuffer;
    use objc2_core_video::{
        CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
        CVPixelBufferGetHeight, CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress,
        CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress, kCVPixelBufferPixelFormatTypeKey,
        kCVPixelFormatType_32BGRA,
    };
    use objc2_foundation::{NSDictionary, NSNumber, NSString};
    use std::sync::Mutex;
    use std::sync::mpsc::{Sender, channel};
    use std::time::{Duration, Instant};

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = AnyThread]
        #[ivars = FrameDelegateIvars]
        struct FrameDelegate;

        unsafe impl NSObjectProtocol for FrameDelegate {}

        unsafe impl AVCaptureVideoDataOutputSampleBufferDelegate for FrameDelegate {
            #[unsafe(method(captureOutput:didOutputSampleBuffer:fromConnection:))]
            fn frame(
                &self,
                _output: &AVCaptureOutput,
                sample: &CMSampleBuffer,
                _connection: &AVCaptureConnection,
            ) {
                let ivars = self.ivars();
                // Не чаще FPS: остальное пропускаем.
                let mut last = ivars.last.lock().unwrap_or_else(|e| e.into_inner());
                if last.is_some_and(|t| t.elapsed() < Duration::from_millis(1000 / FPS as u64)) {
                    return;
                }
                *last = Some(Instant::now());
                drop(last);
                let Some(buffer) = (unsafe { sample.image_buffer() }) else {
                    return;
                };
                if let Some(jpeg) = jpeg_from(&buffer) {
                    let _ = ivars.tx.send(jpeg);
                }
            }
        }
    );

    struct FrameDelegateIvars {
        tx: Sender<Vec<u8>>,
        last: Mutex<Option<Instant>>,
    }

    impl FrameDelegate {
        fn new(tx: Sender<Vec<u8>>) -> Retained<Self> {
            let this = Self::alloc().set_ivars(FrameDelegateIvars {
                tx,
                last: Mutex::new(None),
            });
            // SAFETY: вызываем `init` у только что размещённого потомка NSObject.
            unsafe { msg_send![super(this), init] }
        }
    }

    /// BGRA‑кадр → RGB → JPEG.
    fn jpeg_from(pb: &CVPixelBuffer) -> Option<Vec<u8>> {
        unsafe {
            if CVPixelBufferLockBaseAddress(pb, CVPixelBufferLockFlags(0)) != 0 {
                return None;
            }
            let (w, h, stride) = (
                CVPixelBufferGetWidth(pb),
                CVPixelBufferGetHeight(pb),
                CVPixelBufferGetBytesPerRow(pb),
            );
            let base = CVPixelBufferGetBaseAddress(pb) as *const u8;
            let mut rgb = Vec::with_capacity(w * h * 3);
            for y in 0..h {
                let row = base.add(y * stride);
                for x in 0..w {
                    let px = row.add(x * 4);
                    rgb.push(*px.add(2));
                    rgb.push(*px.add(1));
                    rgb.push(*px);
                }
            }
            CVPixelBufferUnlockBaseAddress(pb, CVPixelBufferLockFlags(0));
            let mut out = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 60)
                .encode(&rgb, w as u32, h as u32, image::ExtendedColorType::Rgb8)
                .ok()?;
            Some(out)
        }
    }

    pub fn start() -> Result<Started, String> {
        let device = unsafe {
            AVCaptureDevice::defaultDeviceWithMediaType(
                AVMediaTypeVideo.ok_or("камера не найдена")?,
            )
        }
        .ok_or("камера не найдена")?;
        let input = unsafe { AVCaptureDeviceInput::deviceInputWithDevice_error(&device) }
            .map_err(|e| format!("камера не открылась: {e}"))?;
        let session = unsafe { AVCaptureSession::new() };
        unsafe {
            session.setSessionPreset(AVCaptureSessionPreset320x240);
            session.addInput(&input);
        }
        let output = unsafe { AVCaptureVideoDataOutput::new() };
        let format = NSNumber::new_u32(kCVPixelFormatType_32BGRA);
        let key_name = unsafe { kCVPixelBufferPixelFormatTypeKey }.to_string();
        let key = NSString::from_str(&key_name);
        let settings = NSDictionary::from_slices(&[&*key], &[&*format as &AnyObject]);
        unsafe {
            output.setVideoSettings(Some(&settings));
            output.setAlwaysDiscardsLateVideoFrames(true);
            session.addOutput(&output);
        }
        let (tx, frames) = channel::<Vec<u8>>();
        let delegate = FrameDelegate::new(tx);
        let queue = DispatchQueue::new("nodus.camera", None);
        unsafe {
            output.setSampleBufferDelegate_queue(
                Some(ProtocolObject::from_ref(&*delegate)),
                Some(&queue),
            );
        }
        // Сессия — в главном потоке: старт сейчас (короткая пауза окна), стоп —
        // вместе с камерой; выход и делегат живут до остановки.
        unsafe { session.startRunning() };
        let stop: Box<dyn FnOnce()> = Box::new(move || {
            unsafe { session.stopRunning() };
            drop(output);
            drop(delegate);
            drop(queue);
        });
        Ok((frames, stop))
    }
}

#[cfg(test)]
mod tests {
    use super::Camera;

    /// Без камеры (CI) — ошибка, с камерой (ноутбук) — остановка без зависания;
    /// в обоих случаях не паникуем. Только с `NODUS_TEST_CAMERA=1`: macOS спросит
    /// разрешение на камеру и тест повиснет на диалоге.
    #[test]
    fn camera_reports_availability() {
        if std::env::var_os("NODUS_TEST_CAMERA").is_none() {
            return;
        }
        if let Ok((c, _frames)) = Camera::start() {
            drop(c);
        }
    }
}
