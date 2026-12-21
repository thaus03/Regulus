fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=assets/icons/regulus.rc");
        println!("cargo:rerun-if-changed=assets/icons/regulus.ico");
        embed_resource::compile_for("assets/icons/regulus.rc", ["regulus"], embed_resource::NONE)
            .manifest_required()
            .expect("failed to embed the Regulus executable icon");
    }
}
