fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=proto/chunk_meta.proto");

    let protoc_path = protoc_bin_vendored::protoc_bin_path()?;
    // SAFETY: build.rs runs single-threaded before invoking prost_build.
    unsafe {
        std::env::set_var("PROTOC", protoc_path);
    }

    prost_build::compile_protos(&["proto/chunk_meta.proto"], &["proto/"])?;
    Ok(())
}
