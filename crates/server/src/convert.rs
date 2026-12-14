//! Turns an image into printer graphics.
//!
//! Every rule here was worked out by sending test images to the reference
//! service and comparing its output; `fixtures/reference/post-convert-*`
//! holds the evidence.

use base64::Engine;
use image::{DynamicImage, ImageFormat, ImageReader, Limits};
use serde_json::{json, Value};
use std::io::Cursor;

pub const FORMAT_ZPL: &str = "zpl";
pub const FORMAT_CPCL: &str = "cpcl";
pub const FORMAT_KPL: &str = "kpl";
pub const FORMAT_NONE: &str = "none";
pub const FORMAT_PDF: &str = "pdf";

/// Source formats the reference service lists, in the order it lists them.
pub const SOURCE_FORMATS: [&str; 8] = ["jpg", "tif", "pdf", "bmp", "pcx", "gif", "png", "jpeg"];
/// Target formats the reference service lists for every source format.
pub const TARGET_FORMATS: [&str; 3] = [FORMAT_CPCL, FORMAT_ZPL, FORMAT_KPL];

/// Largest image accepted. A small file can describe an enormous image, and
/// converting one costs memory in proportion to its pixels, so both the sides
/// and the area are bounded. Four million pixels is a 6 by 4 inch label at
/// more than 400 dots per inch.
const MAX_IMAGE_SIDE: u32 = 4096;
const MAX_IMAGE_PIXELS: u64 = 4 * 1024 * 1024;
const MAX_DECODE_BYTES: u64 = 64 * 1024 * 1024;

/// A pixel at or above this brightness, after error diffusion, is white.
const WHITE_THRESHOLD: i16 = 128;
const WHITE: i16 = 255;

// Floyd-Steinberg weights, in sixteenths: right, below-left, below, below-right.
const DIFFUSE_RIGHT: i16 = 7;
const DIFFUSE_BELOW_LEFT: i16 = 3;
const DIFFUSE_BELOW: i16 = 5;
const DIFFUSE_BELOW_RIGHT: i16 = 1;
const DIFFUSE_DIVISOR: i16 = 16;

// Integer luminance weights, in hundredths.
const LUMA_RED: u32 = 30;
const LUMA_GREEN: u32 = 59;
const LUMA_BLUE: u32 = 11;
const LUMA_DIVISOR: u32 = 100;

const ZPL_GRAPHIC_PREFIX: &str = "^GFA";
const ZPL_BASE64_MARKER: &str = ":B64:";
const CRC_POLYNOMIAL: u16 = 0x1021;

const CPCL_HEADER: &str = "! 0 200 200 300 1\r\nPCX 0 30\r\n\r\nPCX 0 0\r\n";
const CPCL_FOOTER: &str = "\r\nPRINT\r\n";
const PCX_HEADER_BYTES: usize = 128;
const PCX_MANUFACTURER: u8 = 10;
const PCX_VERSION: u8 = 5;
const PCX_RUN_LENGTH_ENCODING: u8 = 1;
const PCX_BITS_PER_PIXEL: u8 = 1;
const PCX_DPI: u16 = 300;
const PCX_PALETTE_OFFSET: usize = 16;
const PCX_PALETTE_WHITE: [u8; 3] = [255, 255, 255];
const PCX_PLANES_OFFSET: usize = 65;
const PCX_BYTES_PER_LINE_OFFSET: usize = 66;
const PCX_RUN_MARKER: u8 = 0xC0;
const PCX_MAX_RUN: usize = 63;
/// Rows are padded to whole blocks of this many pixels, plus one block.
const PCX_ROW_BLOCK_PIXELS: usize = 64;
const PCX_ROW_BLOCK_BYTES: usize = 8;

#[derive(Debug, PartialEq, Eq)]
pub enum ConvertError {
    /// The bytes are not a readable image of the declared format.
    UnreadableImage,
    /// The image is larger than this service accepts.
    TooLarge,
}

/// One-bit image, one byte per pixel: `true` is black.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bitmap {
    pub width: usize,
    pub height: usize,
    black: Vec<bool>,
}

impl Bitmap {
    fn is_black(&self, x: usize, y: usize) -> bool {
        self.black[y * self.width + x]
    }

    /// Packs one row into bytes, most significant bit first. `set_for_black`
    /// chooses which colour a set bit stands for; padding bits are clear.
    fn pack_row(&self, y: usize, set_for_black: bool) -> Vec<u8> {
        let mut row = vec![0u8; self.width.div_ceil(8)];
        for x in 0..self.width {
            if self.is_black(x, y) == set_for_black {
                row[x / 8] |= 0x80 >> (x % 8);
            }
        }
        row
    }
}

