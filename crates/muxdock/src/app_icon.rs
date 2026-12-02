//! MuxDock application icon, rasterized from the selected A2 SVG mark.

use iced::window;

const SOURCE: &[u8] = include_bytes!("../../../assets/app-icon.svg");
const WINDOW_ICON_SIZE: u16 = 256;

/// Loads the application icon for an iced window.
///
/// Invalid artwork must not prevent muxdock from starting, so failures degrade
/// to the platform default icon.
pub fn load() -> Option<window::Icon> {
    let rgba = rasterize(WINDOW_ICON_SIZE)?;
    let size = u32::from(WINDOW_ICON_SIZE);
    window::icon::from_rgba(rgba, size, size).ok()
}

/// Install the same artwork as the process-level platform icon. This is
/// distinct from the per-window icon on macOS, where the Dock owns its tile.
pub fn install_platform_icon() -> bool {
    let Some(png) = rasterize_png(WINDOW_ICON_SIZE) else {
        return false;
    };
    muxdock_platform::application_icon::install_png(&png)
}

fn source_bytes() -> &'static [u8] {
    SOURCE
}

fn rasterize(output_size: u16) -> Option<Vec<u8>> {
    let pixmap = render_pixmap(output_size)?;
    let mut rgba = pixmap.take();
    unpremultiply_alpha(&mut rgba);
    Some(rgba)
}

fn rasterize_png(output_size: u16) -> Option<Vec<u8>> {
    render_pixmap(output_size)?.encode_png().ok()
}

fn render_pixmap(output_size: u16) -> Option<resvg::tiny_skia::Pixmap> {
    let tree =
        resvg::usvg::Tree::from_data(source_bytes(), &resvg::usvg::Options::default()).ok()?;
    let pixel_size = u32::from(output_size);
    let mut pixmap = resvg::tiny_skia::Pixmap::new(pixel_size, pixel_size)?;
    let tree_size = tree.size();
    let transform = resvg::tiny_skia::Transform::from_scale(
        f32::from(output_size) / tree_size.width(),
        f32::from(output_size) / tree_size.height(),
    );

    resvg::render(&tree, transform, &mut pixmap.as_mut());

    Some(pixmap)
}

fn unpremultiply_alpha(rgba: &mut [u8]) {
    for pixel in rgba.as_chunks_mut::<4>().0 {
        let alpha = u16::from(pixel[3]);
        if alpha == 0 {
            pixel[..3].fill(0);
        } else if alpha < 255 {
            for channel in &mut pixel[..3] {
                let straight = (u16::from(*channel) * 255 + alpha / 2) / alpha;
                *channel = straight.min(255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a2_svg_parses_and_rasterizes() {
        let opt = resvg::usvg::Options::default();
        let parsed = resvg::usvg::Tree::from_data(source_bytes(), &opt);
        assert!(
            parsed.is_ok(),
            "app icon SVG must parse: {:?}",
            parsed.err()
        );

        let rgba = rasterize(64).expect("app icon must rasterize");
        assert_eq!(rgba.len(), 64 * 64 * 4);
    }

    #[test]
    fn a2_pixels_have_transparent_edges_and_brand_colors() {
        let rgba = rasterize(64).expect("app icon must rasterize");
        let pixels = rgba.as_chunks::<4>().0;

        assert_eq!(pixels[0][3], 0, "top-left corner must be transparent");
        assert!(
            pixels
                .iter()
                .any(|p| p[3] > 240 && p[0] < 45 && p[1] < 45 && p[2] < 45),
            "icon must contain the charcoal command plane"
        );
        assert!(
            pixels
                .iter()
                .any(|p| p[3] > 240 && p[0] < 20 && p[1] > 90 && p[2] > 170),
            "icon must contain the blue execution plane"
        );
        assert!(
            pixels
                .iter()
                .any(|p| p[3] > 240 && p[0] > 240 && p[1] > 240 && p[2] > 240),
            "icon must contain the white prompt/play glyphs"
        );
    }
}
