//! Short sequences from the live camera. The previous accepted endpoint
//! anchors the next movement. Only digests travel in the sealed receipt.
use crate::{Engine, Error, Result, decode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

// Process-local defense in depth for new attempts reusing identical decoded
// images. No user identifiers, face embeddings, or photographs are cached.
// Durable single-use receipt enforcement lives in PostgreSQL.
#[derive(Default)]
pub(crate) struct ReplayWindow {
    accepted: HashMap<String, Instant>,
}

impl ReplayWindow {
    fn record(&mut self, fresh: &[String], now: Instant) -> Result<()> {
        const TTL: Duration = Duration::from_secs(900);
        self.accepted.retain(|_, expires| *expires > now);
        if fresh
            .iter()
            .any(|digest| self.accepted.contains_key(digest))
        {
            return Err(Error::Motion);
        }
        // Above the maximum 15-minute burst allowed by the route limiter.
        if self.accepted.len() + fresh.len() > 24_000 {
            return Err(Error::Configuration);
        }
        self.accepted
            .extend(fresh.iter().map(|digest| (digest.clone(), now + TTL)));
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Pose {
    Front,
    Left,
    Right,
}

impl Pose {
    fn accepts(self, offset: f32) -> bool {
        match self {
            Self::Front => offset.abs() <= 0.13,
            Self::Left => (0.20..=0.65).contains(&offset),
            Self::Right => (-0.65..=-0.20).contains(&offset),
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
pub struct Motion {
    last: Option<(Pose, String)>,
    seen: Vec<String>,
}

impl Motion {
    fn check_path(&self, target: Pose, offsets: [f32; 5]) -> Result<()> {
        if !offsets.iter().all(|v| v.is_finite()) {
            return Err(Error::Motion);
        }
        let Some((start, _)) = self.last else {
            return if target == Pose::Front && offsets.iter().all(|&v| target.accepts(v)) {
                Ok(())
            } else {
                Err(Error::Motion)
            };
        };
        let [from, moving, a, b, end] = offsets;
        let change = end - from;
        let progress = (moving - from) / change;
        if start == target
            || !start.accepts(from)
            || change.abs() < 0.17
            || !(0.12..=0.88).contains(&progress)
            || ![a, b, end]
                .iter()
                .all(|&v| target.accepts(v) && (end - v).abs() <= 0.16)
        {
            return Err(Error::Motion);
        }
        Ok(())
    }

    fn remember(&mut self, pixels: &[u8]) -> Result<()> {
        let digest = hex::encode(Sha256::digest(pixels));
        // Five initial samples, then up to four movements with four fresh samples each.
        if self.seen.len() >= 21 || self.seen.contains(&digest) {
            return Err(Error::Motion);
        }
        self.seen.push(digest);
        Ok(())
    }

    fn check_anchor(&self, first: &[u8]) -> Result<()> {
        if let Some((_, previous)) = &self.last
            && hex::encode(Sha256::digest(first)) != *previous
        {
            return Err(Error::Motion);
        }
        Ok(())
    }
}

impl Engine {
    /// Analyze the ordered frames independently of browser scores and timestamps.
    /// Keep no biometric template after the request.
    pub fn check_movement(
        &mut self,
        motion: &mut Motion,
        pose: Pose,
        frames: &[Vec<u8>; 5],
        threshold: f32,
    ) -> Result<()> {
        if !(0.363..1.).contains(&threshold) {
            return Err(Error::Configuration);
        }
        motion.check_anchor(&frames[0])?;
        let prior = motion.seen.len();
        let mut offsets = [0.; 5];
        let mut samples = Vec::<Vec<f32>>::new();
        for (i, bytes) in frames.iter().enumerate() {
            let img = decode(bytes, false)?;
            if img.dimensions() != (640, 480) {
                return Err(Error::Image);
            }
            if i != 0 || motion.last.is_none() {
                motion.remember(img.as_raw())?;
            }
            let face = self.face(&img)?;
            if face.rect[2] < 115. {
                return Err(Error::Face);
            }
            offsets[i] = face.pose()?;
            self.check_presentation(&img, face.rect)?;
            let sample = self.encode(&face.align(&img)?)?;
            if samples
                .iter()
                .any(|other| other.iter().zip(&sample).map(|(x, y)| x * y).sum::<f32>() < threshold)
            {
                return Err(Error::FaceInconsistent);
            }
            samples.push(sample);
        }
        motion.check_path(pose, offsets)?;
        self.replay.record(&motion.seen[prior..], Instant::now())?;
        motion.last = Some((pose, hex::encode(Sha256::digest(&frames[4]))));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_center_then_motion_in_the_requested_direction_and_a_steady_hold() {
        let mut motion = Motion::default();
        assert!(motion.check_path(Pose::Front, [0.; 5]).is_ok());
        assert!(motion.check_path(Pose::Right, [-0.3; 5]).is_err());
        motion.last = Some((Pose::Front, String::new()));
        assert!(
            motion
                .check_path(Pose::Left, [0., 0.15, 0.28, 0.31, 0.30])
                .is_ok()
        );
        for invalid in [
            [0., 0., 0.3, 0.3, 0.3],
            [0., 0.3, 0.3, 0.3, 0.3],
            [0., -0.1, 0.3, 0.3, 0.3],
            [0., 0.1, 0.1, 0., 0.3],
            [0., f32::NAN, 0.3, 0.3, 0.3],
        ] {
            assert_eq!(motion.check_path(Pose::Left, invalid), Err(Error::Motion));
        }
        motion.last = Some((Pose::Left, String::new()));
        assert!(
            motion
                .check_path(Pose::Right, [0.30, 0., -0.26, -0.33, -0.28])
                .is_ok()
        );
        assert!(
            motion
                .check_path(Pose::Front, [0.30, 0.15, 0.02, -0.03, 0.])
                .is_ok()
        );
    }

    #[test]
    fn blocks_reuse_between_attempts_without_poisoning_unseen_frames() {
        let mut replay = ReplayWindow::default();
        let now = Instant::now();
        replay.record(&["a".into(), "b".into()], now).unwrap();
        assert_eq!(
            replay.record(&["c".into(), "b".into()], now),
            Err(Error::Motion)
        );
        assert!(replay.record(&["c".into()], now).is_ok());
        assert!(
            replay
                .record(&["a".into()], now + Duration::from_secs(901))
                .is_ok()
        );
        assert_eq!(replay.accepted.len(), 1);
    }

    #[test]
    fn only_the_anchor_can_be_repeated() {
        let mut motion = Motion::default();
        motion.remember(b"pixels").unwrap();
        assert_eq!(motion.remember(b"pixels"), Err(Error::Motion));
        motion.last = Some((Pose::Front, hex::encode(Sha256::digest(b"accepted"))));
        assert_eq!(motion.check_anchor(b"other"), Err(Error::Motion));
        assert!(motion.check_anchor(b"accepted").is_ok());
    }
}
