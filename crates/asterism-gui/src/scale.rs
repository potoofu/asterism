//! Making everything larger or smaller, without a restart.
//!
//! GTK has no setting for this. What it has is one for the size of text, which
//! covers fonts in points and percent. All other sizes are pixels in style
//! sheets, so those of libadwaita are read, scaled, and put on top of the
//! originals. Sizes set in code go through `scaled`.

use adw::{gio, gtk};
use std::cell::Cell;

/// The style sheet of libadwaita, under its name in older and newer versions.
const THEMES: [&str; 2] = [
    "/org/gnome/Adwaita/styles/base.css",
    "/org/gnome/Adwaita/styles/gtk.css",
];

thread_local! {
    /// The widgets that ask for this are all made on the main thread.
    static SCALE: Cell<f64> = const { Cell::new(1.0) };
}

/// A size in pixels at the current scale. Negative ones mean "any" in GTK.
pub fn scaled(size: i32) -> i32 {
    match size > 0 {
        true => (f64::from(size) * SCALE.get()).round() as i32,
        false => size,
    }
}

/// Use this scale from now on, and return the style sheet for it.
pub fn set(settings: &gtk::Settings, scale: f64) -> String {
    SCALE.set(scale);
    // Back to the size of the desktop, which may not be the usual one either.
    settings.reset_property("gtk-xft-dpi");
    if scale == 1.0 {
        return String::new();
    }
    let dpi = match settings.gtk_xft_dpi() {
        dpi if dpi > 0 => dpi,
        _ => 96 * 1024,
    };
    settings.set_gtk_xft_dpi((f64::from(dpi) * scale).round() as i32);

    // For icons that no rule gives a size.
    let icons = "window, popover, tooltip { -gtk-icon-size: 16px; }\n";
    let theme = THEMES.iter().find_map(|path| {
        let data = gio::resources_lookup_data(path, gio::ResourceLookupFlags::NONE).ok()?;
        Some(sizes(&String::from_utf8_lossy(&data)))
    });
    scale_pixels(&(icons.to_string() + &theme.unwrap_or_default()), scale)
}

/// Multiply everything in `px`. Whole pixels keep edges sharp, and nothing
/// vanishes.
pub fn scale_pixels(css: &str, scale: f64) -> String {
    if scale == 1.0 {
        return css.into();
    }
    let mut result = String::with_capacity(css.len());
    let mut parts = css.split("px").peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            result += part;
            break;
        }
        let text = part.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
        result += text;
        match part[text.len()..].parse::<f64>() {
            Ok(size) if size > 0.0 => {
                result += &(size * scale).round().max(1.0).to_string();
            }
            _ => result += &part[text.len()..],
        }
        result += "px";
    }
    result
}

/// Only the rules about sizes. Colors have to stay with the original, which
/// also knows about dark mode and high contrast.
fn sizes(css: &str) -> String {
    let css = without_comments(css);
    let mut result = String::new();
    let mut rest = css.as_str();
    while let Some(at) = rest.find(['{', ';']) {
        let selector = rest[..at].trim();
        if rest[at..].starts_with(';') {
            // Like `@define-color name value;`.
            rest = &rest[at + 1..];
            continue;
        }
        let (body, after) = block(&rest[at + 1..]);
        rest = after;
        // `@media` and `@keyframes` have no sizes that matter.
        if selector.starts_with('@') {
            continue;
        }
        // Also those without pixels, like `padding: 0`: our rules win over all
        // of the original ones, however specific those are.
        let kept: Vec<_> = body.split(';').filter_map(size).collect();
        if !kept.is_empty() {
            result += &format!("{selector} {{{};}}\n", kept.join(";"));
        }
    }
    result
}

/// What a declaration says about sizes, if anything.
fn size(declaration: &str) -> Option<String> {
    let (name, value) = declaration.split_once(':')?;
    let (name, value) = (name.trim(), value.trim());
    let is_border = name.starts_with("border");
    let is_size = matches!(
        name,
        "min-width" | "min-height" | "font-size" | "-gtk-icon-size" | "border-spacing"
    ) || name.starts_with("padding")
        || name.starts_with("margin")
        || is_border && (name.ends_with("-radius") || name.ends_with("-width"));
    if is_size {
        return Some(format!("{name}: {value}"));
    }
    // Scrollbars have margins that make up for their borders, so these have to
    // match. The color of a border stays out of this.
    let sides = ["", "-top", "-right", "-bottom", "-left"];
    if !is_border || !sides.contains(&&name["border".len()..]) {
        return None;
    }
    let width = value
        .split_whitespace()
        .find(|part| part.starts_with(|c: char| c.is_ascii_digit()))?;
    Some(format!("{name}-width: {width}"))
}

/// Split after the `}` that belongs to a `{` just before `css`.
fn block(css: &str) -> (&str, &str) {
    let mut depth = 1;
    for (at, c) in css.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return (&css[..at], &css[at + 1..]);
        }
    }
    (css, "")
}

fn without_comments(css: &str) -> String {
    let mut parts = css.split("/*");
    let mut result = parts.next().unwrap_or_default().to_string();
    for part in parts {
        result += part.split_once("*/").map_or("", |(_, after)| after);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixels_are_scaled() {
        let scale = |css| scale_pixels(css, 1.5);
        assert_eq!(
            scale("a { padding: 0px 4px -3px; }"),
            "a { padding: 0px 6px -5px; }"
        );
        assert_eq!(scale("font-size: 10.5px"), "font-size: 16px");
        // Not pixels.
        assert_eq!(
            scale("margin: 2em 3pt; opacity: 0.5"),
            "margin: 2em 3pt; opacity: 0.5"
        );
        assert_eq!(scale_pixels("min-width: 1px", 0.4), "min-width: 1px");
    }

    #[test]
    fn only_sizes_are_taken_from_the_theme() {
        let css = "/* a { padding: 1px; } */ @define-color x #fff;\n\
                   @media (x) { b { padding: 9px; } }\n\
                   button { color: red; padding: 5px 10px; min-height: 24px }\n\
                   c { color: blue; }\n\
                   d > e { padding: 0; border-top-left-radius: 3px; border-color: red; }\n\
                   f { margin: -8px; border: 8px solid red; border-image: none; }";
        assert_eq!(
            sizes(css),
            "button {padding: 5px 10px;min-height: 24px;}\n\
             d > e {padding: 0;border-top-left-radius: 3px;}\n\
             f {margin: -8px;border-width: 8px;}\n"
        );
    }
}
