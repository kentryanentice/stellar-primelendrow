use super::{Engine, Error, Result, decode, tensor, turned};
use image::{
    RgbImage,
    imageops::{FilterType::Triangle, replace, resize},
};

mod motion;
pub(crate) use motion::ReplayWindow;
pub use motion::{Motion, Pose};

type Point = (f32, f32);
pub(super) struct Face {
    points: [Point; 5],
    rect: [f32; 4],
    confidence: f32,
}

impl Face {
    pub(super) fn on_document(&self, frame: &super::framing::Frame) -> bool {
        self.points.iter().all(|&point| frame.contains(point))
    }

    fn overlaps(&self, other: &Self) -> bool {
        let [x, y, w, h] = self.rect;
        let [a, b, c, d] = other.rect;
        let area =
            ((x + w).min(a + c) - x.max(a)).max(0.) * ((y + h).min(b + d) - y.max(b)).max(0.);
        area > 0.3 * (w * h + c * d - area)
    }

    // Signed horizontal displacement of nose from eye midpoint in eye-width units.
    fn pose(&self) -> Result<f32> {
        let [(x, y), (a, b), (nx, ny), _, _] = self.points;
        let eye = (a - x).hypot(b - y);
        if !eye.is_finite() || eye < 15. || (b - y).abs() > eye * 0.35 || a <= x {
            return Err(Error::Face);
        }
        Ok(((nx - x) * (a - x) + (ny - y) * (b - y)) / (eye * eye) - 0.5)
    }

    // Least-squares similarity transform from the SFace reference crop to the source.
    fn align(&self, img: &RgbImage) -> Result<RgbImage> {
        const REF: [Point; 5] = [
            (38.2946, 51.6963),
            (73.5318, 51.5014),
            (56.0252, 71.7366),
            (41.5493, 92.3655),
            (70.7299, 92.2041),
        ];
        let center = |p: [Point; 5]| {
            (
                p.iter().map(|v| v.0).sum::<f32>() / 5.,
                p.iter().map(|v| v.1).sum::<f32>() / 5.,
            )
        };
        let (x0, y0) = center(REF);
        let (u0, v0) = center(self.points);
        let (mut a, mut b, mut d) = (0., 0., 0.);
        for ((x, y), (u, v)) in REF.into_iter().zip(self.points) {
            let (x, y, u, v) = (x - x0, y - y0, u - u0, v - v0);
            a += x * u + y * v;
            b += x * v - y * u;
            d += x * x + y * y;
        }
        let (a, b) = (a / d, b / d);
        let mut crop = RgbImage::new(112, 112);
        for (x, y, p) in crop.enumerate_pixels_mut() {
            let (x, y) = (x as f32 - x0, y as f32 - y0);
            let (u, v) = (u0 + a * x - b * y, v0 + b * x + a * y);
            if let Some(pixel) = image::imageops::interpolate_bilinear(img, u, v) {
                *p = pixel;
            } else if (20.0..92.0).contains(&(x + x0)) && (26.0..97.0).contains(&(y + y0)) {
                return Err(Error::Face);
            }
        }
        Ok(crop)
    }
}

