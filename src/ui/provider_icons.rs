use std::path::Path;

use gtk::prelude::*;

use crate::providers::AgentProvider;
use crate::session::SessionKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProviderIcon {
    Zsh,
    Claude,
    Codex,
    Gemini,
    Antigravity,
    Grok,
    Custom,
}

impl ProviderIcon {
    const fn svg(self) -> &'static [u8] {
        match self {
            Self::Zsh => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/data/provider-zsh.svg"
            )),
            Self::Claude => {
                include_bytes!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/data/provider-claude.svg"
                ))
            }
            Self::Codex => {
                include_bytes!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/data/provider-codex.svg"
                ))
            }
            Self::Gemini => {
                include_bytes!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/data/provider-gemini.svg"
                ))
            }
            Self::Antigravity => {
                include_bytes!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/data/provider-antigravity.svg"
                ))
            }
            Self::Grok => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/data/provider-grok.svg"
            )),
            Self::Custom => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/data/provider-custom.svg"
            )),
        }
    }

    const fn tooltip(self) -> &'static str {
        match self {
            Self::Zsh => "zsh shell",
            Self::Claude => "Claude",
            Self::Codex => "Codex",
            Self::Gemini => "Gemini",
            Self::Antigravity => "Antigravity CLI",
            Self::Grok => "Grok",
            Self::Custom => "Custom terminal",
        }
    }

    fn for_session(kind: SessionKind, program: &Path) -> Self {
        match kind {
            SessionKind::Shell => Self::Zsh,
            SessionKind::Codex => Self::Codex,
            SessionKind::Claude => Self::Claude,
            SessionKind::Gemini => Self::Gemini,
            SessionKind::Antigravity => Self::Antigravity,
            SessionKind::Custom => match program.file_stem().and_then(|name| name.to_str()) {
                Some(name) if name.eq_ignore_ascii_case("grok") => Self::Grok,
                _ => Self::Custom,
            },
        }
    }
}

pub(super) fn session_icon(kind: SessionKind, program: &Path) -> gtk::Image {
    image(ProviderIcon::for_session(kind, program))
}

pub(super) fn agent_icon(provider: AgentProvider) -> gtk::Image {
    image(match provider {
        AgentProvider::Codex => ProviderIcon::Codex,
        AgentProvider::Claude => ProviderIcon::Claude,
    })
}

pub(super) fn brand_icon() -> gtk::Image {
    let bytes = glib::Bytes::from_static(include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/galaxy.png"
    )));
    let texture = gtk::gdk::Texture::from_bytes(&bytes).expect("embedded brand icon is valid");
    let image = gtk::Image::from_paintable(Some(&texture));
    image.set_pixel_size(22);
    image.set_valign(gtk::Align::Center);
    image.set_tooltip_text(Some("agtk"));
    image
}

/// The merge sign on the button of a merged PR, in the button's text color.
pub(super) fn pr_merged_mark() -> gtk::DrawingArea {
    // The sign is as wide as it is high; the rest is the gap to the letters.
    let mark = gtk::DrawingArea::builder()
        .content_width(12)
        .content_height(10)
        .build();
    mark.set_draw_func(|mark, cr, _, height| {
        let color = mark.color();
        cr.set_source_rgba(
            color.red().into(),
            color.green().into(),
            color.blue().into(),
            color.alpha().into(),
        );
        // Drawn on a grid of 16: a branch from the top left that joins at the right.
        let scale = f64::from(height) / 16.0;
        cr.scale(scale, scale);
        cr.set_line_width(1.8);
        cr.set_line_cap(gtk::cairo::LineCap::Round);
        for (x, y) in [(4.0, 3.2), (4.0, 12.8), (12.0, 9.2)] {
            cr.new_sub_path();
            cr.arc(x, y, 1.9, 0.0, std::f64::consts::TAU);
        }
        cr.move_to(4.0, 5.1);
        cr.line_to(4.0, 10.9);
        cr.move_to(4.0, 5.4);
        cr.curve_to(4.6, 8.0, 6.9, 9.2, 10.1, 9.2);
        let _ = cr.stroke();
    });
    mark
}

fn image(icon: ProviderIcon) -> gtk::Image {
    let bytes = glib::Bytes::from_static(icon.svg());
    let texture = gtk::gdk::Texture::from_bytes(&bytes).expect("embedded provider icon is valid");
    let image = gtk::Image::from_paintable(Some(&texture));
    // No pixel size: the stylesheet sizes these so they follow the UI text size.
    image.add_css_class("provider-icon");
    image.set_tooltip_text(Some(icon.tooltip()));
    image
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn antigravity_sessions_use_the_antigravity_provider_icon() {
        let icon = ProviderIcon::for_session(SessionKind::Antigravity, Path::new("agy"));
        assert_eq!(icon, ProviderIcon::Antigravity);
        assert_eq!(icon.tooltip(), "Antigravity CLI");
    }

    #[test]
    fn embedded_provider_svgs_decode_as_textures() {
        for icon in [
            ProviderIcon::Zsh,
            ProviderIcon::Claude,
            ProviderIcon::Codex,
            ProviderIcon::Gemini,
            ProviderIcon::Antigravity,
            ProviderIcon::Grok,
            ProviderIcon::Custom,
        ] {
            let bytes = glib::Bytes::from_static(icon.svg());
            let texture = gtk::gdk::Texture::from_bytes(&bytes)
                .unwrap_or_else(|err| panic!("failed to decode {:?}: {err}", icon.tooltip()));
            assert!(texture.width() > 0);
            assert!(texture.height() > 0);
        }
    }
}
