//! A prepared full-frame scene. Only its image changes at a cut. Frame
//! cadence, encoder state, audio routing and the clean preview stay live.
use crate::Session;
use std::sync::Arc;

pub const CARD_SIZE: [usize; 2] = [1280, 720];
const WAIT: &str = "Wait for an active take and a picture before changing the programme.";

#[derive(Clone)]
pub struct SceneCard(pub(crate) Arc<[u8]>);

impl SceneCard {
    /// Prepare the native format off the capture path, once per edit.
    pub fn from_rgb(rgb: &[u8]) -> Result<Self, &'static str> {
        if rgb.len() != CARD_SIZE[0] * CARD_SIZE[1] * 3 {
            return Err("Prepare a 1280 × 720 RGB card.");
        }
        let mut bytes = Vec::new();
        #[cfg(target_os = "macos")]
        {
            bytes.reserve(CARD_SIZE[0] * CARD_SIZE[1] * 4);
            for pixel in rgb.chunks_exact(3) {
                bytes.extend_from_slice(&[pixel[2], pixel[1], pixel[0], 255]);
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 95)
                .encode(rgb, 1280, 720, image::ExtendedColorType::Rgb8)
                .map_err(|_| "Cannot prepare this programme card.")?;
        }
        Ok(Self(bytes.into()))
    }
}

impl Session {
    /// Select the picture for upcoming programme frames. None returns to
    /// camera. This does not acknowledge delivery to a player or start a take.
    pub fn cut_card(&self, card: Option<&SceneCard>) -> Result<(), &'static str> {
        let s = self.status();
        if self.stopping() || !s.active() || s.preview == 0 {
            return Err(WAIT);
        }
        #[cfg(target_os = "macos")]
        if card.is_none() && (s.camera_absent() || s.camera_switching()) {
            return Err("Wait for the camera picture before returning.");
        }
        #[cfg(not(target_os = "macos"))]
        if s.video_error.is_some() {
            return Err("The camera picture has stopped.");
        }
        self.select_card(card)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_complete_frames_enter_the_programme() {
        for size in [0, 1280 * 720 * 3 - 1, 1280 * 720 * 3 + 1] {
            assert!(SceneCard::from_rgb(&vec![0; size]).is_err());
        }
        let rgb = [42, 65, 173].repeat(1280 * 720);
        let card = SceneCard::from_rgb(&rgb).unwrap();
        #[cfg(target_os = "macos")]
        assert!(card.0.chunks_exact(4).all(|p| p == [173, 65, 42, 255]));
        #[cfg(not(target_os = "macos"))]
        {
            let decoded = image::load_from_memory(&card.0).unwrap().to_rgb8();
            assert_eq!(decoded.dimensions(), (1280, 720));
            assert!(
                decoded
                    .as_raw()
                    .iter()
                    .zip(rgb)
                    .all(|(a, b)| a.abs_diff(b) <= 3)
            );
        }
    }
}