impl Engine {
    // YuNet exports three sets of classification, box and landmark heads.
    pub(super) fn face(&mut self, photo: &RgbImage) -> Result<Face> {
        let scale = 640. / photo.width().max(photo.height()) as f32;
        let scaled = resize(
            photo,
            (photo.width() as f32 * scale).round() as u32,
            (photo.height() as f32 * scale).round() as u32,
            Triangle,
        );
        let mut input = RgbImage::new(640, 640);
        replace(&mut input, &scaled, 0, 0);
        let out = self
            .faces
            .run(ort::inputs![tensor(&input, true, |_, v| v)?])
            .map_err(|_| Error::Configuration)?;
        let mut found = Vec::new();
        for stride in [8usize, 16, 32] {
            let side = 640 / stride;
            let head = |name: &str, n: usize| {
                let (_, v) = out
                    .get(format!("{name}_{stride}"))
                    .ok_or(Error::Configuration)?
                    .try_extract_tensor::<f32>()
                    .map_err(|_| Error::Configuration)?;
                (v.len() == side * side * n)
                    .then_some(v)
                    .ok_or(Error::Configuration)
            };
            let (cls, obj, bbox, kps) = (
                head("cls", 1)?,
                head("obj", 1)?,
                head("bbox", 4)?,
                head("kps", 10)?,
            );
            for i in 0..side * side {
                let confidence = (cls[i].clamp(0., 1.) * obj[i].clamp(0., 1.)).sqrt();
                if !confidence.is_finite() || confidence < 0.8 {
                    continue;
                }
                let (col, row, s) = ((i % side) as f32, (i / side) as f32, stride as f32 / scale);
                let (w, h) = (bbox[i * 4 + 2].exp() * s, bbox[i * 4 + 3].exp() * s);
                let rect = [
                    (bbox[i * 4] + col) * s - w / 2.,
                    (bbox[i * 4 + 1] + row) * s - h / 2.,
                    w,
                    h,
                ];
                let points = std::array::from_fn(|k| {
                    (
                        (kps[i * 10 + 2 * k] + col) * s,
                        (kps[i * 10 + 2 * k + 1] + row) * s,
                    )
                });
                found.push(Face {
                    points,
                    rect,
                    confidence,
                });
            }
        }
        found.sort_by(|a, b| b.confidence.total_cmp(&a.confidence));
        let mut candidates = found.into_iter();
        let best = candidates.next().ok_or(Error::NoFace)?;
        if best.confidence < 0.9 || candidates.any(|f| !f.overlaps(&best)) {
            return Err(Error::Face);
        }
        best.pose()?;
        Ok(best)
    }

    pub(super) fn encode(&mut self, img: &RgbImage) -> Result<Vec<f32>> {
        let out = self
            .encoder
            .run(ort::inputs![tensor(img, false, |_, v| v)?])
            .map_err(|_| Error::Configuration)?;
        let (_, features) = out[0]
            .try_extract_tensor::<f32>()
            .map_err(|_| Error::Configuration)?;
        let norm = features.iter().map(|v| v * v).sum::<f32>().sqrt();
        if features.len() != 128 || !norm.is_finite() || norm <= 0. {
            return Err(Error::Face);
        }
        Ok(features.iter().map(|f| f / norm).collect())
    }

    /// Local motion, similarity and presentation checks. Still images alone
    /// cannot prove capture provenance or the authenticity of an issuer.
    /// `turns` is what the scan of the same document returned.
    pub fn compare(
        &mut self,
        document: &[u8],
        turns: u8,
        frames: &[Vec<u8>; 3],
        challenge: Challenge,
        threshold: f32,
    ) -> Result<()> {
        if !(0.363..1.).contains(&threshold) {
            return Err(Error::Configuration);
        }
        let mut photo = decode(document, true)?;
        if turns > 0 {
            photo = turned(&photo, turns);
        }
        let portrait = self.face(&photo)?.align(&photo)?;
        let id = self.encode(&portrait)?;
        let mut poses = [0.; 3];
        let mut samples = Vec::with_capacity(frames.len());
        let mut dimensions = None;
        for (i, bytes) in frames.iter().enumerate() {
            if frames[..i].contains(bytes) || bytes == document {
                return Err(Error::Motion);
            }
            let img = decode(bytes, false)?;
            if dimensions
                .replace(img.dimensions())
                .is_some_and(|d| d != img.dimensions())
            {
                return Err(Error::Motion);
            }
            let face = self.face(&img)?;
            if face.rect[2] < img.width() as f32 * 0.18 {
                return Err(Error::Face);
            }
            poses[i] = face.pose()?;
            self.check_presentation(&img, face.rect)?;
            let sample = self.encode(&face.align(&img)?)?;
            compare_embedding(&id, &sample, &samples, threshold)?;
            samples.push(sample);
        }
        challenge.check(poses)
    }
}

