fn main() {
    let config = slint_build::CompilerConfiguration::new().with_edition((1, 19))
        .with_bundled_translations("../clip-lang/po")
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    println!("cargo:rerun-if-changed=../clip-lang/po");
    slint_build::compile_with_config("ui/finestra.slint", config).expect("the interface does not compile");
}
