//! One local USB MIDI input. Scanning does not arm anything. The device
//! handle owns the only input port and disconnects on drop.
use std::{ffi::c_void, ptr::NonNull};

#[repr(C)]
#[derive(Clone, Copy)]
struct RawSource {
    endpoint: u32,
    uid: i32,
    generation: u64,
    name: [u8; 256],
}

const _: () = assert!(size_of::<RawSource>() == 272);

unsafe extern "C" {
    fn sf_midi_list(out: *mut RawSource, capacity: u32) -> i32;
    fn sf_midi_arm(chosen: *const RawSource) -> *mut c_void;
    fn sf_midi_poll(input: *mut c_void) -> i32;
    fn sf_midi_close(input: *mut c_void);
}

pub struct Source {
    raw: RawSource,
    pub label: String,
}

const LOST: &str = "MIDI inputs changed. Choose a controller again.";

pub fn inputs() -> Result<Vec<Source>, &'static str> {
    const EMPTY: RawSource = RawSource {
        endpoint: 0,
        uid: 0,
        generation: 0,
        name: [0; 256],
    };
    let mut slots = [EMPTY; 32];
    // SAFETY: the synchronous call writes up to the given number of complete
    // records, retaining no pointers. Only read the initialised prefix.
    let n = unsafe { sf_midi_list(slots.as_mut_ptr(), slots.len() as u32) };
    let found = slots
        .get(..n as usize)
        .ok_or("Could not scan USB MIDI inputs. Try again.")?;
    Ok(found
        .iter()
        .map(|&raw| Source {
            label: label(&raw.name, raw.uid),
            raw,
        })
        .collect())
}

fn label(name: &[u8], uid: i32) -> String {
    let end = name.iter().position(|b| *b == 0).unwrap_or(name.len());
    let name: String = String::from_utf8_lossy(&name[..end])
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(64)
        .collect();
    format!("{} · {uid}", name.trim())
}

pub struct Input(NonNull<c_void>);

impl Source {
    pub fn arm(&self) -> Result<Input, &'static str> {
        // SAFETY: the native call rechecks the endpoint, driver, unique ID
        // and generation, copies the record and returns one retained handle.
        NonNull::new(unsafe { sf_midi_arm(&self.raw) })
            .map(Input)
            .ok_or("Could not arm this MIDI input. Reconnect it and scan again.")
    }
}

impl Input {
    /// New presses since the last poll, in mark, set, song, restore order.
    pub fn poll(&mut self) -> Result<[bool; 4], &'static str> {
        // SAFETY: only this input owns the retained handle. Native delivery
        // uses an independent, bounded atomic mailbox with no Rust pointers.
        let mask = unsafe { sf_midi_poll(self.0.as_ptr()) };
        if !(0..16).contains(&mask) {
            return Err(LOST);
        }
        Ok(std::array::from_fn(|i| mask & (1 << i) != 0))
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        // SAFETY: exactly one release of the handle retained by sf_midi_arm.
        unsafe { sf_midi_close(self.0.as_ptr()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    unsafe extern "C" {
        fn sf_midi_edges(words: *const u32, count: u32, held: *mut AtomicU32) -> u32;
    }

    #[test]
    fn press_edges_ignore_repeats_until_a_release() {
        let mut held = AtomicU32::new(0);
        let mut edges = |words: &[u32]| {
            // SAFETY: the native decoder reads only these complete words
            // synchronously. AtomicU32 matches C's _Atomic(uint32_t) on Mac.
            unsafe { sf_midi_edges(words.as_ptr(), words.len() as u32, &mut held) }
        };
        assert_eq!(edges(&[0x20903c7f, 0x20903d01, 0x20903e01, 0x20903f42]), 15);
        assert_eq!(edges(&[0x20903c40, 0x20903d7f]), 0);
        assert_eq!(edges(&[0x20803c40, 0x20903d00]), 0);
        assert_eq!(edges(&[0x20903c40, 0x20903d7f]), 3);
        assert_eq!(edges(&[0x20b0143f, 0x20b01540, 0x20b0167f, 0x20b01740]), 14);
        assert_eq!(edges(&[0x20b01440, 0x20b0157f]), 1);
        assert_eq!(edges(&[0x20b0153f, 0x20b01540]), 2);
    }

    #[test]
    fn unrelated_messages_and_payload_words_cannot_trigger_actions() {
        let mut held = AtomicU32::new(0);
        let words = [
            0x20913c7f, 0x21903c7f, 0x20903b7f, 0x2090407f, 0x20b0137f, 0x20b0187f, 0x20c03c7f,
            0x20903cff, 0x10fa0000, 0x30000000, 0x20903c7f,
        ];
        // SAFETY: same native word decoder as the press edge test.
        assert_eq!(
            unsafe { sf_midi_edges(words.as_ptr(), words.len() as u32, &mut held) },
            0
        );
        assert_eq!(held.into_inner(), 0);
    }

    #[test]
    fn source_label_disambiguates_devices_and_drops_control_characters() {
        assert_eq!(label("A\n\u{202e}B\0ignored".as_bytes(), -2), "AB · -2");
        assert_ne!(label(b"Keys", 1), label(b"Keys", 2));
    }
}
