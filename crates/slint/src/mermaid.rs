//! Pure-Rust, browserless Mermaid diagram renderer producing static SVGs for Slint's `resvg`
//! image loader, with strict size bounds and SVG safety checks.

use mermaid_rs_renderer::{LayoutConfig, Theme, compute_layout, parse_mermaid, render_svg};

/// Maximum Mermaid source length accepted for rendering.
const MAX_INPUT_BYTES: usize = 32 * 1024;
/// Maximum generated SVG byte size passed to Slint's `resvg` loader.
const MAX_SVG_BYTES: usize = 512 * 1024;

/// Theme colours passed from the active Slint palette so Mermaid diagrams blend into dark and
/// light themes seamlessly.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DiagramPalette {
    pub dark: bool,
    pub surface: [u8; 3],
    pub card: [u8; 3],
    pub text: [u8; 3],
    pub muted: [u8; 3],
    pub accent: [u8; 3],
    pub border: [u8; 3],
}

impl DiagramPalette {
    pub(crate) fn from_slint(
        dark: bool,
        surface: slint::Color,
        card: slint::Color,
        text: slint::Color,
        muted: slint::Color,
        accent: slint::Color,
        border: slint::Color,
    ) -> Self {
        let rgb = |color: slint::Color| [color.red(), color.green(), color.blue()];
        Self {
            dark,
            surface: rgb(surface),
            card: rgb(card),
            text: rgb(text),
            muted: rgb(muted),
            accent: rgb(accent),
            border: rgb(border),
        }
    }
}

fn hex([r, g, b]: [u8; 3]) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// Renders Mermaid `source` to a safe, bounded static SVG string styled with `palette`.
pub(crate) fn render_svg_safe(source: &str, palette: DiagramPalette) -> Option<String> {
    let trimmed = source.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_INPUT_BYTES {
        return None;
    }
    let parsed = parse_mermaid(trimmed).ok()?;
    let mut theme = Theme::modern();
    theme.background = hex(palette.surface);
    theme.primary_color = hex(palette.card);
    theme.secondary_color = hex(palette.surface);
    theme.tertiary_color = hex(palette.card);
    theme.primary_text_color = hex(palette.text);
    theme.text_color = hex(palette.text);
    theme.primary_border_color = hex(palette.accent);
    theme.line_color = hex(palette.muted);
    theme.edge_label_background = hex(palette.surface);
    theme.cluster_background = hex(palette.card);
    theme.cluster_border = hex(palette.border);
    let config = LayoutConfig::default();
    let layout = compute_layout(&parsed.graph, &theme, &config);
    let svg = render_svg(&layout, &theme, &config);
    if svg.is_empty() || svg.len() > MAX_SVG_BYTES || !is_safe_static_svg(&svg) {
        return None;
    }
    Some(svg)
}

/// Renders Mermaid `source` directly to a Slint vector image via `resvg`, returning `None` if
/// parsing fails or safety bounds are exceeded (callers fall back to the raw code block).
pub(crate) fn render_image(source: &str, palette: DiagramPalette) -> Option<slint::Image> {
    let svg = render_svg_safe(source, palette)?;
    slint::Image::load_from_svg_data(svg.as_bytes()).ok()
}

/// Defense-in-depth static SVG check: rejects scripts, foreignObject HTML, event handlers, and
/// external `href` targets even though `resvg` ignores them.
fn is_safe_static_svg(svg: &str) -> bool {
    const FORBIDDEN: [&str; 9] = [
        "<script",
        "<foreignobject",
        "javascript:",
        "onload=",
        "onerror=",
        "onclick=",
        "href=\"http",
        "href='http",
        "href=\"file:",
    ];
    let lower = svg.to_ascii_lowercase();
    !FORBIDDEN.iter().any(|needle| lower.contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_palette() -> DiagramPalette {
        DiagramPalette {
            dark: true,
            surface: [0x28, 0x28, 0x28],
            card: [0x32, 0x30, 0x2f],
            text: [0xeb, 0xdb, 0xb2],
            muted: [0xa8, 0x99, 0x84],
            accent: [0xfe, 0x80, 0x19],
            border: [0x50, 0x49, 0x45],
        }
    }

    #[test]
    fn flowchart_renders_to_safe_static_svg() {
        let diagram = "flowchart TD\n    Req[Incoming Request] --> Refill[Refill tokens<br/>clamped to burst = 40]\n    Clock[Monotonic Instant] -.->|+requests_per_sec * elapsed| Refill\n    Refill --> Check{tokens >= 1.0 ?}\n    Check -->|Yes| Allow[tokens -= 1.0<br/>Allow request]\n    Check -->|No| Deny[429 Too Many Requests]";
        let svg = render_svg_safe(diagram, test_palette()).expect("flowchart renders");
        assert!(svg.contains("<svg"));
        assert!(svg.contains("Incoming Request"));
        assert!(is_safe_static_svg(&svg));
        let image = slint::Image::load_from_svg_data(svg.as_bytes()).expect("slint loads svg");
        let size = image.size();
        assert!(size.width > 0 && size.height > 0);
    }

    #[test]
    fn oversized_input_is_rejected() {
        let huge = "A --> B\n".repeat(MAX_INPUT_BYTES);
        assert!(render_svg_safe(&huge, test_palette()).is_none());
    }

    #[test]
    fn unsafe_svg_markup_is_rejected() {
        assert!(!is_safe_static_svg("<svg><script>alert(1)</script></svg>"));
        assert!(!is_safe_static_svg("<svg><foreignObject/></svg>"));
        assert!(!is_safe_static_svg(
            "<svg><image href=\"https://evil.example/x.png\"/></svg>"
        ));
    }
}
