//! The MCP image pipeline: the limit resize and byte-budget
//! compression every MCP image block passes through, and the partial
//! image resize in the large-result inline fallback.
//!
//! The reference uses sharp; this crate uses the pure-Rust `image` crate, so
//! the encoders differ in bytes. The observable contract is the one measured
//! against the reference: the media type, the dimensions and the byte budget.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the reference's image dimension arithmetic rounds and clamps in f64 before narrowing to u32 pixel sizes"
)]

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
use image::codecs::webp::WebPEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ExtendedColorType, GenericImageView, ImageEncoder, ImageFormat};

/// The image limits the reference applies. The reference reads the catalog's
/// `image_limits.maxWidth` (camelCase) while the catalog stores `max_width`
/// (snake_case), so the model-specific values never apply and every model
/// gets these defaults (measured: a 3000x1000 image resizes to 2000x667).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageLimits {
    pub max_width: u32,
    pub max_height: u32,
    pub target_raw_size: usize,
}

/// The default image limits every model gets.
pub const DEFAULT_IMAGE_LIMITS: ImageLimits =
    ImageLimits { max_width: 2000, max_height: 2000, target_raw_size: 3_932_160 };

/// The byte budget the image pipeline compresses the resized image under.
pub const IMAGE_BYTE_BUDGET: usize = 512_000;

/// The API's base64 cap. A file the decoder cannot process still passes
/// through below it; a read over it is refused (the reference's catch).
pub const MAX_BASE64_SIZE: usize = 5_242_880;

/// The dimensions the reference reports with a budgeted image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageDimensions {
    pub original_width: u32,
    pub original_height: u32,
    pub display_width: u32,
    pub display_height: u32,
}

/// The formats sharp re-encodes into.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OutputFormat {
    Png,
    Jpeg,
    Webp,
}

impl OutputFormat {
    fn media_type(self) -> &'static str {
        match self {
            OutputFormat::Png => "image/png",
            OutputFormat::Jpeg => "image/jpeg",
            OutputFormat::Webp => "image/webp",
        }
    }
}

fn output_format(format: ImageFormat) -> OutputFormat {
    match format {
        ImageFormat::Jpeg => OutputFormat::Jpeg,
        ImageFormat::WebP => OutputFormat::Webp,
        _ => OutputFormat::Png,
    }
}

fn format_media_type(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Jpeg => "image/jpeg",
        ImageFormat::Gif => "image/gif",
        ImageFormat::WebP => "image/webp",
        _ => "image/png",
    }
}

/// The image pipeline's result.
#[derive(Debug)]
pub enum ProcessedImage {
    Image {
        bytes: Vec<u8>,
        media_type: &'static str,
        dimensions: ImageDimensions,
    },
    /// The degraded text block when the image could not be processed.
    Failed(String),
}

