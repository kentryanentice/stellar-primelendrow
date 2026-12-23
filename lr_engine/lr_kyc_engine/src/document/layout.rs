//! Label-anchored recovery. Geometry only chooses where to look. A rectangle
//! never supplies the meaning of an unlabelled name or date.
use super::{
    CONFIRM_MIN, FIELD_MIN, Field, Fields, Identity, LICENSE, Line, PASSPORT, PCN, Reason,
    ScanIssue, below, compact, consistent, date, label, license_name, mrz_row, no_middle_name,
    number, paper, paper_layout, passport, pcn_label, printed_pcn, specimen,
};
use crate::{Engine, Error, Result, ephil};
use chrono::NaiveDate;
use image::{
    RgbImage,
    imageops::{FilterType::Triangle, crop_imm, resize},
};

type Window = [u32; 4];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Layout {
    Digital,
    PhilId,
    Paper,
    License,
    Passport,
}

impl Layout {
    // Percentages of the upright card or passport data page, including the
    // labels. Overlap accommodates small margins and minor print variations.
    fn window(self, field: Field) -> Option<Window> {
        use Field::*;
        Some(match (self, field) {
            (Self::Digital, Last) => [32, 22, 78, 40],
            (Self::Digital, Given) => [32, 34, 78, 52],
            (Self::Digital, Middle) => [32, 45, 78, 63],
            (Self::Digital, Birth) => [32, 57, 78, 76],
            (Self::PhilId, Last) => [41, 30, 99, 46],
            (Self::PhilId, Given) => [41, 41, 99, 59],
            (Self::PhilId, Middle) => [41, 56, 99, 71],
            (Self::PhilId, Birth) => [41, 68, 99, 83],
            (Self::Digital | Self::PhilId, Number) => [0, 21, 36, 39],
            (Self::Paper, Last) => [0, 66, 44, 82],
            (Self::Paper, Given) => [0, 78, 42, 98],
            (Self::Paper, Middle) => [39, 78, 80, 98],
            (Self::Paper, Number) => [0, 58, 46, 70],
            (Self::License, Last) => [29, 23, 99, 41],
            (Self::License, Birth) => [49, 34, 77, 53],
            (Self::License, Number) => [29, 54, 58, 73],
            (Self::License, Expiry) => [51, 54, 82, 73],
            _ => return None,
        })
    }

    fn national(self) -> bool {
        matches!(self, Self::Digital | Self::PhilId | Self::Paper)
    }
}

pub(crate) struct View<'a> {
    pub photo: &'a RgbImage,
    pub first: &'a [Line],
    pub second: &'a [Line],
    pub today: NaiveDate,
}

fn reject(reason: Reason, kind: &'static str) -> Error {
    Error::Rejected(ScanIssue::new(reason, Some(kind)))
}