pub fn image_format(name: &str) -> Option<ImageFormat> {
    match name {
        "png" => Some(ImageFormat::Png),
        "jpg" | "jpeg" => Some(ImageFormat::Jpeg),
        "gif" => Some(ImageFormat::Gif),
        "bmp" => Some(ImageFormat::Bmp),
        "tif" => Some(ImageFormat::Tiff),
        _ => None,
    }
}

pub fn decode(bytes: &[u8], format: ImageFormat) -> Result<DynamicImage, ConvertError> {
    // Read the size first, so an oversized image is refused before any of
    // its pixels are decoded.
    let (width, height) = ImageReader::with_format(Cursor::new(bytes), format)
        .into_dimensions()
        .map_err(|_| ConvertError::UnreadableImage)?;
    if width > MAX_IMAGE_SIDE
        || height > MAX_IMAGE_SIDE
        || u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS
    {
        return Err(ConvertError::TooLarge);
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_SIDE);
    limits.max_image_height = Some(MAX_IMAGE_SIDE);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);
    reader.decode().map_err(|error| match error {
        image::ImageError::Limits(_) => ConvertError::TooLarge,
        _ => ConvertError::UnreadableImage,
    })
}

/// The sRGB transfer curve, applied to grey-only images before dithering.
///
/// The reference service reads a grey image as linear light and brightens it
/// on the way to the screen colour space, so mid-grey prints much lighter
/// than the same grey stored as red, green and blue.
fn linear_to_srgb(value: u8) -> i16 {
    let linear = f64::from(value) / 255.0;
    let encoded = if linear <= 0.003_130_8 {
        12.92 * linear
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    };
    (encoded * 255.0).round() as i16
}

/// Brightness of every pixel, 0 (black) to 255 (white). Transparency is
/// ignored: a fully transparent black pixel is black.
fn brightness(image: &DynamicImage) -> (usize, usize, Vec<i16>) {
    let (width, height) = (image.width() as usize, image.height() as usize);
    let is_grey = matches!(
        image,
        DynamicImage::ImageLuma8(_)
            | DynamicImage::ImageLumaA8(_)
            | DynamicImage::ImageLuma16(_)
            | DynamicImage::ImageLumaA16(_)
    );
    let values = if is_grey {
        image.to_luma8().pixels().map(|pixel| linear_to_srgb(pixel.0[0])).collect()
    } else {
        image
            .to_rgb8()
            .pixels()
            .map(|pixel| {
                let [red, green, blue] = pixel.0.map(u32::from);
                ((LUMA_RED * red + LUMA_GREEN * green + LUMA_BLUE * blue) / LUMA_DIVISOR) as i16
            })
            .collect()
    };
    (width, height, values)
}

/// Floyd-Steinberg error diffusion, left to right on every row. Each share of
/// the error is truncated toward zero before it is added.
///
/// A pixel's accumulated value stays within about one and a half times the
/// 0..=255 range, so sixteen bits are ample.
pub fn dither(image: &DynamicImage) -> Bitmap {
    let (width, height, mut values) = brightness(image);
    let mut black = vec![false; width * height];
    for y in 0..height {
        for x in 0..width {
            let value = values[y * width + x];
            let is_white = value >= WHITE_THRESHOLD;
            black[y * width + x] = !is_white;
            let error = value - if is_white { WHITE } else { 0 };
            let mut spread = |dx: isize, dy: usize, weight: i16| {
                let (Some(nx), ny) = (x.checked_add_signed(dx), y + dy) else {
                    return;
                };
                if nx < width && ny < height {
                    values[ny * width + nx] += error * weight / DIFFUSE_DIVISOR;
                }
            };
            spread(1, 0, DIFFUSE_RIGHT);
            spread(-1, 1, DIFFUSE_BELOW_LEFT);
            spread(0, 1, DIFFUSE_BELOW);
            spread(1, 1, DIFFUSE_BELOW_RIGHT);
        }
    }
    Bitmap { width, height, black }
}

/// CRC-16/XMODEM, as ZPL uses for base64 graphic data.
fn crc16(data: &[u8]) -> u16 {
    data.iter().fold(0u16, |crc, byte| {
        (0..8).fold(crc ^ (u16::from(*byte) << 8), |crc, _| {
            if crc & 0x8000 != 0 {
                (crc << 1) ^ CRC_POLYNOMIAL
            } else {
                crc << 1
            }
        })
    })
}

