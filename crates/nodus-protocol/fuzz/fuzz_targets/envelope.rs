//! Конверт, креденшел и Hello из произвольных байт: разбор и проверка подписи
//! без паник; лишняя длина и мусор отбраковываются.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nodus_protocol::nodus::protocol::v1::{DeviceCredential, DeviceRevocation, Envelope, Hello};
use nodus_protocol::{self as proto};
use prost::Message;

fuzz_target!(|data: &[u8]| {
    if data.len() > 4 * 1024 * 1024 {
        return;
    }
    let key = [0x07; 32];
    let _ = Envelope::decode(data).map(|e| proto::verify_envelope(&e, &key));
    let _ = DeviceCredential::decode(data).map(|c| proto::verify_credential(&c, &key));
    let _ = DeviceRevocation::decode(data).map(|r| proto::verify_revocation(&r, &key));
    let _ = Hello::decode(data).map(|h| proto::verify_hello(&h, &key));
});
