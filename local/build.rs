// Only the compatibility package can enable the 0.1 callback ABI.
// A dependency enabling all of ygc's features must never turn it on.
fn main() {
    println!("cargo:rustc-check-cfg=cfg(ygc_legacy)");
    println!("cargo:rustc-cfg=ygc_legacy");
}