/// A ZPL graphic field: `^GFA,<bytes>,<bytes>,<bytes per row>,:B64:<data>:<crc>`.
/// A set bit is a black dot. The checksum covers the base64 text and is
/// written in lower-case hex without leading zeros.
pub fn to_zpl(bitmap: &Bitmap) -> String {
    let bytes_per_row = bitmap.width.div_ceil(8);
    let data: Vec<u8> = (0..bitmap.height)
        .flat_map(|y| bitmap.pack_row(y, true))
        .collect();
    let encoded = base64::engine::general_purpose::STANDARD.encode(&data);
    format!(
        "{ZPL_GRAPHIC_PREFIX},{total},{total},{bytes_per_row},{ZPL_BASE64_MARKER}{encoded}:{crc:x}",
        total = data.len(),
        crc = crc16(encoded.as_bytes())
    )
}

/// A one-bit PCX file. A set bit is white; every run, even of one byte, is
/// written as a count and a value.
fn to_pcx(bitmap: &Bitmap) -> Vec<u8> {
    let bytes_per_line = (bitmap.width / PCX_ROW_BLOCK_PIXELS + 1) * PCX_ROW_BLOCK_BYTES;
    let mut file = vec![0u8; PCX_HEADER_BYTES];
    file[..4].copy_from_slice(&[
        PCX_MANUFACTURER,
        PCX_VERSION,
        PCX_RUN_LENGTH_ENCODING,
        PCX_BITS_PER_PIXEL,
    ]);
    let words = [
        0,
        0,
        (bitmap.width - 1) as u16,
        (bitmap.height - 1) as u16,
        PCX_DPI,
        PCX_DPI,
    ];
    for (index, word) in words.iter().enumerate() {
        file[4 + index * 2..6 + index * 2].copy_from_slice(&word.to_le_bytes());
    }
    // Palette entry 0 is black (already zero), entry 1 is white.
    file[PCX_PALETTE_OFFSET + 3..PCX_PALETTE_OFFSET + 6].copy_from_slice(&PCX_PALETTE_WHITE);
    file[PCX_PLANES_OFFSET] = 1;
    file[PCX_BYTES_PER_LINE_OFFSET..PCX_BYTES_PER_LINE_OFFSET + 2]
        .copy_from_slice(&(bytes_per_line as u16).to_le_bytes());

    for y in 0..bitmap.height {
        let mut row = bitmap.pack_row(y, false);
        row.resize(bytes_per_line, 0);
        for run in row.chunk_by(|a, b| a == b) {
            for part in run.chunks(PCX_MAX_RUN) {
                file.push(PCX_RUN_MARKER | part.len() as u8);
                file.push(part[0]);
            }
        }
    }
    file
}

/// A CPCL label that prints the image.
///
/// The reference service returns the PCX bytes inside a JSON string, which
/// replaces every byte sequence that is not valid UTF-8. The result cannot
/// be printed as returned, but clients receive exactly this, so it is
/// reproduced.
pub fn to_cpcl(bitmap: &Bitmap) -> String {
    format!(
        "{CPCL_HEADER}{}{CPCL_FOOTER}",
        String::from_utf8_lossy(&to_pcx(bitmap))
    )
}

/// The body of a successful conversion.
pub fn result(width: usize, height: usize, data: Option<String>) -> Value {
    json!({ "width": width, "height": height, "data": data, "fileName": null })
}

