//! Reproducible camera stress checks. Keep pixels and field values in memory.
use chrono::NaiveDate;
use image::{
    DynamicImage, ImageDecoder, ImageReader, Rgb, RgbImage, codecs::jpeg::JpegEncoder, imageops,
};
use lr_kyc_engine::{Engine, Error, Identity};
use std::io::Cursor;

// Width, blur sigma, light level and whether to include a margin.
const CASES: [(u32, f32, f32, bool); 15] = [
    (1160, 0.8, 0.70, true),
    (925, 1.1, 0.72, true),
    (1050, 0.9, 0.55, true),
    (940, 0.8, 0.70, false),
    (820, 0.85, 0.75, false),
    (1120, 1.2, 0.59, false),
    (810, 0.7, 0.50, true),
    (1010, 0.9, 0.70, true),
    (940, 1.4, 0.70, false),
    (1100, 1.85, 0.70, true),
    (1020, 1.55, 0.72, true),
    (875, 1.5, 0.66, false),
    (960, 1.65, 0.62, false),
    (900, 1.3, 0.85, true),
    (945, 1.85, 0.78, true),
];

// Called only after the engine has checked the same bytes and size limits.
fn upright(bytes: &[u8]) -> image::ImageResult<RgbImage> {
    let mut decoder = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()?
        .into_decoder()?;
    let orientation = decoder.orientation()?;
    let mut photo = DynamicImage::from_decoder(decoder)?;
    photo.apply_orientation(orientation);
    Ok(photo.into_rgb8())
}

pub(super) fn check(
    engine: &mut Engine,
    bytes: &[u8],
    reference: (Identity, bool, u8),
    today: NaiveDate,
) -> bool {
    let Ok(photo) = upright(bytes) else {
        eprintln!("Cannot decode reference");
        return false;
    };
    if photo.height() > photo.width() {
        eprintln!("Use a landscape crop of the ID for camera checks");
        return false;
    }
    let (mut matched, mut rejected, mut different) = (0, 0, 0);
    for (width, blur, light, margin) in CASES {
        let height = (width as f32 * photo.height() as f32 / photo.width() as f32) as u32;
        let mut card = imageops::resize(&photo, width, height, imageops::FilterType::Triangle);
        for (x, y, p) in card.enumerate_pixels_mut() {
            let shade = light + 0.16 * x as f32 / width as f32 - 0.09 * y as f32 / height as f32;
            for (c, tint) in p.0.iter_mut().zip([1.03, 0.96, 0.82]) {
                *c = (*c as f32 * shade * tint + 14.) as u8;
            }
        }
        let card = imageops::blur(&card, blur);
        let scene = if margin {
            let mut scene =
                RgbImage::from_pixel(width * 112 / 100, height * 127 / 100, Rgb([145, 109, 90]));
            imageops::replace(
                &mut scene,
                &card,
                i64::from(width * 6 / 100),
                i64::from(height * 14 / 100),
            );
            scene
        } else {
            card
        };
        let mut jpeg = Vec::new();
        if JpegEncoder::new_with_quality(&mut jpeg, 95)
            .encode_image(&scene)
            .is_err()
        {
            eprintln!("Cannot encode test frame");
            return false;
        }
        match engine.scan_with_source(&jpeg, today) {
            Ok(result) if result == reference => matched += 1,
            Ok(_) => different += 1,
            Err(Error::Rejected(_)) => rejected += 1,
            Err(_) => {
                eprintln!("Camera check failed to run");
                return false;
            }
        }
    }
    println!("   {matched} matched, {different} different, {rejected} rejected");
    matched > 0 && different == 0
}
