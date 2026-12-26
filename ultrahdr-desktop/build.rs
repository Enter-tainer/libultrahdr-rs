fn main() {
    println!("cargo:rerun-if-changed=assets/app.ico");
    #[cfg(target_os = "windows")]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/app.ico");
        res.set("ProductName", "UltraHDR 暗房");
        res.set("FileDescription", "UltraHDR 暗房 — 原生 HDR 批量工作台");
        if let Err(err) = res.compile() {
            panic!("failed to embed Windows icon resource: {err}");
        }
    }
}
