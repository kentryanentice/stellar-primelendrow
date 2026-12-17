//! Independent, bounded document detection. No client geometry is accepted.
use image::{
    RgbImage,
    imageops::{FilterType::Triangle, interpolate_bilinear, resize},
};

type Point = (f32, f32);
const RAYS: usize = 64;

struct Edge {
    slope: f32,
    offset: f32,
    support: f32,
}

// Probe from the outside. A deterministic sample of pairs locates the
// dominant edge, then least squares refines it using only supporting points.
fn edge(gray: &[i32], w: usize, h: usize, vertical: bool, far: bool) -> Option<Edge> {
    let (span, depth) = if vertical { (h, w) } else { (w, h) };
    let mut points = Vec::with_capacity(RAYS);
    for i in 0..RAYS {
        let x = (2 * i + 1) * span / (2 * RAYS);
        let at = |j: usize| {
            let y = if far { depth - 1 - j } else { j };
            gray[if vertical { x * w + y } else { y * w + x }]
        };
        if let Some(j) =
            (2..depth / 2).find(|&j| (at(j) + at(j + 1) - at(j - 1) - at(j - 2)).abs() >= 50)
        {
            points.push((x as f32, if far { depth - j } else { j } as f32));
        }
    }

    let mut best = Vec::new();
    for i in (0..points.len()).step_by(3) {
        let (x, y) = points[i];
        for j in (i + 6..points.len()).step_by(3) {
            let slope = (points[j].1 - y) / (points[j].0 - x);
            if slope.abs() > 0.45 {
                continue;
            }
            let inliers: Vec<_> = points
                .iter()
                .copied()
                .filter(|(a, b)| (y + (a - x) * slope - b).abs() <= 2.)
                .collect();
            if inliers.len() > best.len() {
                best = inliers;
            }
        }
    }
    if best.len() < 10 {
        return None;
    }
    let n = best.len() as f32;
    let x = best.iter().map(|p| p.0).sum::<f32>() / n;
    let y = best.iter().map(|p| p.1).sum::<f32>() / n;
    let slope = best.iter().map(|p| (p.0 - x) * (p.1 - y)).sum::<f32>()
        / best.iter().map(|p| (p.0 - x).powi(2)).sum::<f32>();
    Some(Edge {
        slope,
        offset: y - slope * x,
        support: n * span as f32 / RAYS as f32,
    })
}

fn sub(a: Point, b: Point) -> Point {
    (a.0 - b.0, a.1 - b.1)
}
fn cross(a: Point, b: Point) -> f32 {
    a.0 * b.1 - a.1 * b.0
}
fn lengths(q: &[Point; 4]) -> [f32; 4] {
    std::array::from_fn(|i| {
        let (x, y) = sub(q[i], q[(i + 1) % 4]);
        x.hypot(y)
    })
}

pub(super) struct Frame {
    corners: [Point; 4],
    width: f32,
    height: f32,
}

pub(super) fn detect(photo: &RgbImage) -> Option<Frame> {
    let scale = 480. / photo.width().max(photo.height()) as f32;
    let w = (photo.width() as f32 * scale).round() as usize;
    let h = (photo.height() as f32 * scale).round() as usize;
    if w.min(h) < 100 {
        return None;
    }
    let preview = resize(photo, w as u32, h as u32, Triangle);
    let gray: Vec<_> = preview
        .pixels()
        .map(|p| (3 * p[0] as i32 + 6 * p[1] as i32 + p[2] as i32) / 10)
        .collect();
    let left = edge(&gray, w, h, true, false)?;
    let right = edge(&gray, w, h, true, true)?;
    let top = edge(&gray, w, h, false, false)?;
    let bottom = edge(&gray, w, h, false, true)?;
    let meet = |v: &Edge, u: &Edge| {
        let x = (v.offset + v.slope * u.offset) / (1. - v.slope * u.slope);
        (x, u.offset + u.slope * x)
    };
    let q = [
        meet(&left, &top),
        meet(&right, &top),
        meet(&right, &bottom),
        meet(&left, &bottom),
    ];
    if q.iter()
        .any(|&(x, y)| !(2. ..=w as f32 - 2.).contains(&x) || !(2. ..=h as f32 - 2.).contains(&y))
    {
        return None;
    }
    let [a, b, c, d] = q;
    let lens = lengths(&q);
    let aspect = (lens[0] + lens[2]) / (lens[1] + lens[3]);
    if a.0 >= b.0 || d.0 >= c.0 || a.1 >= d.1 || b.1 >= c.1 || !(1.12..=2.05).contains(&aspect) {
        return None;
    }
    for (i, side) in [top, right, bottom, left].iter().enumerate() {
        if lens[i] < 40. || lens[i] > 1.35 * lens[(i + 2) % 4] || side.support < 0.55 * lens[i] {
            return None;
        }
    }
    let corners = q.map(|(x, y)| {
        (
            x * photo.width() as f32 / w as f32,
            y * photo.height() as f32 / h as f32,
        )
    });
    let [top, right, bottom, left] = lengths(&corners);
    Some(Frame {
        corners,
        width: (top + bottom) / 2.,
        height: (right + left) / 2.,
    })
}

