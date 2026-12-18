//! Server-selected evidence policy. Local checks never establish issuer
//! authenticity. Signed assertions are verified here without network access.
use super::shared::{INVALID, UNAVAILABLE};
use crate::api::users::shared::E;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, VerifyingKey};
use lr_kyc_engine::Identity;
use reqwest::{Client, Url, redirect::Policy};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{env, time::Duration};
use uuid::Uuid;

pub(super) enum Verifier {
    Local,
    Testnet,
    Signed(VerifyingKey),
    Service(Service),
}

pub(super) struct Service {
    url: Url,
    token: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Attestation {
    payload: String,
    signature: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Mode {
    Local,
    Testnet,
    Signed,
    Service,
}

impl Mode {
    pub(super) fn enrollment(self) -> Option<&'static str> {
        match self {
            Self::Testnet => Some("testnet"),
            Self::Signed => Some("signed"),
            Self::Service => Some("service"),
            Self::Local => None,
        }
    }

    pub(super) fn challenge(self, left: bool) -> lr_kyc_engine::Challenge {
        match self {
            Self::Signed => lr_kyc_engine::Challenge::Signed { turn_left: left },
            Self::Local | Self::Testnet | Self::Service => {
                lr_kyc_engine::Challenge::Browser { left_first: left }
            }
        }
    }
}

pub(super) enum Outcome {
    Checked,
    Testnet,
    Authenticated { subject: String },
}

#[derive(Serialize)]
struct Request {
    challenge: Uuid,
    turn: &'static str,
    poses: [&'static str; 3],
    document: String,
    captures: [String; 3],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    challenge: Uuid,
    request_sha256: String,
    authentic_document: bool,
    issuer_verified: bool,
    live_person: bool,
    injection_checks_passed: bool,
    identity: Identity,
    // A stable opaque identifier across document types, never a name or a number printed on the card.
    subject: String,
}

impl Decision {
    fn accept(self, id: Uuid, digest: &str, identity: &Identity) -> Result<String, E> {
        if self.challenge != id
            || self.request_sha256 != digest
            || !self.authentic_document
            || !self.issuer_verified
            || !self.live_person
            || !self.injection_checks_passed
            || &self.identity != identity
            || !(16..=128).contains(&self.subject.len())
            || !self
                .subject
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        {
            return Err(INVALID);
        }
        Ok(self.subject)
    }
}

impl Verifier {
    pub(super) fn configured() -> Result<Self, &'static str> {
        if super::testnet::enabled()? {
            return Ok(Self::Testnet);
        }
        let get = |key| match env::var(key) {
            Ok(s) => Ok(Some(s)),
            Err(env::VarError::NotPresent) => Ok(None),
            Err(_) => Err("KYC configuration is not UTF-8"),
        };
        Self::from_settings(
            get("KYC_ATTESTATION_PUBLIC_KEY")?,
            get("KYC_VERIFIER_URL")?,
            get("KYC_VERIFIER_TOKEN")?,
        )
    }

    fn from_settings(
        public_key: Option<String>,
        url: Option<String>,
        token: Option<String>,
    ) -> Result<Self, &'static str> {
        let (url, token) = match (public_key, url, token) {
            (None, None, None) => return Ok(Self::Local),
            (Some(encoded), None, None) => {
                let invalid =
                    "KYC_ATTESTATION_PUBLIC_KEY must be a valid Ed25519 public key in hex";
                let bytes: [u8; 32] = hex::decode(encoded.trim())
                    .ok()
                    .and_then(|v| v.try_into().ok())
                    .ok_or(invalid)?;
                let key = VerifyingKey::from_bytes(&bytes).map_err(|_| invalid)?;
                if key.is_weak() {
                    return Err(invalid);
                }
                return Ok(Self::Signed(key));
            }
            (None, Some(url), Some(token)) => (url, token),
            (Some(_), _, _) => {
                return Err("Choose either KYC_ATTESTATION_PUBLIC_KEY or the HTTPS verifier");
            }
            _ => {
                return Err(
                    "KYC_VERIFIER_URL and KYC_VERIFIER_TOKEN must be set together or both omitted",
                );
            }
        };
        let url = Url::parse(&url).map_err(|_| "Invalid KYC_VERIFIER_URL")?;
        if url.scheme() != "https"
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || token.trim().len() < 32
        {
            return Err("Check the verifier HTTPS URL and bearer token");
        }
        Ok(Self::Service(Service { url, token }))
    }

    pub(super) fn mode(&self) -> Mode {
        match self {
            Self::Local => Mode::Local,
            Self::Testnet => Mode::Testnet,
            Self::Signed(_) => Mode::Signed,
            Self::Service(_) => Mode::Service,
        }
    }

