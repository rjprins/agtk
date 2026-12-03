// The preview only uses part of the viewer API.
#[allow(dead_code)]
#[path = "../src/ui/code_viewer.rs"]
mod code_viewer;

use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use agtk::{changes, language_server};
use code_viewer::{CodeViewer, ViewerEvent};
use webkit6::prelude::*;

fn main() -> glib::ExitCode {
    let display = std::env::var("AGTK_TEST_DISPLAY")
        .expect("AGTK_TEST_DISPLAY must name the private Wayland socket before GTK starts");
    assert!(
        PathBuf::from(display).is_absolute(),
        "AGTK_TEST_DISPLAY must be an absolute path"
    );

    let app = adw::Application::builder()
        .application_id("nl.rutger.Agtk.ChangesViewerPreview")
        .build();
    app.connect_activate(|app| {
        let viewer = Rc::new(CodeViewer::new(|event| match &event {
            ViewerEvent::Ready { .. } => println!("Changes viewer is ready"),
            ViewerEvent::DiffRendered {
                line_changes,
                character_changes,
                ..
            } => println!(
                "Diff rendered with {line_changes} line changes and {character_changes} character changes"
            ),
            ViewerEvent::FileRendered { line_count, .. } => {
                println!("File rendered with {line_count} lines")
            }
            ViewerEvent::ImageRendered { width, height, .. } => {
                println!("Image rendered at {width} × {height}")
            }
            ViewerEvent::ViewState { .. } => {}
            ViewerEvent::OpenLink { href, .. } => println!("Link clicked: {href}"),
            ViewerEvent::LookUp { lookup, line, column, .. } => {
                println!("Lookup of {lookup:?} at {line}:{column}")
            }
            ViewerEvent::Jump { .. }
            | ViewerEvent::History { .. }
            | ViewerEvent::CommentFocus { .. } => {}
            ViewerEvent::Comment {
                session_id,
                comment,
                ..
            } => println!("Comment for {session_id}: {comment}"),
            ViewerEvent::Stopped { reloading } => {
                eprintln!("Viewer web process stopped, reloading: {reloading}")
            }
            ViewerEvent::Error { message, .. } => eprintln!("Viewer error: {message}"),
        }));
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("Changes viewer preview")
            .default_width(1100)
            .default_height(760)
            .content(&viewer.widget())
            .build();
        let theme = std::env::var("AGTK_DIFF_THEME").unwrap_or_else(|_| "light".to_owned());
        viewer.set_appearance(&theme, "Monospace", 13);
        if let Some(path) = std::env::var_os("AGTK_DIFF_IMAGE") {
            let path = PathBuf::from(path);
            let changes::FileDocumentResult::Image(document) = changes::read_file_document(&path, &path.to_string_lossy()).expect("image fixture should load") else {
                panic!("fixture must be an image");
            };
            viewer.show_file(&serde_json::json!({
                "requestId": "preview-request",
                "tabId": "preview-tab",
                "path": document.path,
                "dataUrl": document.data_url,
                "metadata": [glib::format_size(document.byte_size).to_string()],
            })).expect("image fixture should fit in the bridge limit");
        } else if std::env::var("AGTK_DIFF_MARKDOWN").as_deref() == Ok("diff") {
            viewer
                .show_diff(&serde_json::json!({
                    "requestId": "preview-request",
                    "tabId": "preview-tab",
                    "path": "docs/guide.md",
                    "originalLabel": "commit 0123456",
                    "modifiedLabel": "Working tree",
                    "presentation": "preview",
                    "original": markdown_original(),
                    "modified": MARKDOWN_FIXTURE,
                }))
                .expect("preview fixture should fit in the bridge limit");
        } else if std::env::var_os("AGTK_DIFF_MARKDOWN").is_some() {
            viewer
                .show_file(&serde_json::json!({
                    "requestId": "preview-request",
                    "tabId": "preview-tab",
                    "path": "docs/guide.md",
                    "label": "Working tree",
                    "presentation": "preview",
                    "text": MARKDOWN_FIXTURE,
                }))
                .expect("preview fixture should fit in the bridge limit");
        } else {
            viewer
                .show_diff(&serde_json::json!({
                    "requestId": "preview-request",
                    "tabId": "preview-tab",
                    "path": "src/lib.rs",
                    "originalLabel": "commit 0123456",
                    "modifiedLabel": "Working tree",
                    "language": "rust",
                    "original": "pub fn greet(name: &str) -> String {\n    format!(\"Hello, {name}!\")\n}\n",
                    "modified": "pub fn greet(name: &str) -> String {\n    let note = \"</script> `quoted` <img src=x>\";\n    format!(\"Hi, {name}! {note}\")\n}\n",
                }))
                .expect("preview fixture should fit in the bridge limit");
        }
        window.present();

        let viewer = viewer.clone();
        let app = app.clone();
        let capture_path = std::env::var_os("AGTK_DIFF_CAPTURE")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp/agtk-diff-viewer-preview.png"));
        glib::timeout_add_local_once(Duration::from_secs(5), move || {
            // The app never captures the viewer, so the preview snapshots the WebView itself.
            let web_view = viewer
                .widget()
                .downcast::<webkit6::WebView>()
                .expect("the viewer widget is a WebView");
            web_view.snapshot(
                webkit6::SnapshotRegion::Visible,
                webkit6::SnapshotOptions::NONE,
                None::<&gio::Cancellable>,
                move |result| {
                    let result = result
                        .map_err(|error| error.to_string())
                        .and_then(|texture| {
                            texture
                                .save_to_png(&capture_path)
                                .map_err(|error| error.to_string())
                        });
                    match result {
                        Ok(()) => println!("Captured viewer to {}", capture_path.display()),
                        Err(error) => eprintln!("Could not capture viewer: {error}"),
                    }
                    app.quit();
                },
            );
        });
    });
    app.run()
}

/// An older version of the Markdown fixture: the diff from it edits, adds and removes blocks.
fn markdown_original() -> String {
    MARKDOWN_FIXTURE
        .replace("## Usage\n\n", "")
        .replace("- [ ] Configure `agtk`", "- [ ] Configure `agtk` by hand")
        .replace("| `Ctrl+C` | Copy |\n", "")
        .replace(
            "> A quoted note.\n",
            "> A quoted note.\n\nA paragraph that the change removes.\n",
        )
}

const MARKDOWN_FIXTURE: &str = r#"# Guide

Read the [setup notes](setup.md#L3), jump to [Usage](#usage) or visit https://example.com.

<p align="center"><b>Raw HTML</b> <img src=x onerror="alert(1)"><script>alert(1)</script></p>

## Usage

- [x] Install
- [ ] Configure `agtk`
  - nested item

| Key | Action |
| --- | --- |
| `Ctrl+F` | Find |
| `Ctrl+C` | Copy |

> A quoted note.

```rust
fn main() {
    println!("hello {}", 42);
}
```

![Screenshot](screenshot.png)
"#;
