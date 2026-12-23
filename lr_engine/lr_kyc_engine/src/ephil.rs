//! PH1 extraction and optional verification against a pinned issuer public key.
//! A valid signed payload alone does not authenticate the printed photo or holder.
use crate::Reason;
use ed25519_dalek::{Signature, VerifyingKey};
use image::{
    GrayImage, RgbImage,
    imageops::{FilterType, grayscale, resize},
};
use minicbor::Decoder;

pub(super) struct Claims {
    pub number: String,
    pub last: String,
    pub first: String,
    pub middle: String,
    pub birth: String,
}

pub(super) fn read(
    photo: &RgbImage,
    key: Option<&VerifyingKey>,
    full_scene: Option<&RgbImage>,
) -> Result<Claims, Reason> {
    let candidate = payload(photo)?.ok_or(Reason::PaperQr)?;
    // Cropping must not hide another decodable QR in the full scene.
    if let Some(original) = full_scene
        && let Some(other) = payload(original)?
        && other != candidate
    {
        return Err(Reason::Multiple);
    }
    parse(&candidate, key)
}

fn payload(photo: &RgbImage) -> Result<Option<Vec<u8>>, Reason> {
    let long = photo.width().max(photo.height());
    let mut gray = if long > 1800 {
        grayscale(&resize(
            photo,
            photo.width() * 1800 / long,
            photo.height() * 1800 / long,
            FilterType::Triangle,
        ))
    } else {
        grayscale(photo)
    };
    let mut codes = Codes::default();
    codes.look(&gray)?;
    // A pale print under laminate can hide the finder patterns.
    for p in gray.pixels_mut() {
        p[0] = if p[0] < 180 { 0 } else { 255 };
    }
    codes.look(&gray)?;
    if codes.payload.is_none() {
        // This code is about 97 squares wide, so at 1800 pixels a square can
        // be too small to tell apart. Look twice more at larger sizes.
        let gray = grayscale(photo);
        let at = |side: u32| {
            let (w, h) = (photo.width() * side / long, photo.height() * side / long);
            resize(&gray, w.max(1), h.max(1), FilterType::CatmullRom)
        };
        codes.look(&at(4000))?;
        codes.look(&even_light(at(3000)))?;
    }
    Ok(codes.payload)
}

#[derive(Default)]
struct Codes {
    decoder: quircs::Quirc,
    payload: Option<Vec<u8>>,
}

impl Codes {
    // Every look must agree on one code. Two different codes stop the scan.
    fn look(&mut self, gray: &GrayImage) -> Result<(), Reason> {
        let mut detected = false;
        for grid in self
            .decoder
            .identify(gray.width() as usize, gray.height() as usize, gray)
            .flatten()
        {
            let Ok(data) = grid.decode() else { continue };
            if detected
                || self
                    .payload
                    .as_ref()
                    .is_some_and(|prev| prev != &data.payload)
            {
                return Err(Reason::Multiple);
            }
            detected = true;
            self.payload = Some(data.payload);
        }
        Ok(())
    }
}

// Black or white against the average brightness around each pixel, so that a
// shadow across the code does not turn half of it black.
fn even_light(mut gray: GrayImage) -> GrayImage {
    let (w, h) = gray.dimensions();
    let coarse = resize(
        &gray,
        (w / 60).max(1),
        (h / 60).max(1),
        FilterType::Triangle,
    );
    let around = resize(&coarse, w, h, FilterType::Triangle);
    for (p, light) in gray.pixels_mut().zip(around.pixels()) {
        p[0] = if p[0].saturating_add(4) < light[0] {
            0
        } else {
            255
        };
    }
    gray
}

// Parse only the observed, length-delimited PH1 COSE_Sign1 profile. Bound
// every map and reject duplicate keys. Do not retain the embedded photograph.
fn envelope(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() > 4096 {
        return None;
    }
    let cbor = base45::decode(bytes.strip_prefix(b"PH1:")?).ok()?;
    Some(cbor)
}

fn parts(cbor: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let mut d = Decoder::new(cbor);
    if d.tag().ok()?.as_u64() != 18 || d.array().ok()?? != 4 {
        return None;
    }
    let protected = d.bytes().ok()?;
    // The observed profile has exactly one protected header, alg = EdDSA.
    if protected != [0xa1, 1, 0x27] {
        return None;
    }
    // Only ancillary unprotected headers are allowed. Never select a key or
    // change the algorithm based on untrusted QR contents.
    let count = d.map().ok()??;
    if count > 8 {
        return None;
    }
    let mut seen = std::collections::HashSet::new();
    for _ in 0..count {
        let label = d.i32().ok()?;
        if matches!(label, 1 | 2) || !seen.insert(label) {
            return None;
        }
        d.skip().ok()?;
    }
    let payload = d.bytes().ok()?;
    let signature = d.bytes().ok()?;
    if signature.len() != 64 || signature.iter().all(|&b| b == 0) || d.position() != cbor.len() {
        return None;
    }
    Some((protected, payload, signature))
}

