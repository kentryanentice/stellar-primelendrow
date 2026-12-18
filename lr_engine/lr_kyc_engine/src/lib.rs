//! In-memory KYC processing for PrimeLendRow.
mod document;
mod ephil;
mod face;
mod feedback;
mod framing;
mod ocr;
mod presentation;

pub use document::Identity;
pub use face::{Challenge, Motion, Pose};
pub use feedback::{Reason, ScanIssue};
use image::{DynamicImage, ImageDecoder, ImageReader, Limits, RgbImage};
use ort::{environment::Environment, session::Session, value::Tensor};
use sha2::{Digest, Sha256};
use std::{io::Cursor, path::Path};

#[derive(Debug, PartialEq)]
pub enum Error {
    Configuration,
    Image,
    Document,
    Rejected(ScanIssue),
    Face,
    NoFace,
    FaceMismatch,
    FaceInconsistent,
    Motion,
    Presentation,
}
type Result<T> = std::result::Result<T, Error>;

pub struct Engine {
    ephil_key: Option<ed25519_dalek::VerifyingKey>,
    replay: face::ReplayWindow,
    detector: Session,
    reader: Session,
    alphabet: Vec<char>,
    faces: Session,
    encoder: Session,
    presentation: [Session; 2],
}

fn file(root: &Path, name: &str, digest: &str) -> Result<Vec<u8>> {
    let data = std::fs::read(root.join(name)).map_err(|_| Error::Configuration)?;
    if hex::encode(Sha256::digest(&data)) != digest {
        return Err(Error::Configuration);
    }
    Ok(data)
}

impl Engine {
    pub fn load(root: &Path) -> Result<Self> {
        // Reject missing model directories before initializing the process-wide runtime.
        let dict = file(
            root,
            "en_dict.txt",
            "5662df9d2d03f0e8ca0d3b0649d6acbab904b6a14b3d3521463c71c37c668ce3",
        )?;
        let env = ort::init()
            .with_telemetry(false)
            .build()
            .map_err(|_| Error::Configuration)?;
        let model = |name, hash| session(&env, &file(root, name, hash)?);
        let mut alphabet = vec!['\0'];
        alphabet.extend(
            std::str::from_utf8(&dict)
                .map_err(|_| Error::Configuration)?
                .lines()
                .filter_map(|s| s.chars().next()),
        );
        alphabet.push(' ');
        Ok(Self {
            ephil_key: None,
            replay: face::ReplayWindow::default(),
            detector: model(
                "det.onnx",
                "d2a7720d45a54257208b1e13e36a8479894cb74155a5efe29462512d42f49da9",
            )?,
            reader: model(
                "rec.onnx",
                "ef7abd8bd3629ae57ea2c28b425c1bd258a871b93fd2fe7c433946ade9b5d9ea",
            )?,
            faces: model(
                "face_detection_yunet_2023mar.onnx",
                "8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4",
            )?,
            encoder: model(
                "face_recognition_sface_2021dec.onnx",
                "0ba9fbfa01b5270c96627c4ef784da859931e02f04419c829e83484087c34e79",
            )?,
            presentation: [
                model(
                    "2.7_80x80_MiniFASNetV2.onnx",
                    "0cbe5caec95c31de9d2ef845cb85407d76aecd1b6a2c0e343f7d35306bfbccb8",
                )?,
                model(
                    "4_0_0_80x80_MiniFASNetV1SE.onnx",
                    "a25886a85cdcfa2c4ea23edb71de35f250c17827b4cadd253a972b28c80fdf1e",
                )?,
            ],
            alphabet,
        })
    }

    pub fn set_ephil_key(&mut self, hex_key: &str) -> Result<()> {
        let bytes = hex::decode(hex_key.trim()).map_err(|_| Error::Configuration)?;
        let key = ed25519_dalek::VerifyingKey::from_bytes(
            bytes
                .as_slice()
                .try_into()
                .map_err(|_| Error::Configuration)?,
        )
        .map_err(|_| Error::Configuration)?;
        if key.is_weak() {
            return Err(Error::Configuration);
        }
        self.ephil_key = Some(key);
        Ok(())
    }

