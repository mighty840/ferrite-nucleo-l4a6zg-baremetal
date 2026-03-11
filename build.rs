fn main() {
    let build_id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    println!("cargo:rustc-env=FERRITE_BUILD_ID={}", build_id);

    let out_dir = std::env::var("OUT_DIR").unwrap();
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let out = std::path::Path::new(&out_dir);
    let src = std::path::Path::new(&manifest_dir);
    std::fs::copy(src.join("memory.x"), out.join("memory.x"))
        .expect("Failed to copy memory.x");
    std::fs::copy(src.join("device.x"), out.join("device.x"))
        .expect("Failed to copy device.x");
    println!("cargo:rustc-link-search={}", out_dir);
    println!("cargo:rerun-if-changed=memory.x");
    println!("cargo:rerun-if-changed=device.x");
}