impl View<'_> {
    // A tight crop is common for digital files. For a camera frame estimate
    // the margin from the PCN baseline, keeping generous label padding.
    fn align(&self, layout: Layout, [x, y, right, bottom]: Window) -> Window {
        let original = [x, y, right, bottom];
        if layout != Layout::Digital {
            return original;
        }
        let Some(pcn) = self
            .first
            .iter()
            .chain(self.second)
            .find(|l| l.confidence >= FIELD_MIN && number(&l.text, true).is_some())
        else {
            return original;
        };
        let w = self.photo.width() as f32;
        let h = self.photo.height() as f32;
        let scale = (960. / w.max(h)).min(2.);
        let dx = 100. * pcn.x as f32 / ((w * scale / 32.).round() * 32.);
        let dy = 100. * pcn.y as f32 / ((h * scale / 32.).round() * 32.);
        if dx > 17. || !(22. ..=44.).contains(&dy) {
            return original;
        }
        let width = ((100. - 2. * dx) / 94.).clamp(0.75, 1.);
        let height = (width * w / (h * 1.58)).clamp(0.68, 1.);
        let horizontal = |p: u32| (dx + (p as f32 - 3.) * width).round().clamp(0., 100.) as u32;
        let vertical = |p: u32| (dy + (p as f32 - 30.5) * height).round().clamp(0., 100.) as u32;
        [
            horizontal(x),
            vertical(y),
            horizontal(right),
            vertical(bottom),
        ]
    }

    fn layout(&self, kind: &str) -> Option<Layout> {
        let aspect = self.photo.width() as f32 / self.photo.height() as f32;
        if self.photo.width() < 600 || !(1.18..=1.95).contains(&aspect) {
            return None;
        }
        let mut lines = self.first.iter().chain(self.second);
        match kind {
            PASSPORT => Some(Layout::Passport),
            LICENSE => Some(Layout::License),
            PCN if paper_layout(self.first, self.second) => Some(Layout::Paper),
            PCN if lines.clone().any(|l| {
                let s = compact(&l.text);
                label(&s, "PHILIPPINENATIONALID") || label(&s, "DIGITALIDNUMBER")
            }) =>
            {
                Some(Layout::Digital)
            }
            PCN if lines.any(|l| label(&compact(&l.text), "PHILIPPINEIDENTIFICATION")) => {
                Some(Layout::PhilId)
            }
            _ => None,
        }
    }

    fn crop(&self, [x, y, right, bottom]: Window) -> RgbImage {
        let (w, h) = self.photo.dimensions();
        let area = crop_imm(
            self.photo,
            x * w / 100,
            y * h / 100,
            (right - x) * w / 100,
            (bottom - y) * h / 100,
        );
        let src = area.to_image();
        if src.width() > 1600 {
            resize(
                &src,
                1600,
                (1600 * src.height() / src.width()).max(1),
                Triangle,
            )
        } else {
            src
        }
    }

    fn passport(&self, engine: &mut Engine, issue: &ScanIssue) -> Result<Identity> {
        let zone = self.crop([0, 76, 100, 100]);
        let mut confirmed = None;
        for leveled in [false, true] {
            let lines = engine.read_window(&zone, leveled, true)?;
            if lines.iter().any(specimen) {
                return Err(reject(Reason::Specimen, PASSPORT));
            }
            let mut rows: Vec<_> = lines.iter().filter(|l| mrz_row(l)).collect();
            if rows.len() != 2 || rows.iter().any(|l| l.confidence < CONFIRM_MIN) {
                return Err(Error::Rejected(issue.clone()));
            }
            rows.sort_by_key(|l| l.y);
            // A complete original row remains binding even if the other row was missing.
            if self
                .first
                .iter()
                .chain(self.second)
                .any(|line| mrz_row(line) && !rows.iter().any(|row| row.text == line.text))
            {
                return Err(reject(Reason::Conflict, PASSPORT));
            }
            let fields = passport(&lines, self.today).map_err(|r| reject(r, PASSPORT))?;
            if fields.number.is_none() {
                return Err(Error::Rejected(issue.clone()));
            }
            let id = fields
                .validate(PASSPORT, self.today, &mut issue.clone())
                .map_err(|r| reject(r, PASSPORT))?;
            // Include optional data and check digits even though Identity omits them.
            let pair = [rows[0].text.clone(), rows[1].text.clone()];
            if confirmed.as_ref().is_some_and(|(first, _)| first != &pair) {
                return Err(reject(Reason::Conflict, PASSPORT));
            }
            confirmed = Some((pair, id));
        }
        confirmed
            .map(|(_, id)| id)
            .ok_or_else(|| Error::Rejected(issue.clone()))
    }

    // This runs only on a classified view. Hard failures stay final.
    pub(crate) fn refine(
        &self,
        engine: &mut Engine,
        original: Result<Identity>,
        scene: Option<&RgbImage>,
    ) -> Result<Identity> {
        let (kind, issue) = match &original {
            Ok(id) if id.id_type == PCN => (PCN, None),
            Err(Error::Rejected(issue))
                if matches!(
                    issue.code,
                    Reason::Name
                        | Reason::Number
                        | Reason::BirthDate
                        | Reason::ExpiryDate
                        | Reason::PassportLines
                ) =>
            {
                let Some(kind) = issue.id_type else {
                    return original;
                };
                (kind, Some(issue))
            }
            _ => return original,
        };
        let Some(layout) = self.layout(kind) else {
            return original;
        };
        if issue.is_none() && layout != Layout::Digital {
            return original;
        }
        if let (Layout::Passport, Some(issue)) = (layout, issue) {
            return self.passport(engine, issue);
        }
        let claims = if layout == Layout::Paper {
            if !issue.is_some_and(|i| i.code == Reason::Name) {
                return original;
            }
            let claims = ephil::read(self.photo, engine.ephil_key.as_ref(), scene)
                .map_err(|r| reject(r, PCN))?;
            let Some((uncertain, _)) = paper::uncertain_field(self.first, self.second, &claims)
            else {
                return original;
            };
            Some((claims, uncertain))
        } else {
            None
        };
        let mut column = None;
        let mut read = |field: Field| -> Result<Option<String>> {
            let a = value(self.first, layout, field, FIELD_MIN).map_err(|r| reject(r, kind))?;
            let b = value(self.second, layout, field, FIELD_MIN).map_err(|r| reject(r, kind))?;
            if a.is_some() && a == b {
                return Ok(a);
            }
            let Some(window) = layout.window(field) else {
                return Ok(None);
            };
            let crop = self.crop(self.align(layout, window));
            let pair = read_pair(engine, &crop, layout, kind)?;
            // Confirming an already readable PCN still requires the normal
            // field threshold. A missing value always needs two strong reads.
            let min = if field == Field::Number && (a.is_some() || b.is_some()) {
                FIELD_MIN
            } else {
                CONFIRM_MIN
            };
            let extract =
                |lines: &[Line]| value(lines, layout, field, min).map_err(|r| reject(r, kind));
            let focused = [extract(&pair[0])?, extract(&pair[1])?];
            // A paper QR does not count as a second reading of printed text.
            if matches!(&claims, Some((_, uncertain)) if *uncertain == field)
                && (focused[0].is_none() || focused[0] != focused[1])
            {
                return Err(reject(Reason::Name, kind));
            }
            // The original reader only considers complete name blocks. An
            // isolated weak word in an incomplete block may disagree with
            // an already accepted name. Keep that original only when both
            // focused reads and a strong original read independently agree.
            if issue.is_none()
                && matches!(field, Field::Last | Field::Given | Field::Middle)
                && a.is_some()
                && b.is_some()
                && a != b
                && focused[0].is_some()
                && focused[0] == focused[1]
            {
                let strong =
                    [self.first, self.second].map(|lines| value(lines, layout, field, CONFIRM_MIN));
                if matches!(&strong, [Ok(None), Ok(v)] | [Ok(v), Ok(None)] if v==&focused[0]) {
                    return Ok(focused[0].clone());
                }
            }
            let [normal, leveled] = focused;
            let mut reads = [a, b, normal, leveled, None, None];
            if layout == Layout::Digital
                && field != Field::Number
                && reads.iter().flatten().count() < 2
            {
                // Some labels are wider than their values. Share a single
                // additional pair across all incomplete fields in this column.
                if column.is_none() {
                    let wide = self.crop(self.align(layout, [30, 19, 79, 78]));
                    column = Some(read_pair(engine, &wide, layout, kind)?);
                }
                if let Some([raw, level]) = &column {
                    reads[4] = extract(raw)?;
                    reads[5] = extract(level)?;
                }
            }
            agree(reads, field).map_err(|r| reject(r, kind))
        };
        let missing = |reason| {
            issue
                .cloned()
                .map(Error::Rejected)
                .unwrap_or_else(|| reject(reason, kind))
        };
        let number = read(Field::Number)?.ok_or_else(|| missing(Reason::Number))?;
        let last = read(Field::Last)?.ok_or_else(|| missing(Reason::Name))?;
        let name = if layout.national() {
            let given = read(Field::Given)?.ok_or_else(|| missing(Reason::Name))?;
            let middle = read(Field::Middle)?;
            // The QR check below covers a paper ePhilID.
            if middle.is_none()
                && layout != Layout::Paper
                && !no_middle_name(self.first, self.second)
            {
                return Err(missing(Reason::Name));
            }
            Some((last, given, middle.unwrap_or_default()))
        } else {
            license_name(&last)
        };
        let mut fields = Fields {
            number: Some(number),
            name,
            birth: if layout == Layout::Paper {
                None
            } else {
                read(Field::Birth)?
            },
            expiry: if layout == Layout::License {
                read(Field::Expiry)?
            } else {
                None
            },
        };
        if let Some((qr, _)) = claims {
            fields.check_paper(&qr).map_err(|r| reject(r, kind))?;
        }
        let mut feedback = ScanIssue::new(Reason::Unrecognized, Some(kind));
        let id = fields
            .validate(kind, self.today, &mut feedback)
            .map_err(|r| {
                feedback.code = r;
                feedback.message = r.message();
                Error::Rejected(feedback)
            })?;
        if let Ok(mut initial) = original {
            // The full-pass parser may omit a middle name if only one
            // pass found the surname. Fill a blank only after agreement.
            if initial.middle_name.is_empty() {
                initial.middle_name.clone_from(&id.middle_name);
            }
            if initial != id {
                return Err(reject(Reason::Conflict, kind));
            }
            return Ok(initial);
        }
        if ![self.first, self.second]
            .into_iter()
            .all(|rows| consistent(rows, &id, layout == Layout::Paper, self.today))
        {
            return Err(reject(Reason::Conflict, kind));
        }
        Ok(id)
    }
}

