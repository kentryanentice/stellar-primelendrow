pub(super) mod layout;
mod paper;
#[cfg(test)]
pub(super) mod tests;
use super::ocr::Line;
use chrono::{Datelike, NaiveDate};
use serde::{Deserialize, Serialize};

// Kept out of Debug and logs. The authenticated scanner supplies the fields.
// Independent verification uses the same canonical representation.
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub id_type: String,
    pub id_number: String,
    pub first_name: String,
    pub middle_name: String,
    pub last_name: String,
    pub dob: String,
    pub expiry: Option<String>,
}

use super::{Reason, ScanIssue};
const PCN: &str = "philsys";
const LICENSE: &str = "drivers-license";
const PASSPORT: &str = "passport";
const FIELD_MIN: f32 = 0.82;
// Recovery requires stronger corroboration than an ordinary field read.
const CONFIRM_MIN: f32 = 0.90;

fn compact(s: &str) -> String {
    s.chars().filter(char::is_ascii_alphanumeric).collect()
}

// OCR may drop a letter in the printed labels. Never use fuzzy matching
// on a name, number, date or check digit.
fn label(text: &str, key: &str) -> bool {
    if text.contains(key) {
        return true;
    }
    if key.len() < 7 {
        return false;
    }
    let a = text.as_bytes();
    let b = key.as_bytes();
    a.windows(b.len())
        .any(|s| s.iter().zip(b).filter(|(a, b)| a != b).count() == 1)
        || a.windows(b.len() - 1).any(|s| {
            let i = s.iter().zip(b).take_while(|(a, b)| a == b).count();
            s[i..] == b[i + 1..]
        })
}

fn valid_name(v: &str) -> bool {
    let key = compact(v);
    v.len() <= 100
        && v.chars().any(char::is_alphabetic)
        && v.chars().all(|c| c.is_alphabetic() || " .'-".contains(c))
        && ![
            "LASTNAME",
            "GIVENNAME",
            "MIDDLENAME",
            "DATEOFBIRTH",
            "APELYIDO",
            "PANGALAN",
            "ADDRESS",
            "NATIONALITY",
            "EXPIRATION",
            "LICENSE",
            "SIGNATURE",
            "RESTRICTIONS",
            "SEX",
            "HEIGHT",
            "WEIGHT",
        ]
        .iter()
        .any(|s| key == *s || (s.len() > 6 && key.contains(s)))
}

fn kind(lines: &[Line]) -> Result<&'static str, Reason> {
    let mut types = [false; 3];
    for l in lines {
        let s = compact(&l.text);
        types[0] |= label(&s, "PAMBANSANGPAGKAKAKILANLAN")
            || label(&s, "PHILIPPINEIDENTIFICATION")
            || s == "PHILIPPINENATIONALID"
            || s.starts_with("PAMBANSANGPAGKAKA");
        types[1] |= label(&s, "DRIVERSLICENSE") || label(&s, "LANDTRANSPORTATIONOFFICE");
        types[2] |= (l.text.starts_with("P<PHL") || l.text.starts_with("PPPHL"))
            || s == "PASSPORT"
            || s == "PASAPORTE"
            || s.contains("PASAPORTEPASSPORT");
    }
    match types {
        [true, false, false] => Ok(PCN),
        [false, true, false] => Ok(LICENSE),
        [false, false, true] => Ok(PASSPORT),
        [false, false, false] => Err(Reason::Unrecognized),
        _ => Err(Reason::Multiple),
    }
}

/// Neither pass shows which ID this is. The photo may be sideways.
pub(super) fn unrecognized(first: &[Line], second: &[Line]) -> bool {
    [first, second]
        .iter()
        .all(|lines| kind(lines) == Err(Reason::Unrecognized) && !lines.iter().any(specimen))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Last,
    Given,
    Middle,
    Birth,
    Number,
    Expiry,
}

fn field_label(s: &str, field: Field) -> bool {
    match field {
        Field::Last => {
            label(s, "LASTNAME") || (s.starts_with("APELYIDO") && !s.contains("GITNANG"))
        }
        Field::Given => label(s, "GIVENNAME") || s.starts_with("MGAPANGALAN"),
        Field::Middle => label(s, "MIDDLENAME") || label(s, "GITNANGAPELYIDO"),
        Field::Birth => label(s, "DATEOFBIRTH") || label(s, "PETSANGKAPANGANAKAN"),
        Field::Number => label(s, "LICENSENO") || s.contains("LICENSENUMBER"),
        Field::Expiry => label(s, "EXPIRATIONDATE") || s.contains("EXPIRYDATE"),
    }
}

