//! A picture from the computer made into an avatar: its centre square, small,
//! as a PNG.

use std::io::{Cursor, Read as _};
use std::path::Path;

use image::{DynamicImage, ImageDecoder as _, ImageFormat, ImageReader, Limits, imageops::FilterType};

/// The side of the square an avatar is kept as, in pixels.
pub const SIDE: u32 = 128;
/// The largest file read.
const MAX_FILE: u64 = 20 * 1024 * 1024;
const MAX_SIDE: u32 = 8192;
const MAX_DECODED: u64 = 256 * 1024 * 1024;

/// Why a picture can't be an avatar, in a sentence the user reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PictureError {
    Unreadable(String),
    TooBig,
    NotAPicture,
}

impl std::fmt::Display for PictureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreadable(why) => write!(f, "The file couldn't be read: {why}."),
            Self::TooBig => write!(f, "The picture is too big: at most 20 MB and {MAX_SIDE} pixels a side."),
            Self::NotAPicture => f.write_str("That isn't a PNG, JPEG, WebP or GIF picture."),
        }
    }
}

impl std::error::Error for PictureError {}

/// The picture in the file at `path` as an avatar ([`square_png`]).
///
/// # Errors
/// What's wrong with the file.
pub fn read_square_png(path: &Path) -> Result<Vec<u8>, PictureError> {
    let unreadable = |err: std::io::Error| PictureError::Unreadable(err.to_string());
    // Only a file has an end: a pipe or a device could be read for ever.
    if !std::fs::metadata(path).map_err(unreadable)?.is_file() {
        return Err(PictureError::NotAPicture);
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path).map_err(unreadable)?.take(MAX_FILE + 1).read_to_end(&mut bytes).map_err(unreadable)?;
    square_png(&bytes)
}

/// The centre square of the PNG, JPEG, WebP or GIF (its first frame) in
/// `bytes`, turned as its EXIF says, scaled to [`SIDE`] pixels, as a PNG.
///
/// # Errors
/// The picture is too big, or isn't one.
pub fn square_png(bytes: &[u8]) -> Result<Vec<u8>, PictureError> {
    if bytes.len() as u64 > MAX_FILE {
        return Err(PictureError::TooBig);
    }
    let mut reader =
        ImageReader::new(Cursor::new(bytes)).with_guessed_format().map_err(|_| PictureError::NotAPicture)?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_DECODED);
    reader.limits(limits);
    let failed = |err: image::ImageError| match err {
        image::ImageError::Limits(_) => PictureError::TooBig,
        _ => PictureError::NotAPicture,
    };
    let mut decoder = reader.into_decoder().map_err(failed)?;
    if decoder.total_bytes() > MAX_DECODED {
        return Err(PictureError::TooBig);
    }
    let orientation = decoder.orientation().map_err(failed)?;
    let mut picture = DynamicImage::from_decoder(decoder).map_err(failed)?;
    picture.apply_orientation(orientation);
    let side = picture.width().min(picture.height());
    let square = picture.crop_imm((picture.width() - side) / 2, (picture.height() - side) / 2, side, side);
    let square = DynamicImage::ImageRgba8(square.resize_exact(SIDE, SIDE, FilterType::Lanczos3).into_rgba8());
    let mut png = Vec::new();
    square.write_to(&mut Cursor::new(&mut png), ImageFormat::Png).map_err(failed)?;
    Ok(png)
}

#[cfg(test)]
mod tests {
    use image::{Rgba, RgbaImage};

    use super::*;

    const RED: Rgba<u8> = Rgba([255, 0, 0, 255]);
    const BLUE: Rgba<u8> = Rgba([0, 0, 255, 255]);

    /// A picture that's blue with its middle square red, as `format`.
    fn picture(width: u32, height: u32, format: ImageFormat) -> Vec<u8> {
        let side = width.min(height);
        let (left, top) = ((width - side) / 2, (height - side) / 2);
        let image = RgbaImage::from_fn(width, height, |x, y| {
            if (left..left + side).contains(&x) && (top..top + side).contains(&y) { RED } else { BLUE }
        });
        let mut bytes = Vec::new();
        let image = DynamicImage::ImageRgba8(image);
        let image = if format == ImageFormat::Jpeg { DynamicImage::ImageRgb8(image.into_rgb8()) } else { image };
        image.write_to(&mut Cursor::new(&mut bytes), format).unwrap();
        bytes
    }

    fn read(png: &[u8]) -> RgbaImage {
        image::load_from_memory_with_format(png, ImageFormat::Png).unwrap().into_rgba8()
    }

    #[test]
    fn wide_and_tall_pictures_are_cropped_to_their_centre() {
        for (width, height) in [(400, 200), (100, 300), (40, 40)] {
            for format in [ImageFormat::Png, ImageFormat::Gif, ImageFormat::WebP] {
                let avatar = read(&square_png(&picture(width, height, format)).unwrap());
                assert_eq!(avatar.dimensions(), (SIDE, SIDE));
                for (x, y) in [(2, 2), (SIDE - 3, SIDE - 3), (SIDE / 2, SIDE / 2)] {
                    assert_eq!(*avatar.get_pixel(x, y), RED, "{width}×{height} {format:?} at {x},{y}");
                }
            }
        }
    }

    #[test]
    fn a_photo_is_turned_as_its_exif_says() {
        // 32×16, the left half red and the right blue, stored with orientation 6 (turn a quarter clockwise).
        let image = image::RgbImage::from_fn(32, 16, |x, _| image::Rgb(if x < 16 { [255, 0, 0] } else { [0, 0, 255] }));
        let mut jpeg = Vec::new();
        image.write_to(&mut Cursor::new(&mut jpeg), ImageFormat::Jpeg).unwrap();
        let exif: &[u8] = &[
            0xff, 0xe1, 0x00, 0x22, b'E', b'x', b'i', b'f', 0, 0, b'M', b'M', 0, 42, 0, 0, 0, 8, 0, 1, 0x01, 0x12, 0,
            3, 0, 0, 0, 1, 0, 6, 0, 0, 0, 0, 0, 0,
        ];
        jpeg.splice(2..2, exif.iter().copied());
        let avatar = read(&square_png(&jpeg).unwrap());
        // Turned, the halves are one above the other.
        let (top, bottom) = (avatar.get_pixel(SIDE / 2, 4), avatar.get_pixel(SIDE / 2, SIDE - 5));
        assert!(top[0] > 200 && top[2] < 60, "{top:?}");
        assert!(bottom[2] > 200 && bottom[0] < 60, "{bottom:?}");
    }

    #[test]
    fn what_is_too_big_or_no_picture_is_refused() {
        assert_eq!(square_png(b"not a picture"), Err(PictureError::NotAPicture));
        assert_eq!(square_png(b""), Err(PictureError::NotAPicture));
        assert_eq!(square_png(&vec![0; usize::try_from(MAX_FILE).unwrap() + 1]), Err(PictureError::TooBig));
        assert_eq!(square_png(&picture(MAX_SIDE + 1, 1, ImageFormat::Png)), Err(PictureError::TooBig));
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(read_square_png(&dir.path().join("missing.png")), Err(PictureError::Unreadable(_))));
        assert_eq!(read_square_png(dir.path()), Err(PictureError::NotAPicture));
    }
}
