//! Compiles the Slint UI and, on Windows, embeds the icon and version info in the .exe.
//!
//! Secrets the app needs at build time (an OAuth client, an API key) go in a
//! git-ignored file or env vars and are read here; see the skill's
//! references/recipes.md ("Build-time secrets").
fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon/icon.ico");
        res.set("ProductName", "Streambox");
        res.set("FileDescription", "Streambox");
        if let Err(e) = res.compile() {
            println!("cargo:warning=could not embed Windows icon: {e}");
        }
    }

    // Linux: look for bundled shared libraries in `lib/` next to the binary
    // (scripts/package.sh puts them there).
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-arg=-Wl,-rpath,$ORIGIN/lib");
    }

    // Widget style for LineEdit/Button/ListView scrollbars: match the site's
    // scheme ("fluent-dark" or "fluent-light"; also "cupertino-*", "material-*",
    // "cosmic-*" if they fit the site better). Keep in step with Theme in app.slint.
    let config = slint_build::CompilerConfiguration::new().with_style("fluent-dark".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("Slint build failed");
}
