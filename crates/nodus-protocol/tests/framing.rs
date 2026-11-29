//! Кадрирование (baseline §5): круглый путь, разрез в каждом месте, отбраковка
//! до выделения памяти под тело.
use nodus_protocol::framing::{Decoder, FrameError, MAX_FRAME, encode};

fn framed(bodies: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for b in bodies {
        encode(b, &mut out).unwrap();
    }
    out
}

fn drain(d: &mut Decoder) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(f) = d.pop() {
        out.push(f);
    }
    out
}

#[test]
fn roundtrip_and_varint_widths() {
    // 1, 2, 3, 4 байта varint и предел кадра.
    for (len, prefix) in [
        (1, 1),
        (127, 1),
        (128, 2),
        (16_383, 2),
        (16_384, 3),
        (MAX_FRAME, 4),
    ] {
        let body = vec![7u8; len];
        let mut wire = Vec::new();
        encode(&body, &mut wire).unwrap();
        assert_eq!(wire.len(), len + prefix);
        let mut d = Decoder::new();
        d.feed(&wire).unwrap();
        assert_eq!(drain(&mut d), vec![body]);
        assert_eq!(d.pending(), 0);
    }
}

#[test]
fn split_in_every_place_and_several_frames() {
    let wire = framed(&[b"hello", b"x".repeat(300).as_slice()]);
    assert_eq!(encode(b"", &mut Vec::new()), Err(FrameError::ZeroLength));
    for cut in 0..=wire.len() {
        let mut d = Decoder::new();
        d.feed(&wire[..cut]).unwrap();
        d.feed(&wire[cut..]).unwrap();
        let frames = drain(&mut d);
        assert_eq!(
            frames,
            vec![b"hello".to_vec(), b"x".repeat(300)],
            "cut {cut}"
        );
    }
    // По одному байту.
    let mut d = Decoder::new();
    let mut got = Vec::new();
    for b in &wire {
        d.feed(std::slice::from_ref(b)).unwrap();
        got.extend(drain(&mut d));
    }
    assert_eq!(got.len(), 2);
    // Два кадра в одном куске, третий недошёл.
    let (a, b) = (framed(&[b"first"]), framed(&[b"second"]));
    let mut d = Decoder::new();
    d.feed(&[a, b[..b.len() - 1].to_vec()].concat()).unwrap();
    assert_eq!(drain(&mut d), vec![b"first".to_vec()]);
    d.feed(&b[b.len() - 1..]).unwrap();
    assert_eq!(drain(&mut d), vec![b"second".to_vec()]);
}

#[test]
fn rejects_before_allocating() {
    assert_eq!(
        encode(&vec![0u8; MAX_FRAME + 1], &mut Vec::new()),
        Err(FrameError::Oversized)
    );
    // Нулевая длина, шесть байт varint, переполнение в пятом, 4 ГиБ, кадр сверх лимита.
    for wire in [
        vec![0x00],
        vec![0x80, 0x80, 0x80, 0x80, 0x80, 0x01],
        vec![0x80, 0x80, 0x80, 0x80, 0x80],
        vec![0xFF, 0xFF, 0xFF, 0xFF, 0x0F],
        vec![0x81, 0x80, 0x80, 0x01], // 2 МиБ + 1
    ] {
        let mut d = Decoder::new();
        let err = d.feed(&wire).unwrap_err();
        assert!(
            matches!(
                err,
                FrameError::ZeroLength | FrameError::BadLength | FrameError::Oversized
            ),
            "{wire:02x?}: {err}"
        );
        assert_eq!(d.pending(), wire.len(), "тело не выделялось");
    }
}
