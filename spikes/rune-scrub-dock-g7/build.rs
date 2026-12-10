// Debug rune builds overflow Windows' default 1 MB main-thread stack; give the bin 32 MB.
fn main() {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/STACK:33554432");
    }
}
