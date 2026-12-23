//! Bounded recovery for one uncertain printed name on a paper ePhilID.
use super::{
    CONFIRM_MIN, FIELD_MIN, Field, Identity, Line, PCN, Reason, ScanIssue, below, date, evaluate,
    paper_layout, printed_pcn,
};
use crate::{Error, Result, ephil::Claims};
use chrono::NaiveDate;

// The text reader has no Ñ and always sees N, while the QR keeps the Ñ. Treat
// only these two as the same letter. Everything else must match exactly.
pub(super) fn same_name(a: &str, b: &str) -> bool {
    let plain = |s: &str| s.replace("N\u{303}", "N").replace('Ñ', "N");
    plain(a).split_whitespace().eq(plain(b).split_whitespace())
}

fn identifiers_match(lines: &[Line], qr: &Claims) -> bool {
    matches!(printed_pcn(lines, FIELD_MIN), Ok(Some(pcn)) if pcn == qr.number)
        && match below(lines, Field::Birth) {
            Ok(None) => true, // The birth date is usually only in the QR.
            Ok(Some(line)) => date(&line.text).as_ref() == Some(&qr.birth),
            Err(_) => false,
        }
}

// Never select whichever pass happens to agree with the QR. Both original
// readings must agree on the PCN and every other printed name. A conflicting
// reading is eligible only if it is the weaker of the two.
pub(super) fn uncertain_field(
    first: &[Line],
    second: &[Line],
    qr: &Claims,
) -> Option<(Field, &'static str)> {
    if !identifiers_match(first, qr) || !identifiers_match(second, qr) {
        return None;
    }
    let mut uncertain = None;
    for (field, expected, hint) in [
        (
            Field::Last,
            &qr.last,
            "Retake the whole paper ePhilID with the last name and QR code in focus.",
        ),
        (
            Field::Given,
            &qr.first,
            "Retake the whole paper ePhilID with the given names and QR code in focus.",
        ),
        (
            Field::Middle,
            &qr.middle,
            "Retake the whole paper ePhilID with the middle name and QR code in focus.",
        ),
    ] {
        let a = below(first, field).ok()?;
        let b = below(second, field).ok()?;
        let agrees = |l: &Line| same_name(&l.text, expected);
        match (a, b) {
            (Some(a), Some(b)) if agrees(a) && agrees(b) => continue,
            (None, None) if expected.is_empty() => continue,
            (None, None) => {}
            (Some(a), None) | (None, Some(a)) if agrees(a) => {}
            (Some(a), Some(b)) => {
                let (weak, strong) = if a.confidence < b.confidence {
                    (a, b)
                } else {
                    (b, a)
                };
                if weak.confidence >= CONFIRM_MIN
                    || strong.confidence < CONFIRM_MIN
                    || !agrees(strong)
                {
                    return None;
                }
            }
            _ => return None,
        }
        if uncertain.replace((field, hint)).is_some() {
            return None;
        }
    }
    uncertain
}

pub(super) fn retry(
    first: &[Line],
    second: &[Line],
    today: NaiveDate,
    qr: &Claims,
    mut issue: ScanIssue,
    read: impl FnOnce() -> Result<(Vec<Line>, Vec<Line>)>,
) -> Result<Identity> {
    if issue.id_type != Some(PCN) || !matches!(issue.code, Reason::Conflict | Reason::Name) {
        return Err(Error::Rejected(issue));
    }
    let Some((field, hint)) = uncertain_field(first, second, qr) else {
        return Err(Error::Rejected(issue));
    };
    issue.message = hint;
    let (normal, enhanced) = read()?;
    // Validate each complete reading separately. Combining partial results
    // here could turn one good field into two apparent confirmations.
    let confirm = |lines: &[Line]| -> Result<Identity> {
        if !paper_layout(lines, &[])
            || !identifiers_match(lines, qr)
            || !matches!(below(lines, field), Ok(Some(l)) if l.confidence >= CONFIRM_MIN)
        {
            return Err(Error::Rejected(issue.clone()));
        }
        evaluate(lines, &[], today, Some(Ok(qr))).map_err(Error::Rejected)
    };
    let normal = confirm(&normal)?;
    let enhanced = confirm(&enhanced)?;
    if normal != enhanced {
        return Err(Error::Rejected(issue));
    }
    Ok(normal)
}