    pub fn scan(&mut self, bytes: &[u8], today: chrono::NaiveDate) -> Result<Identity> {
        self.scan_with_source(bytes, today).map(|(id, _)| id)
    }

    pub fn scan_with_source(
        &mut self,
        bytes: &[u8],
        today: chrono::NaiveDate,
    ) -> Result<(Identity, bool)> {
        let photo = decode(bytes, true)?;
        let first = self.read(&photo)?;
        let enhanced = self.read_pass(&photo, true)?;
        let paper = document::paper_layout(&first, &enhanced);
        let small = photo.width() < 600;
        let original = self
            .read_identity(&photo, &first, &enhanced, today, paper, None)
            .map_err(|mut err| {
                if small
                    && let Error::Rejected(issue) = &mut err
                    && !matches!(
                        issue.code,
                        Reason::Expired
                            | Reason::Specimen
                            | Reason::PassportChecks
                            | Reason::PaperSignature
                    )
                {
                    issue.code = Reason::Resolution;
                    issue.message = Reason::Resolution.message();
                }
                err
            });
        let (identity, paper, frame) = match original {
            Err(Error::Rejected(issue))
                if !small
                    && can_rectify(issue.code, paper)
                    && let Some(frame) = framing::detect(&photo) =>
            {
                if !frame.large_enough() {
                    return Err(Error::Rejected(ScanIssue::new(
                        Reason::Resolution,
                        issue.id_type,
                    )));
                }
                let Some(corrected) = frame.rectify(&photo) else {
                    return Err(Error::Rejected(issue));
                };
                let normal = self.read(&corrected)?;
                let contrast = self.read_pass(&corrected, true)?;
                let corrected_paper = document::paper_layout(&normal, &contrast);
                let result = self.read_identity(
                    &corrected,
                    &normal,
                    &contrast,
                    today,
                    corrected_paper,
                    Some(&photo),
                );
                let id = document::layout::View {
                    photo: &corrected,
                    first: &normal,
                    second: &contrast,
                    today,
                }
                .refine(self, result, Some(&photo))?;
                if (paper && !corrected_paper)
                    || !document::consistent(&first, &id, corrected_paper, today)
                    || !document::consistent(&enhanced, &id, corrected_paper, today)
                {
                    return Err(Error::Rejected(ScanIssue::new(
                        Reason::Conflict,
                        issue.id_type,
                    )));
                }
                (id, corrected_paper, Some(frame))
            }
            result => {
                let id = document::layout::View {
                    photo: &photo,
                    first: &first,
                    second: &enhanced,
                    today,
                }
                .refine(self, result, None)?;
                (id, paper, None)
            }
        };
        let id_type = match identity.id_type.as_str() {
            "philsys" => "philsys",
            "passport" => "passport",
            "drivers-license" => "drivers-license",
            _ => return Err(Error::Document),
        };
        if small {
            return Err(Error::Rejected(ScanIssue::new(
                Reason::Resolution,
                Some(id_type),
            )));
        }
        self.face(&photo)
            .and_then(|face| {
                if frame.as_ref().is_some_and(|f| !face.on_document(f)) {
                    Err(Error::Face)
                } else {
                    Ok(())
                }
            })
            .map_err(|err| {
                if matches!(err, Error::Face | Error::NoFace) {
                    let mut issue = ScanIssue::new(Reason::Portrait, Some(id_type));
                    issue.fields_read = vec!["Name", "ID number", "Date of birth"];
                    if identity.expiry.is_some() {
                        issue.fields_read.push("Expiry date")
                    }
                    Error::Rejected(issue)
                } else {
                    err
                }
            })?;
        Ok((identity, paper))
    }

    fn read_identity(
        &mut self,
        photo: &RgbImage,
        first: &[ocr::Line],
        enhanced: &[ocr::Line],
        today: chrono::NaiveDate,
        paper: bool,
        full_scene: Option<&RgbImage>,
    ) -> Result<Identity> {
        let claims = paper.then(|| ephil::read(photo, self.ephil_key.as_ref(), full_scene));
        document::scan(first, enhanced, today, claims, photo.width() < 600, || {
            self.retry_paper(photo)
        })
    }
}