fn any_label(line: &Line) -> bool {
    let text = compact(&line.text);
    [
        Field::Last,
        Field::Given,
        Field::Middle,
        Field::Birth,
        Field::Number,
        Field::Expiry,
    ]
    .into_iter()
    .any(|f| field_label(&text, f))
}

fn below(lines: &[Line], field: Field) -> Result<Option<&Line>, Reason> {
    Ok(nearest(lines, field)?.filter(|l| l.confidence >= FIELD_MIN && !any_label(l)))
}

// The closest line under a label, whatever it says and however faint it is.
fn nearest(lines: &[Line], field: Field) -> Result<Option<&Line>, Reason> {
    let mut anchors = lines
        .iter()
        .filter(|l| field_label(&compact(&l.text), field));
    let Some(a) = anchors.next() else {
        return Ok(None);
    };
    if anchors.next().is_some() {
        return Err(Reason::Conflict);
    }
    let h = a.height.max(6);
    let mut candidates: Vec<_> = lines
        .iter()
        .filter(|l| l.y > a.y + h / 2 && l.y <= a.y + h * 6 && l.x.abs_diff(a.x) <= h * 5)
        .collect();
    candidates.sort_by_key(|l| (l.y, l.x.abs_diff(a.x)));
    let Some(best) = candidates.first() else {
        return Ok(None);
    };
    if candidates
        .get(1)
        .is_some_and(|l| l.y.abs_diff(best.y) < h / 2)
    {
        return Err(Reason::Conflict);
    }
    Ok(Some(best))
}

// National IDs print this label even for a holder without a middle name. The
// name is blank only if a pass shows the label with nothing under it, and no
// pass shows faint text there. Otherwise the reader may have missed the name.
fn no_middle_name(first: &[Line], second: &[Line]) -> bool {
    let mut blank = false;
    for lines in [first, second] {
        if !lines
            .iter()
            .any(|l| field_label(&compact(&l.text), Field::Middle))
        {
            continue;
        }
        match nearest(lines, Field::Middle) {
            Ok(under) if under.is_none_or(any_label) => blank = true,
            _ => return false,
        }
    }
    blank
}

fn date(s: &str) -> Option<String> {
    let s: String = s
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ',')
        .collect();
    // Cards print a two-digit month and day. A shorter one lost a digit.
    if s.contains(['/', '-']) && s.len() != 10 {
        return None;
    }
    [
        "%Y/%m/%d", "%Y-%m-%d", "%B%d%Y", "%b%d%Y", "%d%B%Y", "%d%b%Y",
    ]
    .iter()
    .find_map(|format| NaiveDate::parse_from_str(&s, format).ok())
    .map(|d| d.to_string())
}

pub(super) fn numeric_shape(s: &str) -> bool {
    let digits = s.bytes().filter(u8::is_ascii_digit).count();
    number(s, true).is_some()
        || number(s, false).is_some()
        || ((6..=8).contains(&digits)
            && s.chars().all(|c| c.is_ascii_digit() || " -/.".contains(c)))
        || date(s).is_some()
}

fn number(text: &str, national: bool) -> Option<String> {
    let value = if national {
        text.strip_prefix("PCN")
            .unwrap_or(text)
            .trim()
            .trim_start_matches(':')
            .trim()
    } else {
        text
    };
    if !value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == ' ')
    {
        return None;
    }
    let n = compact(value);
    let valid = if national {
        n.len() == 16 && n.bytes().all(|c| c.is_ascii_digit())
    } else {
        n.len() == 11
            && n.as_bytes()[0].is_ascii_uppercase()
            && n[1..].bytes().all(|c| c.is_ascii_digit())
    };
    valid.then_some(n)
}

#[derive(Default)]
struct Fields {
    name: Option<(String, String, String)>,
    number: Option<String>,
    birth: Option<String>,
    expiry: Option<String>,
}

fn printed_pcn(lines: &[Line], min: f32) -> Result<Option<String>, Reason> {
    let mut numbers = lines
        .iter()
        .filter(|l| l.confidence >= min)
        .filter_map(|l| number(&l.text, true));
    let number = numbers.next();
    if numbers.next().is_some() {
        return Err(Reason::Conflict);
    }
    Ok(number)
}

