use std::path::Path;

use image::DynamicImage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fit {
    Width,
    Short,
    Long,
}

impl Fit {
    pub(crate) fn from_query(value: Option<&str>) -> Self {
        match value {
            Some("short") => Self::Short,
            Some("long") => Self::Long,
            _ => Self::Width,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Width => "width",
            Self::Short => "short",
            Self::Long => "long",
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ImageHeader {
    pub width: u32,
    pub height: u32,
    pub jpeg: bool,
    pub progressive: bool,
    /// JPEG component count (3 for RGB, 4 for CMYK/YCCK); 4 for other formats.
    pub components: u8,
}

pub(crate) fn apply_orientation(image: DynamicImage, orientation: u32) -> DynamicImage {
    match orientation {
        2 => image.fliph(),
        3 => image.rotate180(),
        4 => image.flipv(),
        5 => image.rotate90().fliph(),
        6 => image.rotate90(),
        7 => image.rotate270().fliph(),
        8 => image.rotate270(),
        _ => image,
    }
}

/// Map a crop rectangle in display orientation back to the source orientation.
pub(crate) fn source_crop(
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    source_width: u32,
    source_height: u32,
    orientation: u32,
) -> (u32, u32, u32, u32) {
    let x0 = f64::from(x);
    let y0 = f64::from(y);
    let x1 = f64::from(x + w);
    let y1 = f64::from(y + h);
    let sw = f64::from(source_width);
    let sh = f64::from(source_height);
    let map = |x: f64, y: f64| -> (f64, f64) {
        match orientation {
            2 => (sw - x, y),
            3 => (sw - x, sh - y),
            4 => (x, sh - y),
            5 => (y, x),
            6 => (y, sh - x),
            7 => (sw - y, sh - x),
            8 => (sw - y, x),
            _ => (x, y),
        }
    };
    let points = [map(x0, y0), map(x1, y0), map(x0, y1), map(x1, y1)];
    let min_x = points
        .iter()
        .map(|point| point.0)
        .fold(f64::INFINITY, f64::min)
        .floor()
        .max(0.0);
    let min_y = points
        .iter()
        .map(|point| point.1)
        .fold(f64::INFINITY, f64::min)
        .floor()
        .max(0.0);
    let max_x = points
        .iter()
        .map(|point| point.0)
        .fold(f64::NEG_INFINITY, f64::max)
        .ceil()
        .min(sw);
    let max_y = points
        .iter()
        .map(|point| point.1)
        .fold(f64::NEG_INFINITY, f64::max)
        .ceil()
        .min(sh);
    (
        min_x as u32,
        min_y as u32,
        ((max_x - min_x).max(1.0)) as u32,
        ((max_y - min_y).max(1.0)) as u32,
    )
}

pub(crate) fn image_header_from_source(path: &Path) -> Option<ImageHeader> {
    let reader = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?;
    let format = reader.format()?;
    if format == image::ImageFormat::Jpeg {
        let prefix = crate::jpeg_probe::read_prefix(path, 2 * 1024 * 1024)?;
        let probe = crate::jpeg_probe::probe_bytes(&prefix)?;
        return Some(ImageHeader {
            width: probe.width,
            height: probe.height,
            jpeg: true,
            progressive: probe.progressive,
            components: probe.components,
        });
    }
    let (width, height) = reader.into_dimensions().ok()?;
    Some(ImageHeader {
        width,
        height,
        jpeg: false,
        progressive: false,
        components: 4,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orientation_maps_display_crops_back_to_source() {
        assert_eq!(source_crop(10, 20, 30, 40, 100, 200, 1), (10, 20, 30, 40));
        assert_eq!(source_crop(10, 20, 30, 40, 100, 200, 6), (20, 160, 40, 30));
        assert_eq!(source_crop(0, 0, 100, 200, 100, 200, 3), (0, 0, 100, 200));
        assert_eq!(source_crop(90, 190, 30, 40, 100, 200, 1), (90, 190, 10, 10));
    }

    #[test]
    fn orientation_rotates_pixel_dimensions() {
        let dims = |orientation| {
            let image = DynamicImage::ImageRgb8(image::RgbImage::new(2, 3));
            let oriented = apply_orientation(image, orientation);
            (oriented.width(), oriented.height())
        };
        assert_eq!(dims(1), (2, 3));
        assert_eq!(dims(6), (3, 2));
        assert_eq!(dims(8), (3, 2));
    }
}
