//! MiniFASNet inference follows the upstream Silent-Face-Anti-Spoofing
//! convention: contextual crops, BGR pixels in 0..255, live class at index 1.
//! https://github.com/minivision-ai/Silent-Face-Anti-Spoofing
use super::{Engine, Error, Result, tensor};
use image::{RgbImage, imageops::interpolate_bilinear};

// Keep the surroundings of the face. Aligning to just the eyes and mouth
// here would discard the context these classifiers were trained to use.
fn contextual_crop(image: &RgbImage, rect: [f32; 4], scale: f32) -> Result<RgbImage> {
    let [x, y, width, height] = rect;
    let (w, h) = (image.width() as f32, image.height() as f32);
    if !rect.iter().all(|n| n.is_finite())
        || width < 48.
        || height < 48.
        || x < 0.
        || y < 0.
        || x + width > w
        || y + height > h
    {
        return Err(Error::Presentation);
    }
    let factor = scale.min((w - 1.) / width).min((h - 1.) / height);
    let (cw, ch) = (width * factor, height * factor);
    let left = (x + (width - cw) * 0.5).clamp(0., w - cw);
    let top = (y + (height - ch) * 0.5).clamp(0., h - ch);
    let mut crop = RgbImage::new(80, 80);
    for (i, j, pixel) in crop.enumerate_pixels_mut() {
        let u = left + (i as f32 + 0.5) * cw / 80. - 0.5;
        let v = top + (j as f32 + 0.5) * ch / 80. - 0.5;
        *pixel = interpolate_bilinear(image, u.clamp(0., w - 1.), v.clamp(0., h - 1.))
            .ok_or(Error::Presentation)?;
    }
    Ok(crop)
}

fn live_probability(logits: &[f32]) -> Result<f32> {
    if logits.len() != 3 || !logits.iter().all(|v| v.is_finite()) {
        return Err(Error::Configuration);
    }
    let max = logits.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let sum: f32 = logits.iter().map(|v| (v - max).exp()).sum();
    Ok((logits[1] - max).exp() / sum)
}

impl Engine {
    pub(super) fn presentation_scores(
        &mut self,
        img: &RgbImage,
        rect: [f32; 4],
    ) -> Result<[f32; 2]> {
        let mut scores = [0.; 2];
        for ((model, scale), score) in self
            .presentation
            .iter_mut()
            .zip([2.7, 4.0])
            .zip(&mut scores)
        {
            let crop = contextual_crop(img, rect, scale)?;
            let input = tensor(&crop, true, |_, v| v)?;
            let output = model
                .run(ort::inputs![input])
                .map_err(|_| Error::Configuration)?;
            let (_, logits) = output[0]
                .try_extract_tensor::<f32>()
                .map_err(|_| Error::Configuration)?;
            *score = live_probability(logits)?;
        }
        Ok(scores)
    }

    pub(super) fn check_presentation(&mut self, img: &RgbImage, rect: [f32; 4]) -> Result<()> {
        let scores = self.presentation_scores(img, rect)?;
        // Require a majority of the probability mass on the live class in
        // each model. A high score cannot override a rejection from the other.
        if scores.iter().all(|p| *p > 0.5) {
            Ok(())
        } else {
            Err(Error::Presentation)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_malformed_outputs_and_unusable_faces() {
        for v in [
            &[0.0, f32::NAN, 0.0][..],
            &[0., 1.],
            &[1., f32::INFINITY, 0.],
        ] {
            assert_eq!(live_probability(v), Err(Error::Configuration));
        }
        assert!(live_probability(&[0., 1000., 0.]).unwrap() > 0.99);
        assert!(live_probability(&[2., 1., 2.]).unwrap() < 0.5);
        let img = RgbImage::new(320, 480);
        for rect in [
            [0., 0., 300., 0.],
            [0., 0., f32::NAN, 100.],
            [220., 0., 120., 160.],
        ] {
            assert!(contextual_crop(&img, rect, 2.7).is_err())
        }
        assert_eq!(
            contextual_crop(&img, [0., 0., 140., 160.], 4.)
                .unwrap()
                .dimensions(),
            (80, 80)
        );
    }
}