fn license_name(s: &str) -> Option<(String, String, String)> {
    let (last, given) = s.split_once(',')?;
    Some((
        last.trim().into(),
        given
            .replace(',', " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
        String::new(),
    ))
}

fn card(lines: &[Line], national: bool) -> Result<Fields, Reason> {
    let field = |key| below(lines, key).map(|line| line.map(|l| l.text.trim()));
    let birth = field(Field::Birth)?.and_then(date);
    if national {
        let number = printed_pcn(lines, FIELD_MIN)?;
        let name = match (
            field(Field::Last)?,
            field(Field::Given)?,
            field(Field::Middle)?,
        ) {
            (Some(last), Some(first), middle) => {
                Some((last.into(), first.into(), middle.unwrap_or("").into()))
            }
            _ => None,
        };
        Ok(Fields {
            name,
            number,
            birth,
            expiry: None,
        })
    } else {
        let name = field(Field::Last)?.and_then(license_name);
        Ok(Fields {
            name,
            birth,
            number: field(Field::Number)?.and_then(|n| number(n, false)),
            expiry: field(Field::Expiry)?.and_then(date),
        })
    }
}

fn reconcile<T: PartialEq>(a: Option<T>, b: Option<T>) -> Result<Option<T>, Reason> {
    match (a, b) {
        (Some(a), Some(b)) if a != b => Err(Reason::Conflict),
        (a, b) => Ok(a.or(b)),
    }
}

impl Fields {
    fn combine(self, other: Self) -> Result<Self, Reason> {
        let name = match (self.name, other.name) {
            (Some(a), Some(b))
                if compact(&a.0) == compact(&b.0)
                    && compact(&a.1) == compact(&b.1)
                    && (a.2.is_empty() || b.2.is_empty() || compact(&a.2) == compact(&b.2)) =>
            {
                let longer = |a: String, b: String| if b.len() > a.len() { b } else { a };
                Some((longer(a.0, b.0), longer(a.1, b.1), longer(a.2, b.2)))
            }
            (a, b) => reconcile(a, b)?,
        };
        Ok(Self {
            name,
            birth: reconcile(self.birth, other.birth)?,
            expiry: reconcile(self.expiry, other.expiry)?,
            number: reconcile(self.number, other.number)?,
        })
    }
    fn validate(
        self,
        kind: &'static str,
        today: NaiveDate,
        issue: &mut ScanIssue,
    ) -> Result<Identity, Reason> {
        let name = self.name.filter(|(last, first, middle)| {
            valid_name(last) && valid_name(first) && (middle.is_empty() || valid_name(middle))
        });
        if name.is_some() {
            issue.fields_read.push("Name")
        }
        if self.number.is_some() {
            issue.fields_read.push("ID number")
        }
        let birth = self.birth.filter(|s| {
            s.parse::<NaiveDate>()
                .is_ok_and(|d| d < today && d.year() >= today.year() - 120)
        });
        if birth.is_some() {
            issue.fields_read.push("Date of birth")
        }
        if let Some(expiry) = self.expiry.as_deref() {
            let d = expiry
                .parse::<NaiveDate>()
                .map_err(|_| Reason::ExpiryDate)?;
            issue.fields_read.push("Expiry date");
            if d < today {
                return Err(Reason::Expired);
            }
            if d.year() > today.year() + 11 {
                return Err(Reason::ExpiryDate);
            }
        } else if kind != PCN {
            return Err(Reason::ExpiryDate);
        }
        let (last_name, first_name, middle_name) = name.ok_or(Reason::Name)?;
        Ok(Identity {
            id_type: kind.into(),
            id_number: self.number.ok_or(Reason::Number)?,
            dob: birth.ok_or(Reason::BirthDate)?,
            first_name,
            last_name,
            middle_name,
            expiry: self.expiry,
        })
    }
}

fn pcn_label(lines: &[Line]) -> bool {
    lines.iter().any(|l| {
        let s = compact(&l.text);
        s.starts_with("PCN") && s.bytes().filter(u8::is_ascii_digit).count() >= 8
    })
}

pub(super) fn paper_layout(first: &[Line], second: &[Line]) -> bool {
    (kind(first) == Ok(PCN) || kind(second) == Ok(PCN)) && (pcn_label(first) || pcn_label(second))
}

// A perspective correction may recover missing fields, but must not replace
// readable evidence in either full-scene pass or remove the paper QR requirement.
pub(super) fn consistent(lines: &[Line], id: &Identity, paper: bool, today: NaiveDate) -> bool {
    match kind(lines) {
        Ok(found) if found == id.id_type => (),
        Err(Reason::Unrecognized) => (),
        _ => return false,
    }
    if !paper && pcn_label(lines) {
        return false;
    }
    let national = id.id_type == PCN;
    let fields = if id.id_type == PASSPORT {
        passport(lines, today)
    } else {
        card(lines, national)
    };
    let Ok(fields) = fields else {
        return false;
    };
    if national {
        for (field, expected) in [
            (Field::Last, &id.last_name),
            (Field::Given, &id.first_name),
            (Field::Middle, &id.middle_name),
        ] {
            match below(lines, field) {
                Ok(None) => (),
                Ok(Some(line)) if paper::same_name(&line.text, expected) => (),
                _ => return false,
            }
        }
    }
    fields.number.is_none_or(|n| n == id.id_number)
        && fields.birth.is_none_or(|d| d == id.dob)
        && fields.expiry.is_none_or(|d| Some(&d) == id.expiry.as_ref())
        && fields.name.is_none_or(|(last, first, middle)| {
            last == id.last_name
                && first == id.first_name
                && (middle.is_empty() || middle == id.middle_name)
        })
}

impl Fields {
    fn check_paper(&mut self, qr: &crate::ephil::Claims) -> Result<(), Reason> {
        let Some((last, first, middle)) = &self.name else {
            return Err(Reason::Name);
        };
        if !paper::same_name(&qr.last, last)
            || !paper::same_name(&qr.first, first)
            || !paper::same_name(&qr.middle, middle)
            || self.number.as_ref() != Some(&qr.number)
            || self.birth.as_ref().is_some_and(|dob| dob != &qr.birth)
        {
            return Err(Reason::PaperMismatch);
        }
        self.birth = Some(qr.birth.clone());
        Ok(())
    }
}

/// Evaluate the full image. Only a full-sized paper ID with a readable QR
/// can trigger another full-image pass here. Field crops are handled separately.
pub(super) fn scan(
    first: &[Line],
    second: &[Line],
    today: NaiveDate,
    claims: Option<Result<crate::ephil::Claims, Reason>>,
    small: bool,
    retry: impl FnOnce() -> crate::Result<(Vec<Line>, Vec<Line>)>,
) -> crate::Result<Identity> {
    let qr = claims
        .as_ref()
        .map(|c| c.as_ref().map_err(|&reason| reason));
    match (evaluate(first, second, today, qr), qr) {
        (Ok(id), _) => Ok(id),
        (Err(issue), Some(Ok(qr))) if !small => {
            paper::retry(first, second, today, qr, issue, retry)
        }
        (Err(issue), _) => Err(crate::Error::Rejected(issue)),
    }
}

pub(super) fn evaluate(
    first: &[Line],
    second: &[Line],
    today: NaiveDate,
    paper: Option<Result<&crate::ephil::Claims, Reason>>,
) -> Result<Identity, ScanIssue> {
    let mut feedback = ScanIssue::new(Reason::Unrecognized, None);
    let mut attempt = || -> Result<Identity, Reason> {
        let classify = |lines: &[Line]| match kind(lines) {
            Ok(k) => Ok(Some(k)),
            Err(Reason::Unrecognized) => Ok(None),
            Err(err) => Err(err),
        };
        let id_type = reconcile(classify(first)?, classify(second)?)?;
        feedback.id_type = id_type;
        if first.iter().chain(second).any(specimen) {
            return Err(Reason::Specimen);
        }
        let id_type = id_type.ok_or(Reason::Unrecognized)?;
        let extract = |lines: &[Line]| {
            if id_type == PASSPORT {
                passport(lines, today)
            } else {
                card(lines, id_type == PCN)
            }
        };
        let mut fields = extract(first)?.combine(extract(second)?)?;
        if let Some(qr) = paper {
            if id_type != PCN {
                return Err(Reason::Conflict);
            }
            fields.check_paper(qr?)?;
        } else if id_type == PCN
            && fields.name.as_ref().is_some_and(|name| name.2.is_empty())
            && !no_middle_name(first, second)
        {
            fields.name = None;
        }
        if id_type == PASSPORT && fields.number.is_none() {
            return Err(Reason::PassportLines);
        }
        fields.validate(id_type, today, &mut feedback)
    };
    match attempt() {
        Ok(id) => Ok(id),
        Err(reason) => {
            feedback.code = reason;
            feedback.message = reason.message();
            Err(feedback)
        }
    }
}

fn specimen(line: &Line) -> bool {
    let s = compact(&line.text);
    s.contains("SPECIMEN")
        || s.contains("YYYYMMDD")
        || s.contains("SAMPLEONLY")
        || s.contains("NOTVALIDFORIDENTIFICATION")
}

#[cfg(test)]
pub(super) fn parse(lines: &[Line], today: NaiveDate) -> Option<Identity> {
    evaluate(lines, &[], today, None).ok()
}

fn check(value: &str, digit: u8) -> bool {
    let sum = value
        .bytes()
        .zip([7, 3, 1].into_iter().cycle())
        .map(|(b, w)| {
            let v = match b {
                b'0'..=b'9' => b - b'0',
                b'A'..=b'Z' => b - b'A' + 10,
                _ => 0,
            };
            u32::from(v) * w
        })
        .sum::<u32>();
    digit == b'0' + (sum % 10) as u8
}

fn mrz_date(s: &str, latest: i32) -> Option<String> {
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut year = latest / 100 * 100 + s[..2].parse::<i32>().ok()?;
    if year > latest {
        year -= 100
    }
    NaiveDate::from_ymd_opt(year, s[2..4].parse().ok()?, s[4..].parse().ok()?)
        .map(|d| d.to_string())
}

fn mrz_row(l: &Line) -> bool {
    l.confidence >= FIELD_MIN
        && l.text.len() == 44
        && l.text
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'<')
}