impl Frame {
    pub(super) fn contains(&self, p: Point) -> bool {
        self.corners
            .iter()
            .enumerate()
            .all(|(i, &a)| cross(sub(self.corners[(i + 1) % 4], a), sub(p, a)) >= 0.)
    }

    pub(super) fn large_enough(&self) -> bool {
        self.width >= 600. && self.height >= 300.
    }

    // Inverse projective warp from the unit square into the original image.
    // Sample at native density (bounded for large uploads), never enlarge a tiny ID.
    pub(super) fn rectify(&self, photo: &RgbImage) -> Option<RgbImage> {
        if !self.large_enough() {
            return None;
        }
        let [p, q, r, s] = self.corners;
        let (a, b) = (sub(q, r), sub(s, r));
        let delta = sub(sub(p, q), b);
        let det = cross(a, b);
        if det.abs() < 1. {
            return None;
        }
        let g = cross(delta, b) / det;
        let h = cross(a, delta) / det;
        if 1. + g.min(0.) + h.min(0.) < 0.4 {
            return None;
        }
        let scale = (2400. / self.width).min(1.);
        let w = (self.width * scale).round() as u32;
        let height = (self.height * scale).round() as u32;
        let mut result = RgbImage::new(w, height);
        for (x, y, pixel) in result.enumerate_pixels_mut() {
            let u = (x as f32 + 0.5) / w as f32;
            let v = (y as f32 + 0.5) / height as f32;
            let z = 1. + g * u + h * v;
            let (du, dv) = (u * (1. + g) / z, v * (1. + h) / z);
            let sx = p.0 + du * (q.0 - p.0) + dv * (s.0 - p.0);
            let sy = p.1 + du * (q.1 - p.1) + dv * (s.1 - p.1);
            *pixel = interpolate_bilinear(photo, sx, sy)?;
        }
        Some(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    #[test]
    fn finds_and_straightens_a_skewed_card_with_padding() {
        let corners = [(139., 80.), (1040., 135.), (980., 690.), (175., 630.)];
        let shape = Frame {
            corners,
            width: 855.,
            height: 550.,
        };
        let photo = RgbImage::from_fn(1200, 800, |x, y| {
            if !shape.contains((x as f32, y as f32)) {
                return Rgb([36; 3]);
            }
            if x < 400 && y < 220 {
                return Rgb([200, 120, 100]);
            }
            if x > 760 && y > 560 {
                return Rgb([110, 155, 220]);
            }
            Rgb([220; 3])
        });
        let found = detect(&photo).unwrap();
        for (observed, expected) in found.corners.into_iter().zip(corners) {
            let (dx, dy) = sub(observed, expected);
            assert!(dx.hypot(dy) < 10.);
        }
        assert!(found.contains((320., 245.)));
        assert!(!found.contains((40., 200.)));
        let image = found.rectify(&photo).unwrap();
        let (w, h) = image.dimensions();
        assert!((840..870).contains(&w) && (540..570).contains(&h));
        assert_eq!(image.get_pixel(50, 50), &Rgb([200, 120, 100]));
        assert_eq!(image.get_pixel(w - 50, h - 50), &Rgb([110, 155, 220]));
        for (x, y) in [(10, h / 2), (w - 10, h / 2), (w / 2, 10), (w / 2, h - 10)] {
            assert_eq!(image.get_pixel(x, y), &Rgb([220; 3]));
        }
    }

    #[test]
    fn refuses_missing_corners_and_does_not_enlarge_small_cards() {
        let make = |x0, x1| {
            RgbImage::from_fn(1000, 700, |x, y| {
                if (x0..x1).contains(&x) && (180..520).contains(&y) {
                    Rgb([225; 3])
                } else {
                    Rgb([15; 3])
                }
            })
        };
        assert!(detect(&RgbImage::new(1000, 700)).is_none());
        assert!(detect(&make(0, 590)).is_none());
        let small = make(240, 760);
        let frame = detect(&small).unwrap();
        assert!(frame.rectify(&small).is_none());
    }
}
