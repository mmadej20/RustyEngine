fn main() {
    #[cfg(windows)]
    {
        let mut res = winres::WindowsResource::new();
        let icon_path = std::path::Path::new("../../assets/app-icon.ico");
        if icon_path.exists() {
            res.set_icon(icon_path.to_str().unwrap_or_default());
        }
        res.set("ProductName", "RustyEngine");
        res.set("FileDescription", "RustyEngine — Hardware Telemetry, Peripheral Battery & DPI Monitor, and SteelSeries OLED Controller");
        res.set("LegalCopyright", "Copyright (c) mmadej20 — MIT License");
        let _ = res.compile();
    }
}
