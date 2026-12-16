//! Printed ePhilID PH1 data is an untrusted extraction source. Account
//! activation still requires independent authentication of the original image.
use crate::Reason;
use image::{
    RgbImage,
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

pub(super) fn read(photo: &RgbImage) -> Result<Claims, Reason> {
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
    let mut decoder = quircs::Quirc::default();
    let mut candidate = None;
    // A pale print under laminate can hide the finder patterns.
    for threshold in [None, Some(180)] {
        if let Some(level) = threshold {
            for p in gray.pixels_mut() {
                p[0] = if p[0] < level { 0 } else { 255 };
            }
        }
        let mut detected = false;
        for grid in decoder
            .identify(gray.width() as usize, gray.height() as usize, &gray)
            .flatten()
        {
            let Ok(data) = grid.decode() else { continue };
            if detected || candidate.as_ref().is_some_and(|prev| prev != &data.payload) {
                return Err(Reason::Multiple);
            }
            detected = true;
            candidate = Some(data.payload);
        }
    }
    candidate.as_deref().and_then(parse).ok_or(Reason::PaperQr)
}

// Parse only the observed, length-delimited PH1 COSE_Sign1 profile. Bound
// every map and reject duplicate keys. Do not retain the embedded photograph.
fn parse(bytes: &[u8]) -> Option<Claims> {
    if bytes.len() > 4096 {
        return None;
    }
    let cbor = base45::decode(bytes.strip_prefix(b"PH1:")?).ok()?;
    let mut d = Decoder::new(&cbor);
    if d.tag().ok()?.as_u64() != 18 || d.array().ok()?? != 4 || d.bytes().ok()? != [0xa1, 1, 0x27] {
        return None;
    }
    if d.datatype().ok()? != minicbor::data::Type::Map {
        return None;
    }
    d.skip().ok()?;
    let payload = d.bytes().ok()?;
    let signature = d.bytes().ok()?;
    if signature.len() != 64 || signature.iter().all(|&b| b == 0) || d.position() != cbor.len() {
        return None;
    }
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
        let claims = parse(encode(&packet).as_bytes()).unwrap();
        assert_eq!(claims.last, "EXAMPLE");
        assert_eq!(claims.birth, "1998-08-05");
        for n in 0..packet.len() {
            assert!(parse(encode(&packet[..n]).as_bytes()).is_none());
        }
        packet.push(0);
        assert!(parse(encode(&packet).as_bytes()).is_none());
        assert!(parse(b"PH1:%%%").is_none());
        assert!(parse(b"https://example.invalid").is_none());
        assert!(parse(&[b'X'; 4097]).is_none());
    }
}
