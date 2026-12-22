/// Generate the protocol version from the vendored crate, independently
/// of the AIngle workspace surrounding it.
pub fn build_ver() {
    let ver = env!("CARGO_PKG_VERSION");
    let out_dir = std::env::var_os("OUT_DIR").unwrap();
    let ver_file = std::path::Path::new(&out_dir).join("ver.rs");
    std::fs::write(
        ver_file,
        format!("/// Lair Version\npub const LAIR_VER: &str = \"{ver}\";\n",),
    )
    .unwrap();
}
