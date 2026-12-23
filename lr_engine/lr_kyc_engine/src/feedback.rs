use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Resolution,
    TooLarge,
    Unrecognized,
    Multiple,
    Specimen,
    Expired,
    PaperQr,
    PaperSignature,
    PaperMismatch,
    PassportLines,
    PassportChecks,
    BirthDate,
    ExpiryDate,
    Number,
    Name,
    Portrait,
    Conflict,
}

impl Reason {
    pub fn message(self) -> &'static str {
        match self {
            Self::Resolution => {
                "Use the original photo at least 600 pixels wide and 300 pixels high. Fill the frame with one ID or just the passport photo page."
            }
            Self::TooLarge => {
                "This photo is too large. Use one up to 8 MB and 16 megapixels, or take it with the guided camera."
            }
            Self::Unrecognized => {
                "We couldn’t identify the document. Capture the whole front of a Philippine National ID, driver’s license or passport photo page."
            }
            Self::Multiple => "Show one ID at a time. Remove other documents from the frame.",
            Self::Specimen => {
                "This looks like a sample or an incomplete template. Use an original, valid document with real dates."
            }
            Self::Expired => "This document has expired. Use a current, unexpired ID.",
            Self::PaperQr => {
                "We couldn’t read the ePhilID QR code. Fill the frame with only the half that has the photo, names and QR code. Hold the camera straight above it."
            }
            Self::PaperSignature => {
                "We couldn’t verify the signature on this printed ePhilID. Please use another ID."
            }
            Self::PaperMismatch => {
                "We couldn’t match the paper ePhilID details to its QR code. Capture the printed names, PCN and QR code together."
            }
            Self::PassportLines => {
                "Keep both rows of characters at the bottom of the passport page sharp and visible, including their left and right ends."
            }
            Self::PassportChecks => {
                "The passport’s machine-readable lines didn’t pass their checks. Retake the whole photo page without glare."
            }
            Self::BirthDate => {
                "We couldn’t read a valid birth date. Keep the date and its label in focus."
            }
            Self::ExpiryDate => {
                "We couldn’t read a valid expiry date. Check the date and remove glare from that area."
            }
            Self::Number => {
                "We couldn’t confirm the document number. Keep every digit and its label visible."
            }
            Self::Name => {
                "We couldn’t confirm the name. Capture the full name and the labels above it."
            }
            Self::Portrait => {
                "We couldn’t confirm a single clear portrait on the ID. Use an original photo ID with the portrait fully visible."
            }
            Self::Conflict => {
                "The document details disagree. Lay one ID flat and take a sharp photo from directly above, with all four corners visible."
            }
        }
    }
}

/// Only non-sensitive field labels leave the engine on rejection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScanIssue {
    pub code: Reason,
    pub id_type: Option<&'static str>,
    pub message: &'static str,
    pub fields_read: Vec<&'static str>,
}

impl ScanIssue {
    pub(crate) fn new(code: Reason, id_type: Option<&'static str>) -> Self {
        Self {
            code,
            id_type,
            message: code.message(),
            fields_read: Vec::new(),
        }
    }
}