/// The reader often takes a zero beside a letter for the letter O. In the lower
/// row, ICAO Doc 9303 part 4 allows only digits in the dates and check digits,
/// and a Philippine series such as `P1234567A` has seven digits in the middle.
/// Read an O there as zero. Every check digit must still match afterwards.
pub(super) fn digit_cells(row: &mut String) {
    let b = row.as_bytes();
    if b.len() != 44
        || !row.is_ascii()
        || row.starts_with("P<PHL")
        || row.starts_with("PPPHL")
        || &b[10..13] != b"PHL"
    {
        return;
    }
    let series = b[0] == b'P' && b[8].is_ascii_uppercase();
    *row = row
        .char_indices()
        .map(|(i, c)| match i {
            9 | 13..=19 | 21..=27 | 42 | 43 if c == 'O' => '0',
            1..=7 if c == 'O' && series => '0',
            _ => c,
        })
        .collect();
}

fn passport(lines: &[Line], today: NaiveDate) -> Result<Fields, Reason> {
    let valid = |l: &&Line| mrz_row(l);
    let mut upper = lines
        .iter()
        .filter(valid)
        .filter(|l| l.text.starts_with("P<PHL") || l.text.starts_with("PPPHL"));
    let Some(a) = upper.next() else {
        return Ok(Fields::default());
    };
    if upper.next().is_some() {
        return Err(Reason::Conflict);
    }
    let mut lower = lines.iter().filter(valid).filter(|l| {
        l.y > a.y
            && l.y <= a.y + a.height * 8
            && l.x.abs_diff(a.x) < a.height * 4
            && l.width.abs_diff(a.width) < a.width / 5
    });
    let Some(b) = lower.next() else {
        return Ok(Fields::default());
    };
    if lower.next().is_some() {
        return Err(Reason::Conflict);
    }
    td3(a, b, today).ok_or(Reason::PassportChecks)
}

