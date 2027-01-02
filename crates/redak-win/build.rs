fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        #[cfg(windows)]
        {
            let mut res = winresource::WindowsResource::new();
            res.set_icon("redak.ico")
                .set("ProductName", "Redak")
                .set("FileDescription", "Redak - PDF Redaction Tool")
                .set("CompanyName", "LAKHYA")
                .set("LegalCopyright", "Copyright (c) LAKHYA (AGPL-3.0-or-later)");
            res.compile().expect("failed to compile Windows resources");
        }
    }
}
