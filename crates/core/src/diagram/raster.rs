use std::sync::{Arc, OnceLock};

use resvg::{tiny_skia, usvg};

/// Neither side gets longer, and there are never more pixels in all.
const LONGEST: f32 = 30_000.;
const MOST: f32 = 150_000_000.;

/// A picture as a file, and what became of the wish for its size.
#[derive(Debug, Clone)]
pub struct Picture {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// How many pixels each one of the drawing has.
    pub scale: f32,
}

/// Turns the text of an SVG file into a PNG file. It is made smaller than
/// `scale` says if it would get too large. Takes a while, so never call it
/// where somebody waits for the screen.
pub fn png(svg: &str, scale: f32) -> Result<Picture, String> {
    let options = usvg::Options {
        fontdb: fonts(),
        font_family: "sans-serif".into(),
        ..usvg::Options::default()
    };
    let tree = usvg::Tree::from_str(svg, &options).map_err(|error| error.to_string())?;
    let size = tree.size();
    let (width, height) = (size.width(), size.height());
    let scale = scale
        .min(LONGEST / width.max(height))
        .min((MOST / (width * height)).sqrt());
    let pixels = |size: f32| (size * scale).ceil().max(1.) as u32;
    let (width, height) = (pixels(width), pixels(height));
    let mut picture = tiny_skia::Pixmap::new(width, height).ok_or("The picture is too large.")?;
    let transform = tiny_skia::Transform::from_scale(scale, scale);
    resvg::render(&tree, transform, &mut picture.as_mut());
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    // Printed as large as the SVG file: 96 pixels of the drawing to an inch.
    let per_meter = (96. * scale / 0.0254).round() as u32;
    encoder.set_pixel_dims(Some(png::PixelDimensions {
        xppu: per_meter,
        yppu: per_meter,
        unit: png::Unit::Meter,
    }));
    // The background covers all of it, so no pixel is transparent.
    let written = encoder.write_header().and_then(|mut writer| {
        writer.write_image_data(picture.data())?;
        writer.finish()
    });
    written.map_err(|error| error.to_string())?;
    Ok(Picture {
        bytes,
        width,
        height,
        scale,
    })
}

/// Those of the system. Finding them takes a moment.
fn fonts() -> Arc<usvg::fontdb::Database> {
    static FONTS: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    let load = || {
        let mut fonts = usvg::fontdb::Database::new();
        fonts.load_system_fonts();
        // Without one that is there, no text would be drawn at all.
        let query = |fonts: &usvg::fontdb::Database, name| {
            let families = [usvg::fontdb::Family::Name(name)];
            let query = usvg::fontdb::Query {
                families: &families,
                ..usvg::fontdb::Query::default()
            };
            fonts.query(&query).is_some()
        };
        let usual = [
            "Noto Sans",
            "Inter",
            "DejaVu Sans",
            "Liberation Sans",
            "Arial",
        ];
        let found = usual.into_iter().find(|name| query(&fonts, name));
        let any = || {
            let mut faces = fonts.faces().filter(|face| !face.monospaced);
            Some(faces.next()?.families.first()?.0.clone())
        };
        if let Some(name) = found.map(str::to_owned).or_else(any) {
            fonts.set_sans_serif_family(name);
        }
        Arc::new(fonts)
    };
    FONTS.get_or_init(load).clone()
}

#[cfg(test)]
mod tests {
    use super::super::svg::{
        svg,
        tests::{colors, drawing},
    };
    use super::*;

    fn dark_pixels(picture: &Picture) -> usize {
        let decoder = png::Decoder::new(std::io::Cursor::new(&picture.bytes));
        let mut reader = decoder.read_info().unwrap();
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut pixels).unwrap();
        pixels
            .chunks(4)
            .filter(|pixel| pixel[..3].iter().all(|part| *part < 80))
            .count()
    }

    #[test]
    fn a_picture_has_the_texts_in_it() {
        if std::env::var_os("OTTERBASE_TEST_WINE").is_some() {
            eprintln!("SKIPPED: Wine has no fonts");
            return;
        }
        let text = svg(&drawing(), "a", &colors());
        let picture = png(&text, 2.).unwrap();
        assert_eq!(picture.scale, 2.);
        assert_eq!(&picture.bytes[1..4], b"PNG");
        // Only letters are that dark.
        assert!(dark_pixels(&picture) > 300);
        assert!(png("<svg", 1.).is_err());
    }

    #[test]
    fn a_huge_one_is_made_smaller() {
        let text = r##"<svg xmlns="http://www.w3.org/2000/svg" width="60000" height="100"><rect width="60000" height="100" fill="#fff"/></svg>"##;
        let picture = png(text, 2.).unwrap();
        assert_eq!((picture.width, picture.height), (30_000, 50));
    }
}