fn compare_embedding(id: &[f32], sample: &[f32], prior: &[Vec<f32>], threshold: f32) -> Result<()> {
    let matches = |a: &[f32]| {
        a.len() == sample.len()
            && a.iter().zip(sample).map(|(x, y)| x * y).sum::<f32>() >= threshold
    };
    if !prior.iter().all(|a| matches(a)) {
        return Err(Error::FaceInconsistent);
    }
    if !matches(id) {
        return Err(Error::FaceMismatch);
    }
    Ok(())
}

/// Server-assigned poses in capture order. The signed app retains its v1 protocol.
#[derive(Clone, Copy)]
pub enum Challenge {
    Browser { left_first: bool },
    Signed { turn_left: bool },
}

impl Challenge {
    pub fn poses(self) -> [&'static str; 3] {
        match self {
            Self::Browser { left_first: true } => ["left", "right", "front"],
            Self::Browser { left_first: false } => ["right", "left", "front"],
            Self::Signed { turn_left } => {
                ["front", if turn_left { "left" } else { "right" }, "front"]
            }
        }
    }

    // On the unmirrored source a turn to the user's left moves the nose right.
    fn check(self, poses: [f32; 3]) -> Result<()> {
        for (pose, expected) in poses.into_iter().zip(self.poses()) {
            if !pose.is_finite() {
                return Err(Error::Motion);
            }
            let ok = match expected {
                "front" => pose.abs() <= 0.13,
                "left" => pose >= 0.20 && pose - poses[2] >= 0.17,
                "right" => pose <= -0.20 && poses[2] - pose >= 0.17,
                _ => false,
            };
            if !ok {
                return Err(Error::Motion);
            }
        }
        if let Self::Signed { turn_left } = self {
            let direction = if turn_left { 1. } else { -1. };
            if (poses[1] - poses[0]) * direction < 0.17 {
                return Err(Error::Motion);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compare_distinguishes_mismatch_from_inconsistent_captures() {
        let id = [1., 0.];
        let other = [0., 1.];
        assert_eq!(compare_embedding(&id, &id, &[], 0.5), Ok(()));
        assert_eq!(
            compare_embedding(&id, &other, &[], 0.5),
            Err(Error::FaceMismatch)
        );
        assert_eq!(
            compare_embedding(&id, &id, &[other.to_vec()], 0.5),
            Err(Error::FaceInconsistent)
        );
    }

    #[test]
    fn browser_requires_both_assigned_turns_then_a_front_view() {
        for left_first in [true, false] {
            let plan = Challenge::Browser { left_first };
            let first = if left_first { 0.27 } else { -0.27 };
            assert!(plan.check([first, -first, 0.]).is_ok());
            for wrong in [
                [-first, first, 0.],
                [first, first, 0.],
                [0., first, 0.],
                [first, -first, first],
                [0.; 3],
                [first, f32::NAN, 0.],
                [f32::INFINITY, -first, 0.],
                [0.21, -0.23, 0.12],
            ] {
                assert_eq!(plan.check(wrong), Err(Error::Motion));
            }
        }
    }

    #[test]
    fn signed_challenge_requires_correct_turn_and_return() {
        for turn_left in [true, false] {
            let plan = Challenge::Signed { turn_left };
            let turn = if turn_left { 0.25 } else { -0.25 };
            assert!(plan.check([0., turn, 0.]).is_ok());
            for p in [
                [0., 0., 0.],
                [0., -turn, 0.],
                [0., turn, turn],
                [turn, -turn, 0.],
                [turn * 0.5, turn, 0.],
            ] {
                assert_eq!(plan.check(p), Err(Error::Motion));
            }
        }
    }
}
