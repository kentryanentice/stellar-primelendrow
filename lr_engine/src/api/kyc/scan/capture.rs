//! The database stores one session binding per attempt. During capture it
//! commits to the current sealed receipt as well. Claiming it atomically
//! invalidates the prompt across workers before any inference runs.
use super::*;
use lr_kyc_engine::{Motion, Pose};

#[derive(Serialize, Deserialize, PartialEq, Debug, Clone, Copy)]
enum Stage {
    Align,
    First,
    Center,
    Second,
    Finish,
    Complete,
    Signed,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Progress {
    stage: Stage,
    issued_ms: i64,
    motion: Motion,
    selected: Vec<String>,
}

impl Progress {
    pub(super) fn start(mode: Mode, now: i64) -> Self {
        Self {
            stage: if mode == Mode::Signed {
                Stage::Signed
            } else {
                Stage::Align
            },
            issued_ms: now,
            motion: Motion::default(),
            selected: Vec::new(),
        }
    }

    pub(super) fn prompt(&self, left: bool) -> Option<Pose> {
        match self.stage {
            Stage::Align | Stage::Center | Stage::Finish => Some(Pose::Front),
            Stage::First => Some(if left { Pose::Left } else { Pose::Right }),
            Stage::Second => Some(if left { Pose::Right } else { Pose::Left }),
            Stage::Complete | Stage::Signed => None,
        }
    }

    fn check_time(&self, now: i64) -> Result<(), E> {
        let elapsed = now.saturating_sub(self.issued_ms);
        // Allow time to review the ID and grant camera access before alignment.
        // Subsequent deadlines start only after the preceding inference finishes.
        if elapsed < 350 || (self.stage != Stage::Align && elapsed > 20_000) {
            return Err(EXPIRED);
        }
        Ok(())
    }

    fn advance(&mut self, last: &[u8], extra_center: bool, now: i64) -> Result<(), E> {
        if matches!(self.stage, Stage::First | Stage::Second | Stage::Finish) {
            self.selected.push(hex::encode(Sha256::digest(last)));
        }
        self.stage = match self.stage {
            Stage::Align => Stage::First,
            Stage::First if extra_center => Stage::Center,
            Stage::First | Stage::Center => Stage::Second,
            Stage::Second => Stage::Finish,
            Stage::Finish => Stage::Complete,
            Stage::Complete | Stage::Signed => return Err(INVALID),
        };
        self.issued_ms = now;
        Ok(())
    }

