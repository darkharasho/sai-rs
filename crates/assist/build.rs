//! Embed the app icon and version info into the Windows executable.

fn main() {
    println!("cargo:rerun-if-changed=../../assets/icons/sai-rs.ico");
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/icons/sai-rs.ico")
            .set("ProductName", "sai-assist")
            .set("FileDescription", "sai-assist")
            .set("CompanyName", "darkharasho");
        if let Err(e) = res.compile() {
            println!("cargo:warning=could not embed Windows resources: {e}");
        }
    }
}