// One additional view only. A failed signature, check digit, conflict, or
// other substantive rejection must never become a search for a passing crop.
fn can_rectify(reason: Reason, paper: bool) -> bool {
    if paper {
        return reason == Reason::PaperQr;
    }
    matches!(
        reason,
        Reason::Unrecognized
            | Reason::Name
            | Reason::Number
            | Reason::BirthDate
            | Reason::ExpiryDate
            | Reason::PassportLines
    )
}

fn session(env: &Environment, data: &[u8]) -> Result<Session> {
    Session::builder(env)
        .map_err(|_| Error::Configuration)?
        .with_intra_threads(2)
        .map_err(|_| Error::Configuration)?
        .commit_from_memory(data)
        .map_err(|_| Error::Configuration)
}

fn decode(bytes: &[u8], document: bool) -> Result<RgbImage> {
    if bytes.len() > if document { 8 << 20 } else { 2 << 20 } {
        return Err(Error::Image);
    }
    let mut input = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| Error::Image)?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(6000);
    limits.max_image_height = Some(6000);
    limits.max_alloc = Some(96 << 20);
    input.limits(limits);
    let mut decoder = input.into_decoder().map_err(|_| Error::Image)?;
    let (w, h) = decoder.dimensions();
    if document && (w.min(h) < 300 || w.max(h) < 480) {
        return Err(Error::Rejected(ScanIssue::new(Reason::Resolution, None)));
    }
    if w.min(h) < 300 || w as u64 * h as u64 > if document { 16_000_000 } else { 2_100_000 } {
        return Err(Error::Image);
    }
    let orientation = decoder.orientation().map_err(|_| Error::Image)?;
    let mut img = DynamicImage::from_decoder(decoder).map_err(|_| Error::Image)?;
    img.apply_orientation(orientation);
    Ok(img.into_rgb8())
}