fn read_pair(
    engine: &mut Engine,
    crop: &RgbImage,
    layout: Layout,
    kind: &'static str,
) -> Result<[Vec<Line>; 2]> {
    let pair = [
        engine.read_window(crop, false, false)?,
        engine.read_window(crop, true, false)?,
    ];
    for lines in &pair {
        if lines.iter().any(specimen) {
            return Err(reject(Reason::Specimen, kind));
        }
        if layout != Layout::Paper && pcn_label(lines) {
            return Err(reject(Reason::Conflict, kind));
        }
    }
    Ok(pair)
}

fn value(
    lines: &[Line],
    layout: Layout,
    field: Field,
    min: f32,
) -> std::result::Result<Option<String>, Reason> {
    if field == Field::Number && layout.national() {
        return printed_pcn(lines, min);
    }
    let Some(line) = below(lines, field)?.filter(|l| l.confidence >= min) else {
        return Ok(None);
    };
    let text = line.text.trim();
    Ok(match field {
        Field::Birth | Field::Expiry => date(text),
        Field::Number => number(text, false),
        _ => Some(text.to_string()),
    })
}

fn agree<const N: usize>(
    reads: [Option<String>; N],
    field: Field,
) -> std::result::Result<Option<String>, Reason> {
    let mut candidates = reads.into_iter().flatten();
    let Some(first) = candidates.next() else {
        return Ok(None);
    };
    let mut matches = 1;
    for other in candidates {
        if other != first {
            return Err(Reason::Conflict);
        }
        matches += 1;
    }
    if matches < 2 {
        return Err(match field {
            Field::Birth => Reason::BirthDate,
            Field::Expiry => Reason::ExpiryDate,
            Field::Number => Reason::Number,
            _ => Reason::Name,
        });
    }
    Ok(Some(first))
}