/// The image pipeline: decode, resize to the limits, then compress under the
/// byte budget.
pub fn process_image(data: &[u8], limits: &ImageLimits) -> ProcessedImage {
    if data.is_empty() {
        return ProcessedImage::Failed("Image file is empty (0 bytes)".to_owned());
    }
    let Ok(format) = image::guess_format(data) else {
        return process_image_fallback(data, None, limits);
    };
    let Ok(image) = image::load_from_memory(data) else {
        return process_image_fallback(data, Some(format), limits);
    };
    let (width, height) = image.dimensions();
    // The reference's early return: within the raw-size and dimension limits,
    // the buffer passes through unchanged. The caller still runs the JPEG
    // quality search on it, so a file already over the byte budget is
    // re-encoded here too rather than delivered over budget.
    if data.len() <= limits.target_raw_size
        && width <= limits.max_width
        && height <= limits.max_height
    {
        let (bytes, media_type) = match compress_under_budget(
            data.to_vec(),
            format_media_type(format),
            IMAGE_BYTE_BUDGET,
        ) {
            Ok(output) => output,
            Err(error) => return encoding_failure(&error),
        };
        return ProcessedImage::Image {
            bytes,
            media_type,
            dimensions: ImageDimensions {
                original_width: width,
                original_height: height,
                display_width: width,
                display_height: height,
            },
        };
    }
    let (display_width, display_height) =
        fit_within(width, height, limits.max_width, limits.max_height);
    let mut dimensions = ImageDimensions {
        original_width: width,
        original_height: height,
        display_width,
        display_height,
    };
    let resized = image.resize_exact(display_width, display_height, FilterType::Lanczos3);
    let preferred = output_format(format);
    let mut media_type = preferred.media_type();
    let mut encoded = match encode(&resized, preferred, 80) {
        Ok(encoded) => encoded,
        Err(error) => return encoding_failure(&error),
    };
    if encoded.len() > limits.target_raw_size {
        // The reference tries a palette PNG first; this encoder has no palette
        // mode, so the JPEG ladder follows. Every step below is JPEG, and the
        // media type must say so even when the encoder is not asked again.
        let mut chosen = None;
        for quality in [80u8, 60, 40, 20] {
            let candidate = match encode(&resized, OutputFormat::Jpeg, quality) {
                Ok(candidate) => candidate,
                Err(error) => return encoding_failure(&error),
            };
            if candidate.len() <= limits.target_raw_size {
                chosen = Some(candidate);
                break;
            }
        }
        encoded = if let Some(candidate) = chosen {
            candidate
        } else {
            let final_width = display_width.min(1000);
            let final_height = (f64::from(display_height) * f64::from(final_width)
                / f64::from(display_width.max(1)))
            .round()
            .max(1.0) as u32;
            dimensions.display_width = final_width.max(1);
            dimensions.display_height = final_height;
            let shrunk =
                resized.resize_exact(final_width.max(1), final_height, FilterType::Lanczos3);
            match encode(&shrunk, OutputFormat::Jpeg, 20) {
                Ok(encoded) => encoded,
                Err(error) => return encoding_failure(&error),
            }
        };
        media_type = "image/jpeg";
    }
    let (bytes, media_type) = match compress_under_budget(encoded, media_type, IMAGE_BYTE_BUDGET) {
        Ok(output) => output,
        Err(error) => return encoding_failure(&error),
    };
    ProcessedImage::Image { bytes, media_type, dimensions }
}

fn encoding_failure(error: &image::ImageError) -> ProcessedImage {
    ProcessedImage::Failed(format!("Unable to resize image: image encoding failed: {error}"))
}

/// The reference's catch after the decoder fails: a header-valid image within
/// the base64 cap and dimension limits passes through raw; one whose header
/// cannot be read (or that sits over a limit) degrades to the reference's
/// sentence.
fn process_image_fallback(
    data: &[u8],
    format: Option<ImageFormat>,
    limits: &ImageLimits,
) -> ProcessedImage {
    let Some((width, height)) = crate::support::image_dimensions(data) else {
        return ProcessedImage::Failed(
            "Unable to resize image \u{2014} image processing is unavailable and dimensions could not be read from the file header. Please convert the image to PNG, JPEG, GIF, or WebP.".to_owned(),
        );
    };
    let base64_size = data.len().div_ceil(3) * 4;
    let over_dimensions = width > limits.max_width || height > limits.max_height;
    if base64_size <= MAX_BASE64_SIZE && !over_dimensions {
        let media_type = crate::support::image_mime(data)
            .unwrap_or_else(|| format.map_or("image/png", format_media_type));
        return ProcessedImage::Image {
            bytes: data.to_vec(),
            media_type,
            dimensions: ImageDimensions {
                original_width: width,
                original_height: height,
                display_width: width,
                display_height: height,
            },
        };
    }
    let over = if over_dimensions {
        format!(
            "at {width}x{height}px it is over the {}x{}px limit",
            limits.max_width, limits.max_height
        )
    } else {
        format!(
            "it is over the {} API limit ({} raw, {} base64)",
            crate::support::byte_size(MAX_BASE64_SIZE as u64),
            crate::support::byte_size(data.len() as u64),
            crate::support::byte_size(base64_size as u64)
        )
    };
    ProcessedImage::Failed(format!(
        "Unable to resize image \u{2014} its pixels could not be decoded (the file may be damaged, or use an encoding Forge cannot read), and {over}, so it cannot be sent. Re-save it as a PNG or JPEG and try again."
    ))
}