// ICAO Doc 9303, part 4, TD3. Offsets apply only after validating both
// complete rows as 44 ASCII MRZ characters.
fn td3(a: &Line, b: &Line, today: NaiveDate) -> Option<Fields> {
    let s = &b.text;
    let bytes = s.as_bytes();
    let composite = format!("{}{}{}", &s[..10], &s[13..20], &s[21..43]);
    if &s[10..13] != "PHL"
        || !matches!(bytes[20], b'F' | b'M' | b'<')
        || !check(&s[..9], bytes[9])
        || !check(&s[13..19], bytes[19])
        || !check(&s[21..27], bytes[27])
        || !check(&composite, bytes[43])
        || !(check(&s[28..42], bytes[42]) || s[28..43].bytes().all(|c| c == b'<'))
    {
        return None;
    }
    let (surname, given) = a.text[5..].split_once("<<")?;
    let id_number = s[..9].trim_end_matches('<');
    if id_number.len() < 7 || id_number.contains('<') {
        return None;
    }
    Some(Fields {
        number: Some(id_number.into()),
        name: Some((
            surname.replace('<', " "),
            given.trim_end_matches('<').replace('<', " "),
            String::new(),
        )),
        birth: Some(mrz_date(&s[13..19], today.year())?),
        expiry: Some(mrz_date(&s[21..27], today.year() + 11)?),
    })
}
