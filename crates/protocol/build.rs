// Compiles the protobuf schema with `protox` (a pure-Rust protobuf compiler),
// so contributors do not need `protoc` installed.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=proto");
    let descriptors = protox::compile(["proto/noosync.proto"], ["proto"])?;
    prost_build::Config::new().compile_fds(descriptors)?;
    Ok(())
}
