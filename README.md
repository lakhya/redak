# Redak (v2.0.0)

Offline, open-source PDF redaction desktop app built with **Rust**, **GTK4**, **libadwaita**, and **MuPDF**.  
Published by **LAKHYA** • Licensed under **AGPL-3.0-or-later**.

## Features
- True destructive content-stream redaction with editable move/resize boxes and custom fill colors
- Continuous scrollable multi-page viewer with editable page number (`X / Y`), editable zoom `%`, and `Ctrl + Mouse Wheel` zoom
- Manual text search (with Prev/Next & **Redact Matches**) and Auto-Find PII presets (email, phone, credit card, IPv4, dates)
- Visual drag-to-crop (move/resize handles, live cropped preview), page rotate, and **Delete Page** with **Undo / Redo**
- Set & Remove **AES-256** PDF password protection (persistent password prompt on open)
- Built-in **Leak Audit** verifying exported PDF bytes (including metadata, XMP, annotations, and encryption status)
- Full-area drag & drop on the home screen and light/dark theme support
- Strictly offline: zero network access requested

## Build & Test (Ubuntu)

Install system dependencies:
```bash
sudo apt install -y libgtk-4-dev libadwaita-1-dev
```

Run core tests:
```bash
cargo test -p redak-core
```

Build release binary:
```bash
cargo build --release
./target/release/redak-gtk
```

## License

This project uses MuPDF and is licensed under the **GNU Affero General Public License v3.0 or later** (`AGPL-3.0-or-later`). See [LICENSE](LICENSE).
