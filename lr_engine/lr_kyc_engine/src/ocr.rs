use super::{Engine, Error, Result, tensor};
use image::{
    Rgb, RgbImage,
    imageops::{FilterType::Triangle, interpolate_bilinear, resize},
};
use ort::session::Session;

pub(super) struct Line {
    pub text: String,
    // Coordinates in the same detector space, independent of upload resolution.
    pub x: usize,
    pub y: usize,
    pub height: usize,
    pub width: usize,
    pub confidence: f32,
}

#[derive(Clone, Copy)]
struct Region {
    left: usize,
    right: usize,
    center_y: f32,
    height: usize,
    slope: f32,
}

// Fit a baseline to the foreground pixels, then measure the height across it.
// A horizontal bounding box around a sloping line includes other rows.
fn fit(component: &[usize], stride: usize, left: usize, right: usize) -> Region {
    let (mut sx, mut sy, mut sxx, mut sxy) = (0., 0., 0., 0.);
    for &i in component {
        let (x, y) = ((i % stride) as f64, (i / stride) as f64);
        sx += x;
        sy += y;
        sxx += x * x;
        sxy += x * y;
    }
    let n = component.len() as f64;
    let slope = ((n * sxy - sx * sy) / (n * sxx - sx * sx).max(1.)) as f32;
    let slope = if slope.abs() < 0.015 || slope.abs() > 0.3 {
        0.
    } else {
        slope
    };
    let mid = (left + right - 1) as f32 / 2.;
    let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
    for &i in component {
        let y = (i / stride) as f32 - slope * ((i % stride) as f32 - mid);
        lo = lo.min(y);
        hi = hi.max(y);
    }
    Region {
        left,
        right,
        center_y: (lo + hi + 1.) * 0.5,
        height: (hi - lo + 1.).round() as usize,
        slope,
    }
}

fn regions(prob: &[f32], w: usize, h: usize) -> Result<Vec<Region>> {
    if prob.len() != w * h {
        return Err(Error::Configuration);
    }
    let mut mask: Vec<_> = prob.iter().map(|&p| p >= 0.30).collect();
    let mut regions = Vec::new();
    let mut stack = Vec::new();
    let mut component = Vec::new();
    for index in 0..mask.len() {
        if !std::mem::take(&mut mask[index]) {
            continue;
        }
        stack.push(index);
        component.clear();
        let (mut left, mut right, mut top, mut bottom) = (w, 0, h, 0);
        let (mut count, mut sum) = (0, 0.);
        while let Some(i) = stack.pop() {
            component.push(i);
            let (x, y) = (i % w, i / w);
            left = left.min(x);
            right = right.max(x + 1);
            top = top.min(y);
            bottom = bottom.max(y + 1);
            count += 1;
            sum += prob[i];
            for ny in y.saturating_sub(1)..=(y + 1).min(h - 1) {
                for nx in x.saturating_sub(1)..=(x + 1).min(w - 1) {
                    if std::mem::take(&mut mask[ny * w + nx]) {
                        stack.push(ny * w + nx)
                    }
                }
            }
        }
        if count >= 12 && sum >= 0.5 * count as f32 && right - left >= bottom - top {
            if regions.len() >= 80 {
                return Err(Error::Document);
            }
            regions.push(fit(&component, w, left, right));
        }
    }
    regions.sort_by_key(|r| (r.center_y as usize, r.left));
    Ok(regions)
}

// Suppress light security patterns on a second pass without changing the
// source used for face matching, evidence binding, or the first OCR pass.
fn contrast(p: &mut Rgb<u8>) {
    let [r, g, b] = p.0;
    let gray = (r as i32 + 2 * g as i32 + b as i32) / 4;
    *p = Rgb([((gray - 60) * 255 / 105).clamp(0, 255) as u8; 3]);
}

// Estimate the local paper brightness on a coarse grid. This removes slow
// illumination changes without a fixed threshold that erases light print.
fn level(crop: &RgbImage) -> RgbImage {
    let (w, h) = crop.dimensions();
    let gray = image::imageops::grayscale(crop);
    let coarse = resize(&gray, (w / 48).clamp(3, 24), (h / 48).clamp(2, 8), Triangle);
    let background = resize(&coarse, w, h, Triangle);
    RgbImage::from_fn(w, h, |x, y| {
        let light = i32::from(background.get_pixel(x, y)[0]).max(64);
        let ink = light - i32::from(gray.get_pixel(x, y)[0]);
        Rgb([(232 - 360 * ink / light).clamp(0, 255) as u8; 3])
    })
}