/// Resize a partial image to fit `max_bytes`. `None` is the
/// reference's swallowed throw (the caller drops the block).
pub fn shrink_inline_image(data: &[u8], max_bytes: usize) -> Option<(Vec<u8>, &'static str)> {
    let format = image::guess_format(data).ok()?;
    let image = image::load_from_memory(data).ok()?;
    if data.len() <= max_bytes {
        return Some((data.to_vec(), format_media_type(format)));
    }
    let (width, height) = image.dimensions();
    let preferred = output_format(format);
    // The [1, 0.75, 0.5, 0.25] scale ladder, re-encoded in the source format.
    for scale in [1.0f64, 0.75, 0.5, 0.25] {
        let scaled_width = (f64::from(width) * scale).round().max(1.0) as u32;
        let scaled_height = (f64::from(height) * scale).round().max(1.0) as u32;
        let resized = image.resize_exact(scaled_width, scaled_height, FilterType::Lanczos3);
        let encoded = encode(&resized, preferred, 80).ok()?;
        if encoded.len() <= max_bytes {
            return Some((encoded, preferred.media_type()));
        }
    }
    if format == ImageFormat::Png {
        let resized = fit_image(&image, 800, 800);
        let encoded = encode(&resized, OutputFormat::Png, 80).ok()?;
        if encoded.len() <= max_bytes {
            return Some((encoded, "image/png"));
        }
    }
    let resized = fit_image(&image, 600, 600);
    let encoded = encode(&resized, OutputFormat::Jpeg, 50).ok()?;
    if encoded.len() <= max_bytes {
        return Some((encoded, "image/jpeg"));
    }
    let resized = fit_image(&image, 400, 400);
    let encoded = encode(&resized, OutputFormat::Jpeg, 20).ok()?;
    Some((encoded, "image/jpeg"))
}

/// The JPEG quality search under the byte budget. The input is the
/// smallest candidate; the search keeps the best fitting quality and falls
/// back to the smallest candidate.
fn compress_under_budget(
    bytes: Vec<u8>,
    media_type: &'static str,
    budget: usize,
) -> Result<(Vec<u8>, &'static str), image::ImageError> {
    if bytes.len() <= budget {
        return Ok((bytes, media_type));
    }
    let Ok(image) = image::load_from_memory(&bytes) else {
        return Ok((bytes, media_type));
    };
    let mut smallest = bytes;
    let mut high = 90u8;
    if media_type != "image/jpeg" {
        let candidate = encode(&image, OutputFormat::Jpeg, 90)?;
        if candidate.len() < smallest.len() {
            smallest.clone_from(&candidate);
        }
        if candidate.len() <= budget {
            return Ok((candidate, "image/jpeg"));
        }
        high = 89;
    }
    let mut low = 1u8;
    let mut fitting: Option<Vec<u8>> = None;
    for _ in 0..5 {
        if low > high {
            break;
        }
        let quality = u16::from(low).midpoint(u16::from(high)) as u8;
        let candidate = encode(&image, OutputFormat::Jpeg, quality)?;
        if candidate.len() < smallest.len() {
            smallest.clone_from(&candidate);
        }
        if candidate.len() <= budget {
            fitting = Some(candidate);
            low = quality.saturating_add(1);
        } else {
            high = quality.saturating_sub(1);
        }
    }
    Ok(match fitting {
        Some(candidate) => (candidate, "image/jpeg"),
        None => (smallest, "image/jpeg"),
    })
}

/// The dimension step: fit inside the limits, rounding as the reference
/// does.
fn fit_within(width: u32, height: u32, max_width: u32, max_height: u32) -> (u32, u32) {
    let mut width = width;
    let mut height = height;
    if width > max_width {
        height =
            (f64::from(height) * f64::from(max_width) / f64::from(width)).round().max(1.0) as u32;
        width = max_width;
    }
    if height > max_height {
        width =
            (f64::from(width) * f64::from(max_height) / f64::from(height)).round().max(1.0) as u32;
        height = max_height;
    }
    (width.max(1), height.max(1))
}

/// sharp's `resize(w, h, {fit: "inside", withoutEnlargement: true})`.
fn fit_image(image: &DynamicImage, max_width: u32, max_height: u32) -> DynamicImage {
    let (width, height) = image.dimensions();
    let scale = (f64::from(max_width) / f64::from(width))
        .min(f64::from(max_height) / f64::from(height))
        .min(1.0);
    let scaled_width = (f64::from(width) * scale).round().max(1.0) as u32;
    let scaled_height = (f64::from(height) * scale).round().max(1.0) as u32;
    image.resize_exact(scaled_width, scaled_height, FilterType::Lanczos3)
}

