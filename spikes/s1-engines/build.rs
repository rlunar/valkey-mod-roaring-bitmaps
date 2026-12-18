// Keep linker-generated section bounds (`__start_*` / `__stop_*`, from the
// `linkme` registries in valkey-module) out of the dynamic symbol table.
// lld, Rust's default linker on x86_64 linux, exports them otherwise (gate G4).
fn main() {
    println!("cargo:rustc-cdylib-link-arg=-Wl,-z,start-stop-visibility=hidden");
}