/// Converts image bytes of a known format to the named target format.
pub fn convert(bytes: &[u8], format: ImageFormat, target: &str) -> Result<Value, ConvertError> {
    let image = decode(bytes, format)?;
    if image.width() == 0 || image.height() == 0 {
        return Err(ConvertError::UnreadableImage);
    }
    let bitmap = dither(&image);
    let data = if target == FORMAT_CPCL {
        to_cpcl(&bitmap)
    } else {
        // The reference service returns ZPL when asked for KPL.
        to_zpl(&bitmap)
    };
    Ok(result(bitmap.width, bitmap.height, Some(data)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{GrayImage, Luma, Rgb, RgbImage, Rgba, RgbaImage};

    fn grey(width: u32, height: u32, value: impl Fn(u32, u32) -> u8) -> DynamicImage {
        DynamicImage::ImageLuma8(GrayImage::from_fn(width, height, |x, y| Luma([value(x, y)])))
    }

    #[test]
    fn crc_matches_the_standard_check_value() {
        assert_eq!(crc16(b"123456789"), 0x31C3);
    }

    #[test]
    fn single_black_pixel_matches_the_reference() {
        assert_eq!(to_zpl(&dither(&grey(1, 1, |_, _| 0))), "^GFA,1,1,1,:B64:gA==:b655");
    }

    #[test]
    fn checksum_has_no_leading_zeros() {
        let checker = grey(9, 3, |x, y| if (x + y) % 2 == 1 { 0 } else { 255 });
        assert_eq!(to_zpl(&dither(&checker)), "^GFA,6,6,2,:B64:VQCqgFUA:423");
    }

    #[test]
    fn grey_images_are_brightened_before_dithering() {
        // Linear 100 becomes 168, so only about a third of the dots are black.
        let flat = dither(&grey(16, 1, |_, _| 100));
        let black = (0..16).filter(|x| flat.is_black(*x, 0)).count();
        assert!((4..=7).contains(&black), "{black} black dots");
        assert_eq!(linear_to_srgb(0), 0);
        assert_eq!(linear_to_srgb(255), 255);
        assert_eq!(linear_to_srgb(100), 168);
    }

    #[test]
    fn colour_uses_integer_luminance_without_brightening() {
        let colours = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 0], [128, 128, 128],
            [127, 127, 127], [0, 0, 0], [255, 255, 255]];
        let image = DynamicImage::ImageRgb8(RgbImage::from_fn(24, 1, |x, _| Rgb(colours[(x / 3) as usize])));
        assert_eq!(to_zpl(&dither(&image)), "^GFA,3,3,3,:B64:54q4:c476");
    }

    #[test]
    fn transparency_is_ignored() {
        let pixels = [[0, 0, 0, 0], [0, 0, 0, 255], [0, 0, 0, 128], [0, 0, 0, 127],
            [255, 255, 255, 0], [255, 255, 255, 255], [0, 0, 0, 1], [0, 0, 0, 254]];
        let image = DynamicImage::ImageRgba8(RgbaImage::from_fn(8, 1, |x, _| Rgba(pixels[x as usize])));
        assert_eq!(to_zpl(&dither(&image)), "^GFA,1,1,1,:B64:8w==:6085");
    }

    #[test]
    fn pcx_rows_are_padded_by_one_extra_block() {
        for (width, expected) in [(1, 8), (32, 8), (63, 8), (64, 16), (70, 16), (128, 24), (200, 32), (448, 64)] {
            let pcx = to_pcx(&dither(&grey(width, 1, |_, _| 255)));
            let bytes_per_line = u16::from_le_bytes([pcx[66], pcx[67]]);
            assert_eq!(bytes_per_line, expected, "width {width}");
        }
    }

    #[test]
    fn pcx_writes_every_run_as_count_and_value() {
        // 20 wide: ten black then ten white -> 00 3F F0, then five bytes of padding.
        let pcx = to_pcx(&dither(&grey(20, 1, |x, _| if x < 10 { 0 } else { 255 })));
        assert_eq!(&pcx[PCX_HEADER_BYTES..], &[0xC1, 0x00, 0xC1, 0x3F, 0xC1, 0xF0, 0xC5, 0x00]);
        assert_eq!(&pcx[..12], &[10, 5, 1, 1, 0, 0, 0, 0, 19, 0, 0, 0]);
    }

    #[test]
    fn long_runs_are_split() {
        let pcx = to_pcx(&dither(&grey(1024, 1, |_, _| 255)));
        assert_eq!(u16::from_le_bytes([pcx[66], pcx[67]]), 136);
        // 128 bytes of 0xFF, then 8 bytes of padding.
        assert_eq!(&pcx[PCX_HEADER_BYTES..], &[0xFF, 0xFF, 0xFF, 0xFF, 0xC2, 0xFF, 0xC8, 0x00]);
    }

    fn png(image: &DynamicImage) -> Vec<u8> {
        let mut bytes = Vec::new();
        image.write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png).unwrap();
        bytes
    }

    #[test]
    fn refuses_images_with_too_many_pixels_before_decoding_them() {
        let wide = png(&grey(MAX_IMAGE_SIDE + 1, 1, |_, _| 255));
        assert!(matches!(decode(&wide, ImageFormat::Png), Err(ConvertError::TooLarge)));
        let area = png(&grey(4096, 1025, |_, _| 255));
        assert!(matches!(decode(&area, ImageFormat::Png), Err(ConvertError::TooLarge)));
        let largest = png(&grey(4096, 1024, |_, _| 255));
        assert!(decode(&largest, ImageFormat::Png).is_ok());
    }

    #[test]
    fn extreme_images_do_not_overflow_the_error_buffer() {
        for value in [0u8, 1, 127, 128, 254, 255] {
            let bitmap = dither(&grey(300, 40, |_, _| value));
            assert_eq!((bitmap.width, bitmap.height), (300, 40));
        }
        let harsh = dither(&grey(300, 40, |x, y| if (x * 7 + y * 3) % 2 == 0 { 0 } else { 255 }));
        assert_eq!(harsh.width, 300);
    }

    #[test]
    fn rejects_unreadable_images() {
        assert!(matches!(
            decode(b"not an image", ImageFormat::Png),
            Err(ConvertError::UnreadableImage)
        ));
        assert!(matches!(
            convert(b"not an image", ImageFormat::Png, FORMAT_ZPL),
            Err(ConvertError::UnreadableImage)
        ));
    }
}
