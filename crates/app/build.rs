fn main() {
    #[cfg(windows)]
    {
        let icon = "../../assets/app/rens.ico";
        println!("cargo:rerun-if-changed={icon}");
        tauri_winres::WindowsResource::new()
            .set_icon(icon)
            .compile()
            .expect("embed the Rens application icon");
    }
}
