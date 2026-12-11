fn main() {
    slint_build::compile("ui/app.slint").expect("no se pudo compilar la interfaz Slint (ui/app.slint)");

    println!("cargo:rerun-if-changed=assets/icon.ico");
    embed_windows_icon();
}

/// Incrusta `assets/icon.ico` en el .exe (Explorador, barra de tareas).
/// Es solo estético: si falta el compilador de recursos se avisa y se continúa.
#[cfg(windows)]
fn embed_windows_icon() {
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/icon.ico");
    res.set("ProductName", "Universal Media Downloader");
    res.set("FileDescription", "Universal Media Downloader");
    if let Err(e) = res.compile() {
        println!("cargo:warning=no se pudo incrustar el icono del .exe: {e}");
    }
}

#[cfg(not(windows))]
fn embed_windows_icon() {}