#[cfg(test)]
mod tests {
    use super::super::tests::{lines, today};
    use super::*;

    #[test]
    fn missing_or_conflicting_reads_cannot_win_a_vote() {
        let name = Some("TEST".to_owned());
        assert_eq!(agree([None, None], Field::Middle), Ok(None));
        assert_eq!(agree([name.clone(), None], Field::Given), Err(Reason::Name));
        assert_eq!(
            agree([None, name.clone(), name.clone()], Field::Given),
            Ok(name.clone())
        );
        assert_eq!(
            agree([name.clone(), name, Some("TEXT".to_owned())], Field::Given),
            Err(Reason::Conflict)
        );
    }

    #[test]
    fn focused_text_needs_a_label_and_strong_confidence() {
        let mut rows = lines(&["GIVEN NAMES", "TEST"]);
        let read = |rows: &[Line]| value(rows, Layout::Digital, Field::Given, CONFIRM_MIN);
        assert_eq!(read(&rows[1..]), Ok(None));
        rows[1].confidence = CONFIRM_MIN - 0.01;
        assert_eq!(read(&rows), Ok(None));
        rows[1].confidence = CONFIRM_MIN;
        assert_eq!(read(&rows), Ok(Some("TEST".to_owned())));
        rows.extend(lines(&["GIVEN NAMES"]));
        assert_eq!(read(&rows), Err(Reason::Conflict));
    }

    #[test]
    fn layouts_require_a_classified_card_and_keep_paper_separate() {
        let photo = RgbImage::new(960, 600);
        let select = |kind, text: &[&str]| {
            View {
                photo: &photo,
                first: &lines(text),
                second: &[],
                today: today(),
            }
            .layout(kind)
        };
        assert!(select(PCN, &["PHILIPPINE NATIONAL ID"]) == Some(Layout::Digital));
        assert!(select(PCN, &["PHILIPPINE IDENTIFICATION CARD"]) == Some(Layout::PhilId));
        assert!(
            select(
                PCN,
                &["PHILIPPINE IDENTIFICATION", "PCN: 1234-5678-1234-5678"]
            ) == Some(Layout::Paper)
        );
        assert!(select(PCN, &["LAST NAME", "TEST"]).is_none());
        assert!(select(LICENSE, &["DRIVER'S LICENSE"]) == Some(Layout::License));
        assert!(select(PASSPORT, &["PASSPORT"]) == Some(Layout::Passport));
        assert!(Layout::Paper.window(Field::Birth).is_none());
    }
}