fn rectify(photo: &RgbImage, r: &Region, w: usize, h: usize, enhanced: bool) -> RgbImage {
    let pad = (r.height as f32 * 0.75).max(2.);
    let ch = r.height as f32 + 2. * pad;
    let cw = (r.right - r.left) as f32 + 2. * pad;
    let output_width = (48. * cw / ch).ceil().clamp(16., 960.) as u32;
    let mid = (r.left + r.right) as f32 * 0.5;
    let sx = photo.width() as f32 / w as f32;
    let sy = photo.height() as f32 / h as f32;
    RgbImage::from_fn(output_width, 48, |x, y| {
        let dx = ((x as f32 + 0.5) / output_width as f32 - 0.5) * cw;
        let dy = ((y as f32 + 0.5) / 48. - 0.5) * ch;
        let u = (mid + dx - r.slope * dy) * sx - 0.5;
        let v = (r.center_y + dy + r.slope * dx) * sy - 0.5;
        let mut p = interpolate_bilinear(photo, u, v).unwrap_or(Rgb([255; 3]));
        if enhanced {
            contrast(&mut p);
        }
        p
    })
}

// An MRZ row can break into fragments at repeated filler characters.
// Reconstruct its baseline from the detector, then read the original pixels.
// Never insert fillers, guess digits, or search for a checksum that passes.
// The one correction is in document::digit_cells, for cells that hold only digits.
fn passport_strips(
    regions: &[Region],
    w: usize,
    h: usize,
    slope: f32,
    mrz_only: bool,
) -> Vec<Region> {
    let mut strips = Vec::new();
    let mid = |r: &Region| (r.left + r.right) as f32 * 0.5;
    for r in regions {
        if (!mrz_only && r.center_y < h as f32 * 0.62) || r.left > w / 4 || r.right - r.left < w / 7
        {
            continue;
        }
        let Some(end) = regions
            .iter()
            .filter(|q| {
                q.right >= r.right
                    && ((q.center_y - r.center_y) - slope * (mid(q) - mid(r))).abs()
                        < r.height as f32
                    && q.height.abs_diff(r.height) <= r.height / 2
            })
            .max_by_key(|q| q.right)
        else {
            continue;
        };
        let width = end.right - r.left;
        if width < w * 2 / 3 {
            continue;
        }
        let m = if mid(end) > mid(r) + 10. {
            (end.center_y - r.center_y) / (mid(end) - mid(r))
        } else {
            r.slope
        };
        if m.abs() > 0.3 {
            continue;
        }
        strips.push(Region {
            left: r.left,
            right: end.right,
            center_y: r.center_y + m * ((r.left + end.right) as f32 * 0.5 - mid(r)),
            height: r.height,
            slope: m,
        });
        if strips.len() == 4 {
            break;
        }
    }
    strips
}

fn mrz_text(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_ascii_whitespace())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