fn tensor(img: &RgbImage, bgr: bool, normalize: impl Fn(usize, f32) -> f32) -> Result<Tensor<f32>> {
    let (w, h) = (img.width() as usize, img.height() as usize);
    let mut input = vec![0.; 3 * w * h];
    for (i, pixel) in img.pixels().enumerate() {
        for c in 0..3 {
            input[c * w * h + i] = normalize(c, pixel[if bgr { 2 - c } else { c }] as f32);
        }
    }
    Tensor::from_array(([1, 3, h, w], input)).map_err(|_| Error::Configuration)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_missing_reads_are_eligible_for_perspective_correction() {
        for reason in [
            Reason::Multiple,
            Reason::Conflict,
            Reason::Expired,
            Reason::Specimen,
            Reason::PaperSignature,
            Reason::PaperMismatch,
            Reason::PassportChecks,
            Reason::Resolution,
            Reason::Portrait,
        ] {
            assert!(!can_rectify(reason, false));
            assert!(!can_rectify(reason, true));
        }
        assert!(!can_rectify(Reason::Name, true));
        assert!(can_rectify(Reason::PaperQr, true));
        assert!(can_rectify(Reason::PassportLines, false));
    }

    #[test]
    fn refuses_header_only_and_missing_models() {
        assert!(matches!(decode(&[255, 216, 255], true), Err(Error::Image)));
        assert!(matches!(
            Engine::load(Path::new("missing")),
            Err(Error::Configuration)
        ));
    }
    fn check_corrected_camera_photo(engine: &mut Engine) {
        let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 16).unwrap();
        let labels = decode(include_bytes!("document/synthetic-labels.png"), true).unwrap();
        // Project fictional print onto a dark tabletop. The far edge is
        // ten percent shorter. No source image from an applicant is used.
        let scene = RgbImage::from_fn(1920, 1200, |x, y| {
            let t = (y as f32 - 200.) / 800.;
            let z = 1. - 0.1 * t;
            let u = (x as f32 - 960.) / z + 600.;
            let v = 720. * t / z;
            image::imageops::interpolate_bilinear(&labels, u, v).unwrap_or(image::Rgb([56; 3]))
        });
        let mut bytes = Cursor::new(Vec::new());
        scene
            .write_to(&mut bytes, image::ImageFormat::Jpeg)
            .unwrap();
        let input = decode(bytes.get_ref(), true).unwrap();
        let corrected = framing::detect(&input).unwrap().rectify(&input).unwrap();
        let normal = engine.read(&corrected).unwrap();
        let enhanced = engine.read_pass(&corrected, true).unwrap();
        let id = document::evaluate(&normal, &enhanced, today, None).unwrap();
        assert_eq!(id.last_name, "EXAMPLE");
        assert_eq!(id.dob, "1998-08-05");
        assert_eq!(id.id_number, "1234567812345678");
        let result = engine.scan(bytes.get_ref(), today);
        assert!(
            matches!(
                result,
                Err(Error::Rejected(ScanIssue {
                    code: Reason::Portrait,
                    ..
                }))
            ),
            "{:?}",
            result.err()
        );
    }

    #[test]
    #[ignore = "requires KYC_MODEL_DIR"]
    fn models() {
        let mut engine = Engine::load(Path::new(&std::env::var("KYC_MODEL_DIR").unwrap())).unwrap();
        assert_eq!(
            engine.set_ephil_key(&"00".repeat(32)),
            Err(Error::Configuration)
        );
        assert_eq!(engine.set_ephil_key("malformed"), Err(Error::Configuration));
        let blank = RgbImage::new(640, 480);
        let mut bytes = Cursor::new(Vec::new());
        blank
            .write_to(&mut bytes, image::ImageFormat::Jpeg)
            .unwrap();
        let frames = std::array::from_fn(|_| bytes.get_ref().clone());
        assert_eq!(
            engine.check_movement(&mut Motion::default(), Pose::Front, &frames, 0.4),
            Err(Error::NoFace)
        );
        assert!(engine.read(&blank).unwrap().is_empty());
        assert!(matches!(engine.face(&blank), Err(Error::NoFace)));
        check_corrected_camera_photo(&mut engine);
        document::tests::check_field_recovery(&mut engine);
        let embedding = engine.encode(&RgbImage::new(112, 112)).unwrap();
        assert_eq!(embedding.len(), 128);
        let scores = engine
            .presentation_scores(&blank, [200., 80., 190., 220.])
            .unwrap();
        assert!(scores.iter().all(|p| (0.0..=1.0).contains(p)));
        // Fictional printed labels without a portrait exercise both OCR models.
        let sample = include_bytes!("document/synthetic-labels.png");
        let rows = engine.read(&decode(sample, true).unwrap()).unwrap();
        let id = document::parse(&rows, chrono::Utc::now().date_naive()).unwrap();
        assert_eq!(id.last_name, "EXAMPLE");
        assert_eq!(id.dob, "1998-08-05");
        assert_eq!(id.id_number, "1234567812345678");
        assert!(matches!(
            engine.scan(sample, chrono::Utc::now().date_naive()),
            Err(Error::Rejected(ScanIssue {
                code: Reason::Portrait,
                ..
            }))
        ));
        let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 16).unwrap();
        for (fixture, kind, number, dob) in [
            (
                include_bytes!("document/synthetic-month.png").as_slice(),
                "philsys",
                "6789101123453210",
                "1990-03-10",
            ),
            (
                include_bytes!("document/synthetic-license.png").as_slice(),
                "drivers-license",
                "N1230654320",
                "1980-11-10",
            ),
        ] {
            let image = decode(fixture, true).unwrap();
            let normal = engine.read(&image).unwrap();
            let enhanced = engine.read_pass(&image, true).unwrap();
            let id = document::evaluate(&normal, &enhanced, today, None).unwrap();
            assert_eq!(id.id_type, kind);
            assert_eq!(id.id_number, number);
            assert_eq!(id.first_name, "TEST");
            assert_eq!(id.last_name, "ALPHA");
            assert_eq!(id.dob, dob);
        }
    }
}