    pub(super) fn authorize(&self, mode: Mode, frames: &[Vec<u8>; 3]) -> Result<(), E> {
        if mode == Mode::Signed {
            return (self.stage == Stage::Signed).then_some(()).ok_or(INVALID);
        }
        if self.stage != Stage::Complete
            || self.selected.len() != frames.len()
            || self
                .selected
                .iter()
                .zip(frames)
                .any(|(digest, bytes)| *digest != hex::encode(Sha256::digest(bytes)))
        {
            return Err(INVALID);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capture {
    attempt: Uuid,
    receipt: String,
    frames: [String; 5],
}

#[derive(Serialize)]
pub struct Next {
    receipt: String,
    prompt: Option<Pose>,
}

impl Receipt {
    pub(super) fn seal(&self) -> Result<String, E> {
        let json = serde_json::to_string(self).map_err(|_| UNAVAILABLE)?;
        let receipt = hex::encode(crypto::seal(&json).map_err(|_| UNAVAILABLE)?);
        if receipt.len() > 8192 {
            return Err(UNAVAILABLE);
        }
        Ok(receipt)
    }

    pub(super) fn open(token: &str, id: Uuid, mode: Mode) -> Result<Self, E> {
        let sealed = hex::decode(token).map_err(|_| INVALID)?;
        let receipt: Self = serde_json::from_str(&crypto::open(&sealed).map_err(|_| INVALID)?)
            .map_err(|_| INVALID)?;
        if receipt.mode != mode || receipt.attempt != id {
            return Err(INVALID);
        }
        Ok(receipt)
    }
}

fn capture_binding(session: &[u8], token: &str) -> [u8; 32] {
    Sha256::new()
        .chain_update(b"PrimeLendRow/kyc-capture/v2\0")
        .chain_update(session)
        .chain_update(token.as_bytes())
        .finalize()
        .into()
}

pub(super) async fn publish_scan(
    pool: &PgPool,
    id: Uuid,
    session: &[u8],
    token: &str,
    kind: &str,
) -> Result<(), E> {
    if testnet_threshold().is_some() {
        sqlx::query("UPDATE public.kyc_attempts SET doc_type=$2 WHERE id=$1 AND state='scanning'")
            .bind(id)
            .bind(kind)
            .execute(pool)
            .await
            .map_err(db)?;
    }
    publish(pool, id, session, token, true).await
}

// Only the owner of a just-scanned or just-claimed attempt can publish.
// A new scan spends the old attempt, even while inference is running.
pub(in crate::api::kyc) async fn publish(
    pool: &PgPool,
    id: Uuid,
    session: &[u8],
    token: &str,
    initial: bool,
) -> Result<(), E> {
    let rows = sqlx::query(
        "UPDATE public.kyc_attempts SET state='capture', session_hash=$3
        WHERE id=$1 AND session_hash=$2 AND state=$4 AND expires_at>$5 AND wallet_nonce IS NULL",
    )
    .bind(id)
    .bind(session)
    .bind(capture_binding(session, token).as_slice())
    .bind(if initial { "scanning" } else { "checking" })
    .bind(Utc::now().timestamp())
    .execute(pool)
    .await
    .map_err(db)?;
    if rows.rows_affected() != 1 {
        return Err(EXPIRED);
    }
    Ok(())
}

#[cfg(test)]
pub(in crate::api::kyc) async fn claim(
    pool: &PgPool,
    id: Uuid,
    user: Uuid,
    session: &[u8],
    token: &str,
) -> Result<bool, E> {
    claim_for(pool, id, user, session, token, "capture").await
}

pub(super) async fn claim_for(
    pool: &PgPool,
    id: Uuid,
    user: Uuid,
    session: &[u8],
    token: &str,
    stage: &'static str,
) -> Result<bool, E> {
    if token.is_empty() || token.len() > 8192 {
        return Err(INVALID);
    }
    let binding = capture_binding(session, token);
    let claimed = sqlx::query_scalar(
        "UPDATE public.kyc_attempts SET state='checking', session_hash=$4
        WHERE id=$1 AND user_id=$2 AND session_hash=$3 AND state='capture'
        AND expires_at>$5 AND wallet_nonce IS NULL RETURNING turn_left",
    )
    .bind(id)
    .bind(user)
    .bind(binding.as_slice())
    .bind(session)
    .bind(Utc::now().timestamp())
    .fetch_optional(pool)
    .await
    .map_err(db)?;
    if claimed.is_none() {
        testnet::closed_session(pool, id, user, session, &binding, stage).await;
    }
    claimed.ok_or(EXPIRED)
}

pub async fn capture(
    Extension(pool): Extension<PgPool>,
    headers: HeaderMap,
    Json(input): Json<Capture>,
) -> Result<Json<Next>, E> {
    let user = require_user(&pool, &headers).await?;
    let (runtime, worker) = reserve()?;
    let mode = runtime.verifier.mode();
    if mode == Mode::Signed {
        return Err(INVALID);
    }
    let session = binding(&headers)?;
    let id = input.attempt;
    let received = Utc::now().timestamp_millis();
    let left = claim_for(&pool, id, user, &session, &input.receipt, "capture").await?;
    let next = run(&pool, id, "capture", worker, move |engine| {
        let mut receipt = Receipt::open(&input.receipt, id, mode)?;
        let progress = &mut receipt.progress;
        let prompt = progress.prompt(left).ok_or(INVALID)?;
        progress.check_time(received)?;
        let mut frames = [const { Vec::new() }; 5];
        for (out, frame) in frames.iter_mut().zip(input.frames) {
            if frame.len() > 512 * 1024 {
                return Err(INVALID.into());
            }
            let (bytes, kind, _) = decode_image(&frame).map_err(|_| INVALID)?;
            if kind != "jpg" {
                return Err(INVALID.into());
            }
            *out = bytes;
        }
        engine.check_movement(&mut progress.motion, prompt, &frames, runtime.threshold)?;
        progress.advance(&frames[4], rand::random(), Utc::now().timestamp_millis())?;
        let prompt = progress.prompt(left);
        Ok(Next {
            receipt: receipt.seal()?,
            prompt,
        })
    })
    .await?;
    publish(&pool, id, &session, &next.receipt, false).await?;
    Ok(Json(next))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_exact_completed_sequence_can_be_verified() {
        for mode in [Mode::Local, Mode::Service, Mode::Testnet] {
            for left in [true, false] {
                for extra in [true, false] {
                    let mut p = Progress::start(mode, 0);
                    let frames = [vec![1], vec![2], vec![3]];
                    assert_eq!(p.prompt(left), Some(Pose::Front));
                    assert!(p.authorize(mode, &frames).is_err());
                    p.advance(&[0], false, 500).unwrap();
                    assert_eq!(
                        p.prompt(left),
                        Some(if left { Pose::Left } else { Pose::Right })
                    );
                    p.advance(&frames[0], extra, 1000).unwrap();
                    if extra {
                        assert_eq!(p.prompt(left), Some(Pose::Front));
                        p.advance(&[4], false, 1500).unwrap();
                    }
                    assert_eq!(
                        p.prompt(left),
                        Some(if left { Pose::Right } else { Pose::Left })
                    );
                    p.advance(&frames[1], false, 2000).unwrap();
                    assert_eq!(p.prompt(left), Some(Pose::Front));
                    assert!(p.authorize(mode, &frames).is_err());
                    p.advance(&frames[2], false, 2500).unwrap();
                    assert_eq!(p.prompt(left), None);
                    assert!(p.authorize(mode, &frames).is_ok());
                    assert!(p.authorize(mode, &[vec![2], vec![1], vec![3]]).is_err());
                    assert!(p.authorize(Mode::Signed, &frames).is_err());
                    assert!(p.advance(&frames[2], false, 3000).is_err());
                }
            }
        }
    }

    #[test]
    #[ignore = "uses disposable receipt keys from scripts/check_integration.sh"]
    fn regression_receipts_bind_mode_and_attempt_and_detect_edits() {
        let id = Uuid::new_v4();
        let receipt = Receipt {
            mode: Mode::Local,
            attempt: id,
            image_hash: [42; 32],
            progress: Progress::start(Mode::Local, 0),
            turns: 0,
            identity: Identity {
                first_name: "EXAMPLE".into(),
                last_name: "TEST".into(),
                middle_name: String::new(),
                id_number: "0000000000000000".into(),
                id_type: "philsys".into(),
                dob: "1998-08-05".into(),
                expiry: None,
            },
        };
        let token = receipt.seal().unwrap();
        let parsed = Receipt::open(&token, id, Mode::Local).unwrap();
        assert_eq!(parsed.progress.stage, Stage::Align);
        assert!(Receipt::open(&token, id, Mode::Service).is_err());
        assert!(Receipt::open(&token, id, Mode::Testnet).is_err());
        assert!(Receipt::open(&token, Uuid::new_v4(), Mode::Local).is_err());
        let mut altered = hex::decode(token).unwrap();
        altered[50] ^= 1;
        assert!(Receipt::open(&hex::encode(altered), id, Mode::Local).is_err());
    }

    #[test]
    fn rejects_client_results_and_non_sequential_bundles() {
        let mut request = serde_json::json!({
            "attempt":Uuid::new_v4(),"receipt":"sealed","frames":["a","b","c","d","e"]
        });
        assert!(serde_json::from_value::<Capture>(request.clone()).is_ok());
        for key in [
            "passed",
            "pose",
            "score",
            "live_person",
            "prompt",
            "timestamp",
        ] {
            request[key] = true.into();
            assert!(serde_json::from_value::<Capture>(request.clone()).is_err());
            request.as_object_mut().unwrap().remove(key);
        }
        request["frames"] = serde_json::json!(["a", "b", "c"]);
        assert!(serde_json::from_value::<Capture>(request).is_err());
    }

    #[test]
    fn signed_capture_and_timing_are_separate() {
        let frames = [vec![0], vec![1], vec![2]];
        let signed = Progress::start(Mode::Signed, 0);
        assert!(signed.authorize(Mode::Local, &frames).is_err());
        assert!(signed.authorize(Mode::Signed, &frames).is_ok());
        let mut p = Progress::start(Mode::Local, 0);
        assert!(p.check_time(100_000).is_ok());
        p.advance(&[0], false, 100_000).unwrap();
        assert!(p.check_time(100_010).is_err());
        assert!(p.check_time(100_500).is_ok());
        assert!(p.check_time(120_001).is_err());
    }
}