impl Engine {
    fn read_mrz(
        &mut self,
        photo: &RgbImage,
        r: Region,
        w: usize,
        h: usize,
    ) -> Result<Option<Line>> {
        // TD3 uses a fixed 44-character pitch. The outermost strokes
        // are slightly inside the first and last cells.
        let pitch = (r.right - r.left) as f32 / 43.25;
        let center = (r.left + r.right) as f32 / 2.;
        let mut read =
            |a: usize, b: usize, height: f32, inset: f32| -> Result<Option<(String, f32)>> {
                let coord = |i: usize| center + (i as f32 - 22.) * pitch;
                let region = Region {
                    left: (coord(a) + inset * pitch).round().max(0.) as usize,
                    right: (coord(b) - inset * pitch).round().min(w as f32) as usize,
                    height: (height * pitch).round().max(4.) as usize,
                    center_y: r.center_y + r.slope * ((coord(a) + coord(b)) / 2. - center),
                    slope: r.slope,
                };
                if region.right <= region.left {
                    return Ok(None);
                }
                let crop = rectify(photo, &region, w, h, false);
                let (s, c) = recognize(&mut self.reader, &self.alphabet, &crop)?;
                let text = mrz_text(&s);
                Ok((text.len() == b - a
                    && c >= 0.82
                    && text
                        .bytes()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'<'))
                .then_some((text, c)))
            };
        let line = |text, confidence| {
            Some(Line {
                text,
                confidence,
                x: r.left,
                y: r.center_y as usize,
                width: r.right - r.left,
                height: r.height,
            })
        };
        for scale in [0.57, 0.62, 0.47] {
            if let Some((s, c)) = read(0, 44, scale, 0.14)?
                && (s.starts_with("PPPHL") || s.starts_with("P<PHL"))
            {
                return Ok(line(s, c));
            }
        }
        // The optional-data field and the last two checks often have
        // much lighter ink. Read them independently of the first 28 cells.
        for (scale, pad) in [(0.72, 0.38), (0.62, 0.38), (0.8, 0.1)] {
            let Some((head, c)) = read(0, 28, scale, pad)? else {
                continue;
            };
            if head.starts_with("PPPHL") || head.starts_with("P<PHL") {
                if let Some((tail, d)) = read(28, 44, 0.87, 0.)? {
                    return Ok(line(head + &tail, c.min(d)));
                }
                continue;
            }
            if &head[10..13] != "PHL" {
                continue;
            }
            let Some((data, d)) = read(28, 42, 0.87, 0.)? else {
                continue;
            };
            let Some((checks, e)) = read(42, 44, 0.62, 0.)? else {
                continue;
            };
            return Ok(line(format!("{head}{data}{checks}"), c.min(d).min(e)));
        }
        Ok(None)
    }

    pub(super) fn read(&mut self, photo: &RgbImage) -> Result<Vec<Line>> {
        self.read_pass(photo, false)
    }
    pub(super) fn read_pass(&mut self, photo: &RgbImage, enhanced: bool) -> Result<Vec<Line>> {
        self.read_at(photo, enhanced, 960, false)
    }

    // A different detector grid changes the line boxes and the padding around
    // each rectified crop. Both reads still sample the original pixels.
    pub(super) fn retry_paper(&mut self, photo: &RgbImage) -> Result<(Vec<Line>, Vec<Line>)> {
        let normal = self.read_at(photo, false, 832, false)?;
        let enhanced = self.read_at(photo, true, 832, false)?;
        Ok((normal, enhanced))
    }

    pub(super) fn read_window(
        &mut self,
        crop: &RgbImage,
        leveled: bool,
        mrz: bool,
    ) -> Result<Vec<Line>> {
        // A field gets its own detector grid. Keep the recognition samples
        // at the source resolution even when the detector uses fewer pixels.
        if leveled {
            self.read_at(&level(crop), false, 832, mrz)
        } else {
            self.read_at(crop, false, 1024, mrz)
        }
    }

    fn read_at(
        &mut self,
        photo: &RgbImage,
        enhanced: bool,
        long_side: u32,
        mrz_only: bool,
    ) -> Result<Vec<Line>> {
        let (width, height) = photo.dimensions();
        let scale = (long_side as f32 / width.max(height) as f32).min(2.);
        let size = |d: u32| ((d as f32 * scale / 32.).round() as usize).max(1) * 32;
        let (w, h) = (size(width), size(height));
        let mut detector_input = resize(photo, w as u32, h as u32, Triangle);
        if enhanced {
            detector_input.pixels_mut().for_each(contrast);
        }
        let input = tensor(&detector_input, false, |c, v| {
            (v / 255. - [0.485, 0.456, 0.406][c]) / [0.229, 0.224, 0.225][c]
        })?;
        let out = self
            .detector
            .run(ort::inputs![input])
            .map_err(|_| Error::Configuration)?;
        let (_, map) = out[0]
            .try_extract_tensor::<f32>()
            .map_err(|_| Error::Configuration)?;
        let mut lines = Vec::new();
        let regions = regions(map, w, h)?;
        drop(out);
        let mut slopes: Vec<_> = regions
            .iter()
            .filter(|r| r.right - r.left > r.height * 6)
            .map(|r| r.slope)
            .collect();
        slopes.sort_by(f32::total_cmp);
        let slope = if slopes.len() >= 3 {
            slopes[slopes.len() / 2]
        } else {
            0.
        };
        let mut retries = 0;
        let strips = passport_strips(&regions, w, h, slope, mrz_only);
        for r in regions {
            let scaled = rectify(photo, &r, w, h, enhanced);
            let (mut text, mut confidence) = recognize(&mut self.reader, &self.alphabet, &scaled)?;
            // Narrow spacing can merge punctuation, especially in names and
            // month dates. Re-read ambiguous lines at a different aspect ratio.
            // Never overwrite a complete number or date with another reading.
            if retries < 8
                && text.len() <= 28
                && text.len() >= 5
                && !text.contains('<')
                && (confidence < 0.82
                    || (text.contains(',')
                        && text.bytes().filter(u8::is_ascii_digit).count() >= 4
                        && !crate::document::numeric_shape(&text.to_ascii_uppercase())))
            {
                let crop = resize(&scaled, (scaled.width() * 78 / 100).max(16), 48, Triangle);
                let (candidate, score) = recognize(&mut self.reader, &self.alphabet, &crop)?;
                retries += 1;
                let letters = |s: &str| {
                    s.chars()
                        .filter(char::is_ascii_alphanumeric)
                        .collect::<String>()
                        .to_ascii_uppercase()
                };
                let only_punctuation = confidence < 0.82 && letters(&text) == letters(&candidate);
                if score >= 0.82
                    && (only_punctuation
                        || crate::document::numeric_shape(&candidate.to_ascii_uppercase()))
                {
                    text = candidate;
                    confidence = score;
                }
            }
            // A narrow detector box can clip the first/last digits. Give
            // number and calendar fields more context in a bounded retry.
            if retries < 8
                && text.len() <= 28
                && !text.contains('<')
                && text.bytes().filter(|c| c.is_ascii_digit()).count() >= 4
                && (confidence < 0.82
                    || !crate::document::numeric_shape(&text.to_ascii_uppercase()))
            {
                for scale in [1.4, 1.8, 0.8] {
                    if retries >= 8 {
                        break;
                    }
                    let wide = Region {
                        height: ((r.height as f32 * scale).round() as usize).max(6),
                        ..r
                    };
                    let crop = rectify(photo, &wide, w, h, enhanced);
                    let (candidate, score) = recognize(&mut self.reader, &self.alphabet, &crop)?;
                    retries += 1;
                    if score >= 0.82
                        && crate::document::numeric_shape(&candidate.to_ascii_uppercase())
                    {
                        text = candidate;
                        confidence = score;
                        break;
                    }
                }
            }
            if !text.trim().is_empty() && confidence >= 0.70 {
                lines.push(Line {
                    text: text.trim().to_uppercase(),
                    x: r.left,
                    y: (r.center_y - slope * ((r.left + r.right) as f32 * 0.5 - w as f32 * 0.5))
                        .max(0.) as usize,
                    height: r.height,
                    width: r.right - r.left,
                    confidence,
                });
            }
        }
        if mrz_only
            || !enhanced
                && lines.iter().any(|l| {
                    l.text.contains("PASSPORT")
                        || l.text.contains("PASAPORTE")
                        || l.text.contains("PHL") && l.text.contains('<')
                })
        {
            for r in strips {
                if lines.iter().any(|l| {
                    l.text.len() == 44
                        && l.text.contains('<')
                        && l.confidence >= 0.82
                        && l.y.abs_diff(r.center_y as usize) <= r.height
                }) {
                    continue;
                }
                if let Some(mut line) = self.read_mrz(photo, r, w, h)? {
                    line.y = (r.center_y
                        - slope * ((r.left + r.right) as f32 * 0.5 - w as f32 * 0.5))
                        .max(0.) as usize;
                    lines.push(line);
                }
            }
        }
        for line in &mut lines {
            crate::document::digit_cells(&mut line.text);
        }
        Ok(lines)
    }
}

fn recognize(reader: &mut Session, alphabet: &[char], scaled: &RgbImage) -> Result<(String, f32)> {
    let input = tensor(scaled, false, |_, v| v / 127.5 - 1.)?;
    let logits = reader
        .run(ort::inputs![input])
        .map_err(|_| Error::Configuration)?;
    let (shape, values) = logits[0]
        .try_extract_tensor::<f32>()
        .map_err(|_| Error::Configuration)?;
    let classes = *shape.last().ok_or(Error::Configuration)? as usize;
    if !(classes == alphabet.len() || classes + 1 == alphabet.len()) {
        return Err(Error::Configuration);
    }
    let mut text = String::new();
    let (mut last, mut score) = (0, 0.);
    for row in values.chunks_exact(classes) {
        let (id, &p) = row
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .ok_or(Error::Configuration)?;
        if id != 0 && id != last {
            text.push(alphabet[id]);
            score += p;
        }
        last = id;
    }
    let confidence = score / text.chars().count().max(1) as f32;
    Ok((text, confidence))
}
