# ADR‑013. protobuf: prost + vendored protoc

**Статус:** принято. **Тема:** сериализация транспортных структур.

## Решение
prost 0.14 + prost‑build с **`protoc-bin-vendored`**: системного `protoc` на машине разработки нет, а `cmake` тоже нет — ставить их не требуется. Protobuf — только транспорт; подписи — по своим preimage (baseline §4), никогда по сырым байтам protobuf. Кадрирование — unsigned varint ≤ 5 байт, кадр ≤ 2 МиБ.

## Проверено (M1, `cargo test -p nodus-protocol`)
`build.rs` отдаёт `protoc_executable(protoc_bin_vendored::protoc_bin_path())` — без `set_var` (edition 2024 считает его `unsafe`). Схема — один файл `nodus.proto`. Fuzz: `crates/nodus-protocol/fuzz` — своя мини-рабочая область (`[workspace]` в её `Cargo.toml`), таргеты `framing` и `envelope`, 10 минут чисто.

## Альтернативы
Свой бинарный формат — потеряли бы межъязыковые fixtures (baseline §20: два независимых клиента на одних векторах).
