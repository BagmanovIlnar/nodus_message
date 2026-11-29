//! Кадрирование потоков (baseline §5, NWP §3): unsigned varint длины тела (1–5
//! байт) + тело, кадр ≤ 2 МиБ. Всё лишнее отбраковывается до выделения памяти под
//! тело: varint длиннее 5 байт, переполнение, нулевая длина, кадр сверх лимита.

pub const MAX_FRAME: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    #[error("varint длины длиннее 5 байт или с переполнением")]
    BadLength,
    #[error("нулевая длина кадра")]
    ZeroLength,
    #[error("кадр больше 2 МиБ")]
    Oversized,
}

/// `len` — от 1 до [`MAX_FRAME`].
pub fn encode(body: &[u8], out: &mut Vec<u8>) -> Result<(), FrameError> {
    if body.is_empty() {
        return Err(FrameError::ZeroLength);
    }
    if body.len() > MAX_FRAME {
        return Err(FrameError::Oversized);
    }
    let mut len = body.len() as u64;
    while len >= 0x80 {
        out.push((len as u8) | 0x80);
        len >>= 7;
    }
    out.push(len as u8);
    out.extend_from_slice(body);
    Ok(())
}

/// Декодер с буфером: байты приходят по частям ([`Decoder::feed`]), целые кадры
/// уходят по одному ([`Decoder::pop`]). В буфере лежит не больше одного кадра.
#[derive(Debug, Default)]
pub struct Decoder {
    buf: Vec<u8>,
}

impl Decoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Сколько байт ждёт в буфере.
    pub fn pending(&self) -> usize {
        self.buf.len()
    }

    /// Докладывает принятые байты. Ошибка — поток повреждён, его закрывают.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<(), FrameError> {
        self.buf.extend_from_slice(bytes);
        // Проверяем префиксы всех кадров, что уже целиком или частично в буфере.
        let mut pos = 0;
        while pos < self.buf.len() {
            let Some((len, used)) = peek(&self.buf[pos..])? else {
                break;
            };
            if len == 0 {
                return Err(FrameError::ZeroLength);
            }
            if len > MAX_FRAME {
                return Err(FrameError::Oversized);
            }
            pos += used + len;
        }
        Ok(())
    }

    /// Следующий целый кадр, если уже принят.
    pub fn pop(&mut self) -> Option<Vec<u8>> {
        let (len, used) = peek(&self.buf).ok()??;
        let total = used + len;
        if self.buf.len() < total {
            return None;
        }
        let body = self.buf[used..total].to_vec();
        self.buf.drain(..total);
        Some(body)
    }
}

/// Varint в начале `bytes`: `Ok(None)` — ещё не весь; пятый байт несёт только
/// младшие 4 бита (32-битная длина), так что продолжение на шестом — то же
/// переполнение.
fn peek(bytes: &[u8]) -> Result<Option<(usize, usize)>, FrameError> {
    let mut len: u64 = 0;
    for (i, &b) in bytes.iter().enumerate().take(5) {
        if i == 4 && b > 0x0F {
            return Err(FrameError::BadLength);
        }
        len |= ((b & 0x7F) as u64) << (7 * i);
        if b & 0x80 == 0 {
            return Ok(Some((len as usize, i + 1)));
        }
    }
    match bytes.len() {
        5 => Err(FrameError::BadLength),
        _ => Ok(None),
    }
}
