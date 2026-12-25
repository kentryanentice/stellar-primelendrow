use super::*;

pub(super) fn lines(values: &[&str]) -> Vec<Line> {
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
pub(super) fn today() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 16).unwrap()
}

pub(crate) fn check_field_recovery(engine: &mut crate::Engine) {
    use image::{
        Rgb, RgbImage,
        imageops::{FilterType::Triangle, crop_imm, replace, resize},
    };
    // Model the failure where the full image only yields a type and PCN.
    // Reuse fictional lines in the digital layout under uneven illumination.
    let source = crate::decode(include_bytes!("synthetic-labels.png"), true).unwrap();
    let mut card = RgbImage::from_pixel(1440, 900, Rgb([255; 3]));
    for i in 0..4 {
        let region = crop_imm(&source, 196, 178 + i * 140, 332, 130);
        replace(
            &mut card,
            &resize(&*region, 199, 78, Triangle),
            526,
            246 + i64::from(i) * 99,
        );
    }
    for (x, y, p) in card.enumerate_pixels_mut() {
        let light = 115 + x / 18 + y / 20;
        *p = Rgb([(u32::from(p[0]) * light / 255) as u8; 3]);
    }
    let mut base = lines(&["PHILIPPINE NATIONAL ID", "1234-5678-1234-5678"]);
    base[1].x = 28;
    base[1].y = 185;
    let issue = evaluate(&base, &base, today(), None).err().unwrap();
    assert_eq!(issue.code, Reason::Name);
    assert_eq!(issue.fields_read, ["ID number"]);
    let view = layout::View {
        photo: &card,
        first: &base,
        second: &base,
        today: today(),
    };
    let id = view
        .refine(engine, Err(crate::Error::Rejected(issue)), None)
        .unwrap();
    assert_eq!(id.first_name, "TEST");
    assert_eq!(id.last_name, "EXAMPLE");
    assert_eq!(id.middle_name, "SAMPLE");
    assert_eq!(id.dob, "1998-08-05");
    assert_eq!(id.id_number, "1234567812345678");
    assert!(matches!(engine.face(&card), Err(crate::Error::NoFace)));
}