fn parse(bytes: &[u8], key: Option<&VerifyingKey>) -> Result<Claims, Reason> {
    let cbor = envelope(bytes).ok_or(Reason::PaperQr)?;
    let (protected, payload, signature) = parts(&cbor).ok_or(Reason::PaperQr)?;
    if let Some(key) = key {
        // RFC 9052 §4.4, COSE_Sign1 with empty external AAD. Preserve the
        // original byte strings, including the exact encoded claims.
        let mut signed = minicbor::Encoder::new(Vec::new());
        signed
            .array(4)
            .and_then(|e| e.str("Signature1"))
            .and_then(|e| e.bytes(protected))
            .and_then(|e| e.bytes(&[]))
            .and_then(|e| e.bytes(payload))
            .map_err(|_| Reason::PaperSignature)?;
        let sig = Signature::from_slice(signature).map_err(|_| Reason::PaperSignature)?;
        key.verify_strict(&signed.into_writer(), &sig)
            .map_err(|_| Reason::PaperSignature)?;
    }
    parse_claims(payload).ok_or(Reason::PaperQr)
}

fn parse_claims(payload: &[u8]) -> Option<Claims> {
    let mut d = Decoder::new(payload);
    let count = d.map().ok()??;
    if count > 12 {
        return None;
    }
    let mut claims = None;
    let mut seen = std::collections::HashSet::new();
    for _ in 0..count {
        let key = d.i32().ok()?;
        if !seen.insert(key) {
            return None;
        }
        if key == 169 {
            let mut fields = subject_fields(&mut d)?;
            let number = fields.remove("PCN")?;
            let birth = fields.remove("DOB")?;
            if number.len() != 16
                || !number.bytes().all(|c| c.is_ascii_digit())
                || birth.len() != 10
                || birth.parse::<chrono::NaiveDate>().ok()?.to_string() != birth
            {
                return None;
            }
            claims = Some(Claims {
                number: number.into(),
                birth: birth.into(),
                first: fields.remove("fn")?.trim().to_uppercase(),
                last: fields.remove("ln")?.trim().to_uppercase(),
                middle: fields.remove("mn").unwrap_or("").trim().to_uppercase(),
            });
        } else {
            d.skip().ok()?;
        }
    }
    if d.position() != payload.len() {
        return None;
    }
    claims
}

fn subject_fields<'a>(d: &mut Decoder<'a>) -> Option<std::collections::HashMap<&'a str, &'a str>> {
    let count = d.map().ok()??;
    if count > 12 {
        return None;
    }
    let mut result = None;
    let mut seen = std::collections::HashSet::new();
    for _ in 0..count {
        let key = d.str().ok()?;
        if !seen.insert(key) {
            return None;
        }
        if key != "sb" {
            d.skip().ok()?;
            continue;
        }
        let n = d.map().ok()??;
        if n > 20 {
            return None;
        }
        let mut data = std::collections::HashMap::new();
        for _ in 0..n {
            let k = d.str().ok()?;
            let v = d.str().ok()?;
            if v.len() > 256 || data.insert(k, v).is_some() {
                return None;
            }
        }
        result = Some(data);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_only_well_formed_paper_claims() {
        // Fictional data and an inert signature-shaped byte string. This
        // exercises extraction only. No signature can authorize enrollment here.
        let payload=b"\xa1\x18\xa9\xa1\x62sb\xa5\x62fn\x64TEST\x62ln\x67EXAMPLE\x62mn\x60\x63DOB\x6a1998-08-05\x63PCN\x701234567812345678";
        let mut packet = vec![
            0xd2,
            0x84,
            0x43,
            0xa1,
            0x01,
            0x27,
            0xa0,
            0x58,
            payload.len() as u8,
        ];
        packet.extend_from_slice(payload);
        packet.extend([0x58, 64]);
        packet.extend([1; 64]);
        let encode = |buf: &[u8]| format!("PH1:{}", base45::encode(buf));
        let claims = parse(encode(&packet).as_bytes(), None).unwrap();
        assert_eq!(claims.last, "EXAMPLE");
        assert_eq!(claims.birth, "1998-08-05");
        for n in 0..packet.len() {
            assert!(parse(encode(&packet[..n]).as_bytes(), None).is_err());
        }
        use ed25519_dalek::{Signer, SigningKey};
        let issuer = SigningKey::from_bytes(&[42; 32]);
        let key = issuer.verifying_key();
        let checked = |p: &[u8]| parse(encode(p).as_bytes(), Some(&key));
        assert!(matches!(checked(&packet), Err(Reason::PaperSignature)));
        // Independently assemble the expected signature input.
        let mut msg = b"\x84\x6aSignature1\x43\xa1\x01\x27\x40\x58".to_vec();
        msg.push(payload.len() as u8);
        msg.extend(payload);
        let start = packet.len() - 64;
        packet[start..].copy_from_slice(&issuer.sign(&msg).to_bytes());
        assert!(checked(&packet).is_ok());
        let other = SigningKey::from_bytes(&[13; 32]).verifying_key();
        assert!(matches!(
            parse(encode(&packet).as_bytes(), Some(&other)),
            Err(Reason::PaperSignature)
        ));
        packet[start - 3] ^= 1;
        assert!(matches!(checked(&packet), Err(Reason::PaperSignature)));
        packet.push(0);
        assert!(parse(encode(&packet).as_bytes(), None).is_err());
        assert!(parse(b"PH1:%%%", None).is_err());
        assert!(parse(b"https://example.invalid", None).is_err());
        assert!(parse(&[b'X'; 4097], None).is_err());
    }
}
