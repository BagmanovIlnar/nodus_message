//! protoc берём из `protoc-bin-vendored` (ADR-013): системный не нужен.
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let proto = PathBuf::from_iter(["proto", "nodus", "protocol", "v1", "nodus.proto"]);
    println!("cargo:rerun-if-changed={}", proto.display());
    prost_build::Config::new()
        .protoc_executable(protoc_bin_vendored::protoc_bin_path()?)
        .compile_protos(&[proto], &["proto"])?;
    Ok(())
}