fn encode(
    image: &DynamicImage,
    format: OutputFormat,
    quality: u8,
) -> Result<Vec<u8>, image::ImageError> {
    let mut out = Vec::new();
    match format {
        OutputFormat::Png => {
            PngEncoder::new_with_quality(&mut out, CompressionType::Best, PngFilter::Adaptive)
                .write_image(
                    image.as_bytes(),
                    image.width(),
                    image.height(),
                    image.color().into(),
                )?;
        }
        OutputFormat::Jpeg => {
            let rgb = image.to_rgb8();
            JpegEncoder::new_with_quality(&mut out, quality).write_image(
                rgb.as_raw(),
                rgb.width(),
                rgb.height(),
                ExtendedColorType::Rgb8,
            )?;
        }
        OutputFormat::Webp => {
            WebPEncoder::new_lossless(&mut out).write_image(
                image.as_bytes(),
                image.width(),
                image.height(),
                image.color().into(),
            )?;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};

    fn solid(width: u32, height: u32) -> Vec<u8> {
        let image = RgbImage::from_pixel(width, height, Rgb([32, 96, 160]));
        let mut out = std::io::Cursor::new(Vec::new());
        image.write_to(&mut out, ImageFormat::Png).expect("the solid png encodes");
        out.into_inner()
    }

    fn noise(width: u32, height: u32) -> Vec<u8> {
        let mut image = RgbImage::new(width, height);
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        for pixel in image.pixels_mut() {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let bytes = seed.to_le_bytes();
            *pixel = Rgb([bytes[0], bytes[1], bytes[2]]);
        }
        let mut out = std::io::Cursor::new(Vec::new());
        image.write_to(&mut out, ImageFormat::Png).expect("the noise png encodes");
        out.into_inner()
    }

    #[test]
    fn a_small_image_passes_through_unchanged() {
        let data = solid(1, 1);
        let ProcessedImage::Image { bytes, media_type, dimensions } =
            process_image(&data, &DEFAULT_IMAGE_LIMITS)
        else {
            panic!("the small image processes");
        };
        assert_eq!(bytes, data);
        assert_eq!(media_type, "image/png");
        assert_eq!((dimensions.original_width, dimensions.original_height), (1, 1));
        assert_eq!((dimensions.display_width, dimensions.display_height), (1, 1));
    }

    /// A decode failure whose header has no dimensions degrades with the
    /// reference's sentence; a header-valid image whose pixels fail to decode
    /// passes through raw within the limits and base64 cap.
    #[test]
    fn an_undecodable_image_degrades_or_passes_through_by_its_header() {
        let truncated = crate::support::base64_decode("iVBORw0KGgo=").expect("base64");
        let ProcessedImage::Failed(message) = process_image(&truncated, &DEFAULT_IMAGE_LIMITS)
        else {
            panic!("a truncated png degrades");
        };
        assert_eq!(
            message,
            "Unable to resize image \u{2014} image processing is unavailable and dimensions could not be read from the file header. Please convert the image to PNG, JPEG, GIF, or WebP."
        );
        let corrupt = crate::support::base64_decode(
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAFgwJ/lK3GBwAAAABJRU5ErkJggg==",
        )
        .expect("base64");
        let ProcessedImage::Image { bytes, media_type, dimensions } =
            process_image(&corrupt, &DEFAULT_IMAGE_LIMITS)
        else {
            panic!("a header-valid corrupt image passes through");
        };
        assert_eq!(bytes, corrupt);
        assert_eq!(media_type, "image/png");
        assert_eq!((dimensions.original_width, dimensions.original_height), (1, 1));
        assert_eq!((dimensions.display_width, dimensions.display_height), (1, 1));
        let ProcessedImage::Failed(empty) = process_image(&[], &DEFAULT_IMAGE_LIMITS) else {
            panic!("an empty image degrades");
        };
        assert_eq!(empty, "Image file is empty (0 bytes)");
    }

    #[test]
    fn an_over_limit_image_resizes_inside_the_limits() {
        let data = solid(3000, 1000);
        let ProcessedImage::Image { bytes, media_type, dimensions } =
            process_image(&data, &DEFAULT_IMAGE_LIMITS)
        else {
            panic!("the over-limit image processes");
        };
        assert_eq!(media_type, "image/png");
        let decoded = image::load_from_memory(&bytes).expect("the resized png decodes");
        assert_eq!(decoded.dimensions(), (2000, 667));
        assert_eq!((dimensions.original_width, dimensions.original_height), (3000, 1000));
        assert_eq!((dimensions.display_width, dimensions.display_height), (2000, 667));
    }

    fn noise_jpeg(width: u32, height: u32) -> Vec<u8> {
        let mut image = RgbImage::new(width, height);
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        for pixel in image.pixels_mut() {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let bytes = seed.to_le_bytes();
            *pixel = Rgb([bytes[0], bytes[1], bytes[2]]);
        }
        let mut out = Vec::new();
        JpegEncoder::new_with_quality(&mut out, 60)
            .write_image(image.as_raw(), width, height, ExtendedColorType::Rgb8)
            .expect("the noise jpeg encodes");
        out
    }

    /// The early return is the raw-size and dimension check only; the caller
    /// still clamps the delivered buffer under the byte budget (the JPEG
    /// quality search). A JPEG already inside the raw-size target but over the
    /// budget must land under it.
    #[test]
    fn an_in_target_jpeg_over_the_byte_budget_is_clamped() {
        let data = noise_jpeg(1200, 1200);
        assert!(data.len() <= DEFAULT_IMAGE_LIMITS.target_raw_size, "fixture {} bytes", data.len());
        assert!(data.len() > IMAGE_BYTE_BUDGET, "fixture {} bytes", data.len());
        let ProcessedImage::Image { bytes, media_type, dimensions } =
            process_image(&data, &DEFAULT_IMAGE_LIMITS)
        else {
            panic!("the over-budget jpeg processes");
        };
        assert!(bytes.len() <= IMAGE_BYTE_BUDGET, "{} bytes", bytes.len());
        assert_eq!(media_type, "image/jpeg");
        assert_eq!((dimensions.display_width, dimensions.display_height), (1200, 1200));
        let decoded = image::load_from_memory(&bytes).expect("the clamped jpeg decodes");
        assert_eq!(decoded.dimensions(), (1200, 1200));
    }

    #[test]
    fn an_over_budget_image_compresses_under_the_budget() {
        let data = noise(1500, 1500);
        assert!(data.len() > DEFAULT_IMAGE_LIMITS.target_raw_size);
        let ProcessedImage::Image { bytes, media_type, dimensions } =
            process_image(&data, &DEFAULT_IMAGE_LIMITS)
        else {
            panic!("the over-budget image processes");
        };
        assert!(bytes.len() <= IMAGE_BYTE_BUDGET, "{} bytes", bytes.len());
        let decoded = image::load_from_memory(&bytes).expect("the compressed jpeg decodes");
        assert_eq!(decoded.dimensions(), (1500, 1500));
        // The reported media type must be the one the bytes actually carry,
        // whichever rung of the ladder produced them.
        let encoded_format = image::guess_format(&bytes).expect("the encoded bytes carry a format");
        assert_eq!(
            media_type,
            match encoded_format {
                ImageFormat::Jpeg => "image/jpeg",
                ImageFormat::Png => "image/png",
                _ => "image/webp",
            }
        );
        assert_eq!((dimensions.display_width, dimensions.display_height), (1500, 1500));
    }

    #[test]
    fn encode_reports_encoder_failures_and_returns_valid_bytes() {
        let unsupported =
            DynamicImage::ImageLuma16(image::ImageBuffer::from_pixel(2, 2, image::Luma([7u16])));
        let error = encode(&unsupported, OutputFormat::Webp, 80)
            .expect_err("webp lossless rejects 16-bit luma");
        assert!(!error.to_string().is_empty());

        let supported = DynamicImage::ImageRgb8(RgbImage::from_pixel(2, 2, Rgb([32, 96, 160])));
        for (format, expected) in [
            (OutputFormat::Png, ImageFormat::Png),
            (OutputFormat::Jpeg, ImageFormat::Jpeg),
            (OutputFormat::Webp, ImageFormat::WebP),
        ] {
            let bytes = encode(&supported, format, 80).expect("rgb image encodes");
            assert_eq!(
                image::guess_format(&bytes).expect("encoded bytes carry a format"),
                expected
            );
        }
    }

    #[test]
    fn the_inline_shrink_fits_the_budget_or_takes_the_last_fallback() {
        let data = noise(1500, 1500);
        let (bytes, media_type) = shrink_inline_image(&data, 50_000).expect("the image shrinks");
        assert_eq!(media_type, "image/jpeg");
        assert!(bytes.len() <= 50_000, "{} bytes", bytes.len());
        let (bytes, media_type) = shrink_inline_image(&data, 10).expect("the last fallback runs");
        assert_eq!(media_type, "image/jpeg");
        assert!(!bytes.is_empty());
    }
}
