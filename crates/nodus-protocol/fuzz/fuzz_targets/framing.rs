//! Кадрирование из произвольных байт: без паник, буфер не растёт сверх одного
//! кадра, закодированное всегда декодируется обратно.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nodus_protocol::framing::{encode, Decoder, MAX_FRAME};

fuzz_target!(|data: &[u8]| {
    let mut d = Decoder::new();
    for chunk in data.chunks(64 * 1024) {
        if d.feed(chunk).is_err() {
            assert!(d.pending() <= MAX_FRAME + 5 + chunk.len());
            return;
        }
        while let Some(frame) = d.pop() {
            assert!(!frame.is_empty() && frame.len() <= MAX_FRAME);
        }
        assert!(d.pending() <= MAX_FRAME + 5, "буфер вырос до {}", d.pending());
    }
    let mut wire = Vec::new();
    if encode(data, &mut wire).is_ok() {
        let mut d = Decoder::new();
        for chunk in wire.chunks(3) {
            d.feed(chunk).unwrap();
        }
        assert_eq!(d.pop().as_deref(), Some(data));
        assert_eq!(d.pop(), None);
    }
});