#[test]
fn correction_requires_agreement_with_readable_original_fields() {
    let mut rows = lines(&[
        "PHILIPPINE IDENTIFICATION CARD",
        "1234-5678-1234-5678",
        "LAST NAME",
        "EXAMPLE",
        "GIVEN NAMES",
        "TEST",
        "MIDDLE NAME",
        "SAMPLE",
        "DATE OF BIRTH",
        "MARCH 10, 1990",
    ]);
    let id = parse(&rows, today()).unwrap();
    assert!(consistent(&rows[..4], &id, false, today()));
    rows[3].text = "OTHER".into();
    assert!(!consistent(&rows[..4], &id, false, today()));
    assert!(!consistent(
        &lines(&["DRIVER'S LICENSE"]),
        &id,
        false,
        today()
    ));
    assert!(!consistent(
        &lines(&["PCN: 1234-5678-1234-5678"]),
        &id,
        false,
        today()
    ));
    assert!(!consistent(
        &lines(&["1234-5678-9999-8888"]),
        &id,
        true,
        today()
    ));
    assert!(!consistent(
        &lines(&["DATE OF BIRTH", "MARCH 10, 1991"]),
        &id,
        true,
        today()
    ));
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
fn a_date_that_lost_a_digit_is_refused() {
    let read = |birth: &str, expiry: &str| {
        let rows = lines(&[
            "DRIVER'S LICENSE",
            "LAST NAME, FIRST NAME, MIDDLE NAME",
            "EXAMPLE, TEST A",
            "DATE OF BIRTH",
            birth,
            "LICENSE NO.",
            "N01-23-456789",
            "EXPIRATION DATE",
            expiry,
        ]);
        evaluate(&rows, &[], today(), None)
    };
    for (birth, expiry) in [
        ("1990/12/31", "2030/05/14"),
        ("1990-12-31", "2030-05-14"),
        ("1990 / 12 / 31", "2030/ 05/14"),
    ] {
        let id = read(birth, expiry).unwrap();
        assert_eq!(id.dob, "1990-12-31");
        assert_eq!(id.expiry.as_deref(), Some("2030-05-14"));
    }
    // May 14 read as May 4 or May 1, and December as January.
    for expiry in [
        "2030/05/4",
        "2030/05/1",
        "2030-05-4",
        "2030/1/14",
        "203/05/14",
    ] {
        assert_eq!(reason(read("1990/12/31", expiry)), Reason::ExpiryDate);
    }
    for birth in ["1990/12/3", "1990/1/31", "1990-12-1"] {
        assert_eq!(reason(read(birth, "2030/05/14")), Reason::BirthDate);
    }
    // Dates with the month spelled out are read as before.
    assert_eq!(date("MARCH 10, 1990").as_deref(), Some("1990-03-10"));
    assert_eq!(date("10 MAR 1990").as_deref(), Some("1990-03-10"));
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

#[test]
fn passport_zeros_read_as_letters_are_corrected_only_in_digit_cells() {
    // Fictional holder born in 2000, with zeros beside most of the letters.
    let right = "P0000000A5PHL0001018F3001019<<<<<<<<<<<<<<00";
    let fixed = |row: &str| {
        let mut row = row.to_owned();
        digit_cells(&mut row);
        row
    };
    let accepted = |row: String| {
        let mut rows = lines(&["P<PHLOROZCO<<LEO<<<<<<<<<<<<<<<<<<<<<<<<<<<<", ""]);
        rows[1].text = row;
        parse(&rows, today())
    };
    let id = accepted(right.into()).unwrap();
    assert_eq!((&*id.id_number, &*id.dob), ("P0000000A", "2000-01-01"));
    assert_eq!((&*id.last_name, &*id.first_name), ("OROZCO", "LEO"));

    let misread = right.replace('0', "O");
    assert!(accepted(misread.clone()).is_none());
    assert_eq!(fixed(&misread), right);
    assert!(accepted(fixed(&misread)).unwrap() == id);
    assert_eq!(fixed(right), right);

    // A wrong digit is still refused, with or without a zero read as O.
    for cell in [1, 9, 13, 19, 21, 27, 42, 43] {
        let mut row = misread.clone();
        row.replace_range(cell..cell + 1, "7");
        assert!(accepted(fixed(&row)).is_none(), "cell {cell}");
    }
    // Letters stay letters in the name row, in other numbers and in the
    // cells that may hold them.
    for row in [
        "P<PHLOROZCO<<LEO<<<<<<<<<<<<<<<<<<<<<<<<<<<<",
        "P<PHLRAOOLPHLO<<LEO<<<<<<<<<<<<<<<<<<<<<<<<<",
        "PPPHLOROZCO<<LEO<<<<<<<<<<<<<<<<<<<<<<<<<<<<",
        "EO1234567OXXX0001010F3001016<<<<<<<<<<<<<<04",
        "OO123456O6PHL1111111O1111111OOOOOOOOOOOOOO11",
    ] {
        assert_eq!(row.len(), 44);
        assert_eq!(fixed(row), row);
    }
}

#[test]
fn a_missed_middle_name_is_never_left_blank() {
    let page = |middle: &[&str]| {
        let mut text = vec![
            "PHILIPPINE IDENTIFICATION CARD",
            "1234-5678-1234-5678",
            "APELYIDO/LAST NAME",
            "EXAMPLE",
            "GIVEN NAMES",
            "TEST",
        ];
        text.extend(middle);
        text.extend(["DATE OF BIRTH", "MARCH 10, 1990"]);
        lines(&text)
    };
    let read = |a: &[Line], b: &[Line]| evaluate(a, b, today(), None);
    let named = page(&["MIDDLE NAME", "SAMPLE"]);
    let blank = page(&["MIDDLE NAME"]);
    assert_eq!(read(&named, &named).unwrap().middle_name, "SAMPLE");
    // The holder has none: the label is there with nothing under it.
    assert_eq!(read(&blank, &blank).unwrap().middle_name, "");
    // One clear reading is still enough, as for the other names.
    assert_eq!(read(&named, &blank).unwrap().middle_name, "SAMPLE");

    // The label was not read, with or without the name.
    let garbled = page(&["MXDXLE NXME", "SAMPLE"]);
    let missing = page(&[]);
    // The name was read, but too faintly to accept.
    let mut faint = page(&["MIDDLE NAME", "SAMPLE"]);
    faint[7].confidence = FIELD_MIN - 0.01;
    for (a, b) in [
        (&garbled, &garbled),
        (&missing, &missing),
        (&faint, &faint),
        (&faint, &blank),
        (&blank, &faint),
        (&faint, &garbled),
    ] {
        let issue = read(a, b).err().expect("a blank name was accepted");
        assert_eq!(issue.code, Reason::Name);
        assert_eq!(issue.fields_read, ["ID number", "Date of birth"]);
    }
}

#[test]
fn only_a_photo_without_any_known_id_is_turned() {
    let none = lines(&["OCR TEST", "NOTHING KNOWN"]);
    assert!(unrecognized(&none, &none));
    assert!(unrecognized(&[], &[]));
    for text in [
        &["DRIVER'S LICENSE"][..],
        &["PHILIPPINE NATIONAL ID"],
        &["PASSPORT"],
        &["PASSPORT", "DRIVER'S LICENSE"],
        &["SPECIMEN"],
    ] {
        assert!(!unrecognized(&lines(text), &none));
        assert!(!unrecognized(&none, &lines(text)));
    }
}

fn reason(result: Result<Identity, ScanIssue>) -> Reason {
    result.err().expect("scan should have failed").code
}

fn paper_page() -> Vec<Line> {
    lines(&[
        "PHILIPPINE IDENTIFICATION",
        "PCN: 1234-5678-1234-5678",
        "APELYIDO/LAST NAME",
        "EXAMPLE",
        "GIVEN NAMES",
        "TEST",
        "MIDDLE NAME",
        "SAMPLE",
    ])
}

fn qr() -> crate::ephil::Claims {
    crate::ephil::Claims {
        first: "TEST".into(),
        last: "EXAMPLE".into(),
        middle: "SAMPLE".into(),
        birth: "1998-08-05".into(),
        number: "1234567812345678".into(),
    }
}

#[test]
fn paper_id_requires_matching_print_and_qr() {
    let mut page = paper_page();
    let read = |page: &[Line], claims| evaluate(page, &[], today(), Some(claims));
    assert!(paper_layout(&page, &[]));
    let claims = qr();
    assert_eq!(read(&page, Ok(&claims)).unwrap().dob, "1998-08-05");
    assert_eq!(reason(read(&page, Err(Reason::PaperQr))), Reason::PaperQr);
    for index in [1, 3, 5, 7] {
        let old = page[index].text.clone();
        page[index].text = if index == 1 {
            "PCN: 1234-5678-1234-5679"
        } else {
            "DIFFERENT"
        }
        .into();
        assert_eq!(reason(read(&page, Ok(&claims))), Reason::PaperMismatch);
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
    assert_eq!(reason(read(&page, Ok(&claims))), Reason::PaperMismatch);
}

#[test]
fn paper_id_accepts_the_printed_n_for_an_enye_in_the_qr() {
    // The QR can hold Ñ as one character or as N with a combining tilde.
    for (last, middle) in [("DELA PEÑA", "MUÑOZ"), ("DELA PEN\u{303}A", "MUN\u{303}OZ")] {
        let claims = || crate::ephil::Claims {
            last: last.into(),
            middle: middle.into(),
            ..qr()
        };
        let printed = || {
            let mut page = paper_page();
            page[3].text = "DELA PENA".into();
            page[7].text = "MUNOZ".into();
            page
        };
        let id = evaluate(&printed(), &printed(), today(), Some(Ok(&claims()))).unwrap();
        // Keep the printed spelling. Every reading of this card must agree on it.
        assert_eq!((&*id.last_name, &*id.middle_name), ("DELA PENA", "MUNOZ"));
        assert!(consistent(&printed(), &id, true, today()));

        // One faint name is still confirmed by two complete readings.
        let mut faint = printed();
        faint[3].confidence = 0.71;
        let again = scan(&faint, &faint, today(), Some(Ok(claims())), false, || {
            Ok((printed(), printed()))
        })
        .unwrap();
        assert!(again == id);

        // No other letter is forgiven, and the number must still match.
        for (index, text) in [
            (3, "DELA PERA"),
            (3, "DELAPENA"),
            (7, "MUROZ"),
            (7, "MUOZ"),
            (5, "TESTN"),
            (1, "PCN: 1234-5678-1234-5679"),
        ] {
            let mut other = printed();
            other[index].text = text.into();
            assert_eq!(
                reason(evaluate(&other, &[], today(), Some(Ok(&claims())))),
                Reason::PaperMismatch
            );
        }
    }
}

fn no_retry() -> crate::Result<(Vec<Line>, Vec<Line>)> {
    panic!("the scanner should have made a final decision")
}

fn weak_name(index: usize) -> Vec<Line> {
    let mut page = paper_page();
    page[index].text = "MISREAD".into();
    page[index].confidence = 0.88;
    page
}

#[test]
fn paper_recovers_one_weak_or_unreadable_name_with_two_confirmations() {
    let good = paper_page();
    let accepted = scan(&good, &good, today(), Some(Ok(qr())), false, no_retry).unwrap();
    for index in [3, 5, 7] {
        let weak = weak_name(index);
        assert_eq!(
            reason(evaluate(&weak, &good, today(), Some(Ok(&qr())))),
            Reason::Conflict
        );
        for (first, second) in [(&weak, &good), (&good, &weak)] {
            let result = scan(first, second, today(), Some(Ok(qr())), false, || {
                Ok((paper_page(), paper_page()))
            })
            .unwrap();
            assert!(result == accepted);
        }
    }
    let mut faint = paper_page();
    faint[5].confidence = 0.71;
    let result = scan(&faint, &faint, today(), Some(Ok(qr())), false, || {
        Ok((paper_page(), paper_page()))
    })
    .unwrap();
    assert!(result == accepted);
}

#[test]
fn paper_does_not_retry_hard_failures_or_ambiguous_evidence() {
    let good = paper_page();
    let weak = weak_name(3);
    let reject = |first: &[Line], second: &[Line], claims, small| {
        assert!(matches!(
            scan(first, second, today(), claims, small, no_retry),
            Err(crate::Error::Rejected(_))
        ));
    };
    reject(&weak, &good, None, false);
    reject(&weak, &good, Some(Err(Reason::PaperSignature)), false);
    reject(&weak, &good, Some(Err(Reason::PaperQr)), false);
    reject(&weak, &good, Some(Ok(qr())), true);
    reject(&weak, &weak, Some(Ok(qr())), false);
    reject(&weak, &weak_name(5), Some(Ok(qr())), false);
    let mut strong = weak_name(3);
    strong[3].confidence = 0.99;
    reject(&strong, &good, Some(Ok(qr())), false);
    let mut wrong_number = weak_name(3);
    wrong_number[1].text = "PCN: 1234-5678-1234-5679".into();
    reject(&wrong_number, &good, Some(Ok(qr())), false);
    let mut duplicate = weak_name(3);
    duplicate.push(lines(&["PCN: 1234-5678-1234-5678"]).remove(0));
    reject(&duplicate, &good, Some(Ok(qr())), false);
    let mut wrong_birth = weak_name(3);
    let mut dates = lines(&["DATE OF BIRTH", "1999/01/01"]);
    for line in &mut dates {
        line.y += 220;
    }
    wrong_birth.extend(dates);
    reject(&wrong_birth, &good, Some(Ok(qr())), false);
    let mut ambiguous = weak_name(3);
    ambiguous.push(lines(&["APELYIDO/LAST NAME"]).remove(0));
    reject(&ambiguous, &good, Some(Ok(qr())), false);
    let mut specimen = weak_name(3);
    specimen.push(lines(&["SPECIMEN"]).remove(0));
    reject(&specimen, &good, Some(Ok(qr())), false);
}

#[test]
fn paper_rechecks_both_complete_reads_without_guessing_or_leaking_values() {
    let retry = |other| {
        scan(
            &weak_name(3),
            &paper_page(),
            today(),
            Some(Ok(qr())),
            false,
            || Ok((paper_page(), other)),
        )
        .err()
        .expect("both confirmations are mandatory")
    };
    let mut weak = paper_page();
    weak[3].confidence = 0.85;
    let crate::Error::Rejected(issue) = retry(weak) else {
        panic!()
    };
    assert!(issue.message.contains("last name"));
    assert!(!issue.message.contains("EXAMPLE"));
    for index in [1, 3, 5, 7] {
        let mut other = paper_page();
        other[index].text = if index == 1 {
            "PCN: 1234-5678-1234-5679"
        } else {
            "DIFFERENT"
        }
        .into();
        assert!(matches!(retry(other), crate::Error::Rejected(_)));
    }
    let mut incomplete = paper_page();
    incomplete.remove(5);
    assert!(matches!(retry(incomplete), crate::Error::Rejected(_)));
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
            "MIDDLE NAME",
            "SAMPLE",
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