    pub(super) async fn check(
        &self,
        id: Uuid,
        left: bool,
        identity: &Identity,
        document: &[u8],
        frames: &[Vec<u8>; 3],
        attestation: Option<Attestation>,
    ) -> Result<Outcome, E> {
        let subject = match (self, attestation) {
            (Self::Local, None) => return Ok(Outcome::Checked),
            (Self::Testnet, None) => return Ok(Outcome::Testnet),
            (Self::Signed(key), Some(proof)) => {
                let digest = capture_digest(left, document, frames);
                proof.verify(key)?.accept(id, &digest, identity)?
            }
            (Self::Service(service), None) => {
                service.check(id, left, identity, document, frames).await?
            }
            _ => return Err(INVALID),
        };
        Ok(Outcome::Authenticated { subject })
    }
}

// Bind the assertion to the exact ordered evidence. All four digests are fixed
// width. The signed payload also includes the server's one-use attempt UUID.
fn capture_digest(left: bool, document: &[u8], frames: &[Vec<u8>; 3]) -> String {
    let mut hash = Sha256::new();
    hash.update(b"PrimeLendRow/capture/v1\0");
    hash.update([u8::from(left)]);
    hash.update(Sha256::digest(document));
    for frame in frames {
        hash.update(Sha256::digest(frame));
    }
    hex::encode(hash.finalize())
}

const DOMAIN: &[u8] = b"PrimeLendRow/kyc-evidence/v1\0";

impl Attestation {
    fn verify(self, key: &VerifyingKey) -> Result<Decision, E> {
        if self.payload.len() > 22_000 || self.signature.len() != 88 {
            return Err(INVALID);
        }
        let payload = STANDARD.decode(self.payload).map_err(|_| INVALID)?;
        let signature = STANDARD.decode(self.signature).map_err(|_| INVALID)?;
        let signature = Signature::from_slice(&signature).map_err(|_| INVALID)?;
        key.verify_strict(&[DOMAIN, &payload].concat(), &signature)
            .map_err(|_| INVALID)?;
        serde_json::from_slice(&payload).map_err(|_| INVALID)
    }
}

