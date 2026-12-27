//! Graphite light theme for the native and browser fixtures.

use gpui::{App, Hsla, rgb};
use gpui_kit::component::{Theme, ThemeMode};

// Resolve the default Web skin once at startup.
fn graphite(name: &str) -> Hsla {
    let css = include_str!("../../web/styles/v3/tokens.css");
    let (_, block) = css
        .split_once(".product-app-frame[data-skin=\"graphite\"] {")
        .expect("Graphite light token block is present");
    let (light, _) = block
        .split_once('}')
        .expect("Graphite token block is closed");
    let value = light
        .lines()
        .find_map(|line| {
            let (key, value) = line.trim().split_once(": ")?;
            let (color, _) = value.split_once(';')?;
            (key == name).then_some(color.trim())
        })
        .expect("missing Graphite token");
    if let Some(hex) = value.strip_prefix('#') {
        return rgb(u32::from_str_radix(hex, 16).expect("expected Graphite hex color")).into();
    }
    let mut parts = value
        .strip_prefix("rgba(")
        .and_then(|color| color.strip_suffix(')'))
        .expect("expected Graphite rgba color")
        .split(',')
        .map(|part| part.trim().parse::<f32>().expect("numeric rgba channel"));
    let mut channel = || parts.next().expect("four rgba channels");
    gpui::Rgba {
        r: channel() / 255.,
        g: channel() / 255.,
        b: channel() / 255.,
        a: channel(),
    }
    .into()
}

pub fn install(cx: &mut App) {
    Theme::change(ThemeMode::Light, None, cx);
    Theme::update(cx, |theme| {
        theme.background = graphite("--cp-bg");
        theme.muted = graphite("--cp-surface-warm");
        theme.foreground = graphite("--cp-fg");
        theme.muted_foreground = graphite("--cp-muted");
        theme.primary = graphite("--cp-accent");
        theme.primary_foreground = graphite("--cp-accent-on");
        theme.primary_hover = graphite("--cp-accent-hover");
        theme.border = graphite("--cp-border");
        theme.ring = theme.primary;
        theme.accent = graphite("--cp-accent-soft");
        theme.accent_foreground = theme.foreground;
        theme.success = graphite("--cp-success");
        theme.warning = graphite("--cp-warning");
        theme.danger = graphite("--cp-danger");
        #[cfg(target_family = "wasm")]
        {
            theme.font_family = "Inter".into();
            theme.mono_font_family = "Fira Mono".into();
        }
    });
}
