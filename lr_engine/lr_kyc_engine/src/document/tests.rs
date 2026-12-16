use super::*;

fn lines(values: &[&str]) -> Vec<Line> {
    values
        .iter()
        .enumerate()
        .map(|(i, s)| Line {
            text: s.to_string(),
            x: 90,
            y: 10 + i * 25,
            height: 10,
            width: 100,
            confidence: 1.,
        })
        .collect()
}
fn today() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 16).unwrap()
}

#[test]
fn philsys_reads_labeled_fields_and_rejects_ambiguity() {
    let mut rows = lines(&[
        "PHILIPPINE IDENTIFICATION CARD",
        "1234-5678-1234-5678",
        "APELYIDO/LAST NAME",
        "DE LA CRUZ",
        "MGA PANGALAN/GIVEN NAMES",
        "MARIA JOY",
        "MIDDLE NAME",
        "SANTOS",
        "DATE OF BIRTH",
        "FEBRUARY 29, 2000",
    ]);
    let id = parse(&rows, today()).unwrap();
    assert_eq!(id.id_number, "1234567812345678");
    assert_eq!(id.first_name, "MARIA JOY");
    assert_eq!(id.last_name, "DE LA CRUZ");
    assert_eq!(id.dob, "2000-02-29");
    rows[9].text = "FEBRUARY 29, 2001".into();
    assert!(parse(&rows, today()).is_none());
    rows[9].text = "FEBRUARY 28, 2001".into();
    rows[5].x = 400;
    assert!(parse(&rows, today()).is_none());
    rows[5].x = 90;
    rows.push(lines(&["5555-6666-7777-8888"]).remove(0));
    assert!(parse(&rows, today()).is_none());
}

#[test]
fn license_requires_valid_number_and_unexpired_date() {
    let mut rows = lines(&[
        "DRIVER'S LICENSE",
        "LAST NAME, FIRST NAME, MIDDLE NAME",
        "EXAMPLE, TEST A",
        "DATE OF BIRTH",
        "1990/12/31",
        "LICENSE NO.",
        "N01-23-456789",
        "EXPIRATION DATE",
        "2030/12/31",
    ]);
    let id = parse(&rows, today()).unwrap();
    assert_eq!(id.id_type, "drivers-license");
    assert_eq!(id.last_name, "EXAMPLE");
    assert_eq!(id.id_number, "N0123456789");
    rows[8].text = "2026/12/15".into();
    assert!(parse(&rows, today()).is_none());
    rows[8].text = "2030/12/31".into();
    rows[6].text = "N01".into();
    assert!(parse(&rows, today()).is_none());
}

#[test]
fn passport_checks_every_digit_and_rejects_expiry() {
    let mut rows = lines(&[
        "P<PHLEXAMPLE<<TEST<<<<<<<<<<<<<<<<<<<<<<<<<<",
        "L898902C36PHL7408122F3004157ZE184226B<<<<<16",
    ]);
    let id = parse(&rows, today()).unwrap();
    assert_eq!(id.id_type, "passport");
    assert_eq!(id.first_name, "TEST");
    assert_eq!(id.dob, "1974-08-12");
    assert!(parse(&rows, NaiveDate::from_ymd_opt(2030, 4, 16).unwrap()).is_none());
    for n in [9, 19, 27, 42, 43] {
        let copy = rows[1].text.clone();
        rows[1].text.replace_range(n..n + 1, "9");
        assert!(parse(&rows, today()).is_none());
        rows[1].text = copy;
    }
    rows[1].text = "SHORT".into();
    assert!(parse(&rows, today()).is_none());
}

fn reason(result: Result<Identity, ScanIssue>) -> Reason {
    result.err().expect("scan should have failed").code
}

#[test]
fn paper_id_requires_matching_print_and_qr() {
    let mut page = lines(&[
        "PHILIPPINE IDENTIFICATION",
        "PCN: 1234-5678-1234-5678",
        "APELYIDO/LAST NAME",
        "EXAMPLE",
        "GIVEN NAMES",
        "TEST",
        "MIDDLE NAME",
        "SAMPLE",
    ]);
    let qr = || crate::ephil::Claims {
        first: "TEST".into(),
        last: "EXAMPLE".into(),
        middle: "SAMPLE".into(),
        birth: "1998-08-05".into(),
        number: "1234567812345678".into(),
    };
    let read = |page: &[Line], qr| evaluate(page, &[], today(), Some(qr));
    assert!(paper_layout(&page, &[]));
    assert_eq!(read(&page, Ok(qr())).unwrap().dob, "1998-08-05");
    assert_eq!(reason(read(&page, Err(Reason::PaperQr))), Reason::PaperQr);
    for index in [1, 3, 5, 7] {
        let old = page[index].text.clone();
        page[index].text = if index == 1 {
            "PCN: 1234-5678-1234-5679"
        } else {
            "DIFFERENT"
        }
        .into();
        assert_eq!(reason(read(&page, Ok(qr()))), Reason::PaperMismatch);
        page[index].text = old;
    }
    page.extend(
        lines(&["DATE OF BIRTH", "2000/01/01"])
            .into_iter()
            .map(|mut l| {
                l.y += 220;
                l
            }),
    );
    assert_eq!(reason(read(&page, Ok(qr()))), Reason::PaperMismatch);
}

#[test]
fn rejects_conflicting_or_low_confidence_fields_and_samples() {
    let page = || {
        lines(&[
            "PHILIPPINE NATIONAL ID",
            "1234-5678-1234-5678",
            "APELYIDO/LAST NAME",
            "EXAMPLE",
            "GIVEN NAMES",
            "TEST",
            "DATE OF BIRTH",
            "MARCH 10, 1990",
        ])
    };
    let mut first = page();
    let mut other = page();
    assert_eq!(parse(&first, today()).unwrap().dob, "1990-03-10");
    other[1].text = "1234-5678-1234-5677".into();
    assert_eq!(
        reason(evaluate(&first, &other, today(), None)),
        Reason::Conflict
    );
    first[1].confidence = 0.80;
    assert_eq!(reason(evaluate(&first, &[], today(), None)), Reason::Number);
    first.push(lines(&["DRIVER'S LICENSE"]).remove(0));
    assert_eq!(
        reason(evaluate(&first, &[], today(), None)),
        Reason::Multiple
    );
    let sample = lines(&["DRIVER'S LICENSE", "YYYY/MM/DD"]);
    assert_eq!(
        reason(evaluate(&sample, &[], today(), None)),
        Reason::Specimen
    );
}

#[test]
fn passport_subtype_requires_complete_adjacent_checked_rows() {
    let mut rows = lines(&[
        "PPPHLEXAMPLE<<TEST<<<<<<<<<<<<<<<<<<<<<<<<<<",
        "L898902C36PHL7408122F3004157ZE184226B<<<<<16",
    ]);
    assert_eq!(parse(&rows, today()).unwrap().last_name, "EXAMPLE");
    rows[1].x += 120;
    assert_eq!(
        reason(evaluate(&rows, &[], today(), None)),
        Reason::PassportLines
    );
    rows[1].x -= 120;
    rows[1].text.replace_range(19..20, "0");
    assert_eq!(
        reason(evaluate(&rows, &[], today(), None)),
        Reason::PassportChecks
    );
}