impl Service {
    async fn check(
        &self,
        id: Uuid,
        left: bool,
        identity: &Identity,
        document: &[u8],
        frames: &[Vec<u8>; 3],
    ) -> Result<String, E> {
        let body = serde_json::to_vec(&Request {
            challenge: id,
            turn: if left { "left" } else { "right" },
            poses: Mode::Service.challenge(left).poses(),
            document: STANDARD.encode(document),
            captures: frames.each_ref().map(|bytes| STANDARD.encode(bytes)),
        })
        .map_err(|_| UNAVAILABLE)?;
        let digest = hex::encode(Sha256::digest(&body));
        let client = Client::builder()
            .https_only(true)
            .redirect(Policy::none())
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|_| UNAVAILABLE)?;
        let mut res = client
            .post(self.url.clone())
            .bearer_auth(&self.token)
            .header("Content-Type", "application/json")
            .header("Cache-Control", "no-store")
            .body(body)
            .send()
            .await
            .map_err(|_| UNAVAILABLE)?;
        if res.status() != reqwest::StatusCode::OK {
            return Err(UNAVAILABLE);
        }
        let mut data = Vec::new();
        while let Some(chunk) = res.chunk().await.map_err(|_| UNAVAILABLE)? {
            if data.len() + chunk.len() > 16384 {
                return Err(UNAVAILABLE);
            }
            data.extend_from_slice(&chunk);
        }
        serde_json::from_slice::<Decision>(&data)
            .map_err(|_| UNAVAILABLE)?
            .accept(id, &digest, identity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn browser_and_signed_app_use_their_assigned_capture_order() {
        for mode in [Mode::Local, Mode::Service] {
            assert_eq!(mode.challenge(true).poses(), ["left", "right", "front"]);
            assert_eq!(mode.challenge(false).poses(), ["right", "left", "front"]);
        }
        assert_eq!(
            Mode::Signed.challenge(true).poses(),
            ["front", "left", "front"]
        );
        assert_eq!(
            Mode::Signed.challenge(false).poses(),
            ["front", "right", "front"]
        );
    }

    #[test]
    fn no_remote_credentials_needed_for_local_checks() {
        let config = Verifier::from_settings;
        assert!(matches!(config(None, None, None), Ok(Verifier::Local)));
        assert!(config(None, Some("https://example.invalid".into()), None).is_err());
        assert!(config(None, None, Some("x".repeat(32))).is_err());
        assert!(config(Some("00".repeat(32)), None, None).is_err());
        assert!(
            config(
                None,
                Some("http://example.invalid".into()),
                Some("x".repeat(32))
            )
            .is_err()
        );
        assert!(matches!(
            config(
                None,
                Some("https://example.invalid".into()),
                Some("x".repeat(32))
            ),
            Ok(Verifier::Service(_))
        ));
    }

    #[tokio::test]
    async fn signed_evidence_is_bound_to_the_attempt_document_and_ordered_captures() {
        let key = SigningKey::from_bytes(&[8; 32]);
        let verifier = Verifier::from_settings(
            Some(hex::encode(key.verifying_key().as_bytes())),
            None,
            None,
        )
        .unwrap();
        let id = Uuid::new_v4();
        let doc = b"synthetic document";
        let mut frames = [vec![1], vec![2], vec![3]];
        let digest = capture_digest(true, doc, &frames);
        let sample = serde_json::json!({
            "challenge":id,"request_sha256":digest,"authentic_document":true,
            "issuer_verified":true,"live_person":true,"injection_checks_passed":true,
            "subject":"synthetic-person-01","identity":{"id_type":"philsys","id_number":"1234567890123456",
            "first_name":"TEST","middle_name":"","last_name":"EXAMPLE","dob":"1999-01-01","expiry":null}});
        let identity: Identity = serde_json::from_value(sample["identity"].clone()).unwrap();
        let payload = serde_json::to_vec(&sample).unwrap();
        let proof = |k: &SigningKey| {
            Some(Attestation {
                payload: STANDARD.encode(&payload),
                signature: STANDARD.encode(k.sign(&[DOMAIN, &payload].concat()).to_bytes()),
            })
        };
        assert!(matches!(
            verifier
                .check(id, true, &identity, doc, &frames, proof(&key))
                .await,
            Ok(Outcome::Authenticated { .. })
        ));
        assert!(matches!(
            Verifier::Local
                .check(id, true, &identity, doc, &frames, None)
                .await,
            Ok(Outcome::Checked)
        ));
        assert!(
            Verifier::Local
                .check(id, true, &identity, doc, &frames, proof(&key))
                .await
                .is_err()
        );
        assert!(
            verifier
                .check(id, true, &identity, doc, &frames, None)
                .await
                .is_err()
        );
        assert!(
            verifier
                .check(
                    id,
                    true,
                    &identity,
                    doc,
                    &frames,
                    proof(&SigningKey::from_bytes(&[9; 32]))
                )
                .await
                .is_err()
        );
        assert!(
            verifier
                .check(Uuid::new_v4(), true, &identity, doc, &frames, proof(&key))
                .await
                .is_err()
        );
        assert!(
            verifier
                .check(id, true, &identity, b"different", &frames, proof(&key))
                .await
                .is_err()
        );
        assert!(
            verifier
                .check(id, false, &identity, doc, &frames, proof(&key))
                .await
                .is_err()
        );
        frames.swap(0, 2);
        assert!(
            verifier
                .check(id, true, &identity, doc, &frames, proof(&key))
                .await
                .is_err()
        );
    }

    #[test]
    fn denies_partial_mismatched_and_replayed_evidence() {
        let id = Uuid::new_v4();
        let sample = serde_json::json!({
            "challenge":id,"request_sha256":"digest","authentic_document":true,
            "issuer_verified":true,"live_person":true,"injection_checks_passed":true,
            "subject":"synthetic-person-01","identity":{"id_type":"philsys","id_number":"1234567890123456",
            "first_name":"TEST","middle_name":"","last_name":"EXAMPLE","dob":"1999-01-01","expiry":null}});
        let identity: Identity = serde_json::from_value(sample["identity"].clone()).unwrap();
        let parse = |v| serde_json::from_value::<Decision>(v).unwrap();
        assert!(
            parse(sample.clone())
                .accept(id, "digest", &identity)
                .is_ok()
        );
        assert!(
            parse(sample.clone())
                .accept(Uuid::new_v4(), "digest", &identity)
                .is_err()
        );
        assert!(
            parse(sample.clone())
                .accept(id, "other", &identity)
                .is_err()
        );
        for key in [
            "issuer_verified",
            "live_person",
            "authentic_document",
            "injection_checks_passed",
        ] {
            let mut v = sample.clone();
            v[key] = false.into();
            assert!(parse(v).accept(id, "digest", &identity).is_err());
        }
        let mut v = sample;
        v["identity"]["last_name"] = "OTHER".into();
        assert!(parse(v).accept(id, "digest", &identity).is_err());
    }
}
