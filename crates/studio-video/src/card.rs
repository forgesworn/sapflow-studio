//! A prepared full-frame scene. Only its image changes at a cut. Frame
//! cadence, encoder state, audio routing and the clean preview stay live.
use crate::Session;
use std::sync::Arc;

pub const CARD_SIZE: [usize; 2] = [1280, 720];
const WAIT: &str = "Wait for an active take and a picture before changing the programme.";

#[derive(Clone)]
pub struct SceneCard {
    pub(crate) data: Arc<[u8]>,
    pub(crate) width: u32,
    pub(crate) height: u32,
    #[cfg(not(target_os = "macos"))]
    pub(crate) jpeg: Arc<[u8]>,
}

impl SceneCard {
    /// Prepare a card at a given resolution (`640..=7680` x `360..=4320`, even).
    pub fn from_rgb_sized(rgb: &[u8], width: u32, height: u32) -> Result<Self, &'static str> {
        if !(640..=7680).contains(&width)
            || !(360..=4320).contains(&height)
            || !width.is_multiple_of(2)
            || !height.is_multiple_of(2)
        {
            return Err("Prepare an even-sized RGB card between 640x360 and 7680x4320.");
        }
        let expected = (width as usize) * (height as usize) * 3;
        if rgb.len() != expected {
            return Err("Prepare a complete RGB card matching the selected resolution.");
        }
        #[cfg(target_os = "macos")]
        {
            let mut bytes = Vec::with_capacity((width as usize) * (height as usize) * 4);
            for pixel in rgb.chunks_exact(3) {
                bytes.extend_from_slice(&[pixel[2], pixel[1], pixel[0], 255]);
            }
            Ok(Self {
                data: bytes.into(),
                width,
                height,
            })
        }
        #[cfg(not(target_os = "macos"))]
        {
            let mut jpeg = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95)
                .encode(rgb, width, height, image::ExtendedColorType::Rgb8)
                .map_err(|_| "Cannot prepare this programme card.")?;
            Ok(Self {
                data: Arc::from(rgb),
                width,
                height,
                jpeg: jpeg.into(),
            })
        }
    }

    /// Prepare a standard 1280 x 720 card off the capture path, once per edit.
    pub fn from_rgb(rgb: &[u8]) -> Result<Self, &'static str> {
        if rgb.len() != CARD_SIZE[0] * CARD_SIZE[1] * 3 {
            return Err("Prepare a 1280 × 720 RGB card.");
        }
        Self::from_rgb_sized(rgb, CARD_SIZE[0] as u32, CARD_SIZE[1] as u32)
    }

    pub const fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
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
        for (w, h) in [(1280u32, 720u32), (1920, 1080), (3840, 2160)] {
            let rgb = [42, 65, 173].repeat((w as usize) * (h as usize));
            let card = SceneCard::from_rgb_sized(&rgb, w, h).unwrap();
            assert_eq!(card.dimensions(), (w, h));
            #[cfg(target_os = "macos")]
            assert!(card.data.chunks_exact(4).all(|p| p == [173, 65, 42, 255]));
            #[cfg(not(target_os = "macos"))]
            {
                assert_eq!(card.data.as_ref(), rgb.as_slice());
                let decoded = image::load_from_memory(&card.jpeg).unwrap().to_rgb8();
                assert_eq!(decoded.dimensions(), (w, h));
                assert!(
                    decoded
                        .as_raw()
                        .iter()
                        .zip(&rgb)
                        .all(|(a, b)| a.abs_diff(*b) <= 3)
                );
            }
        }
    }
}
