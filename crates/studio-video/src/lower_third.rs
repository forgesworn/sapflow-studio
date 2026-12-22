//! Validation and native FFI helpers for optional programme lower-third titles.

use std::ffi::{CStr, CString};
#[cfg(target_os = "macos")]
use std::ffi::{c_char, c_void};
#[cfg(target_os = "macos")]
use std::ptr::{self, NonNull};
#[cfg(not(target_os = "macos"))]
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

#[cfg(any(not(target_os = "macos"), test))]
pub(crate) mod render;

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn sf_lower_third(
        session: *mut c_void,
        title: *const c_char,
        detail: *const c_char,
        fade: bool,
    ) -> *mut c_void;
    fn sf_title_snapshot(tally: *mut c_void) -> u64;
    fn sf_title_release(tally: *mut c_void);
    #[cfg(test)]
    fn sf_lower_third_selftest() -> i32;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LowerThird {
    title: CString,
    detail: Option<CString>,
}

fn validate_field(
    input: &str,
    max_chars: usize,
    max_bytes: usize,
    too_long: &'static str,
) -> Result<Option<CString>, &'static str> {
    if input
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return Err("Use single-line text without control characters.");
    }
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > max_chars || trimmed.len() > max_bytes {
        return Err(too_long);
    }
    let cstr =
        CString::new(trimmed).map_err(|_| "Use single-line text without control characters.")?;
    Ok(Some(cstr))
}

impl LowerThird {
    pub const MAX_TITLE_CHARS: usize = 80;
    pub const MAX_DETAIL_CHARS: usize = 120;
    pub const MAX_TITLE_BYTES: usize = 320;
    pub const MAX_DETAIL_BYTES: usize = 480;

    /// Validate a non-empty lower-third title and optional detail line.
    pub fn new(title: &str, detail: Option<&str>) -> Result<Self, &'static str> {
        let Some(title) = validate_field(
            title,
            Self::MAX_TITLE_CHARS,
            Self::MAX_TITLE_BYTES,
            "Keep the title to 80 characters or fewer.",
        )?
        else {
            return Err("Enter a title for the lower-third.");
        };
        let detail = match detail {
            Some(text) => validate_field(
                text,
                Self::MAX_DETAIL_CHARS,
                Self::MAX_DETAIL_BYTES,
                "Keep the detail line to 120 characters or fewer.",
            )?,
            None => None,
        };
        Ok(Self { title, detail })
    }

    /// Validate paired UI text inputs. Both empty clears the lower-third (`Ok(None)`).
    pub fn parse(title: &str, detail: &str) -> Result<Option<Self>, &'static str> {
        let title_cstr = validate_field(
            title,
            Self::MAX_TITLE_CHARS,
            Self::MAX_TITLE_BYTES,
            "Keep the title to 80 characters or fewer.",
        )?;
        let detail_cstr = validate_field(
            detail,
            Self::MAX_DETAIL_CHARS,
            Self::MAX_DETAIL_BYTES,
            "Keep the detail line to 120 characters or fewer.",
        )?;
        match (title_cstr, detail_cstr) {
            (None, None) => Ok(None),
            (None, Some(_)) => Err("Enter a title before adding a detail line."),
            (Some(title), detail) => Ok(Some(Self { title, detail })),
        }
    }

    pub fn title(&self) -> &str {
        self.title
            .to_str()
            .expect("LowerThird title is validated UTF-8")
    }

    pub fn detail(&self) -> Option<&str> {
        self.detail
            .as_deref()
            .map(|s| s.to_str().expect("LowerThird detail is validated UTF-8"))
    }

    pub fn title_cstr(&self) -> &CStr {
        &self.title
    }

    pub fn detail_cstr(&self) -> Option<&CStr> {
        self.detail.as_deref()
    }
}

/// Status of one title at the local compositor, before encoding and delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleState {
    Queued,
    Fading,
    Applied,
    Bypassed,
    Ended,
    Stale,
}

/// The native handle retains only the status word, never a camera or image.
#[cfg(target_os = "macos")]
pub struct TitleTally {
    native: NonNull<c_void>,
    word: u64,
    changed: Instant,
}

#[cfg(not(target_os = "macos"))]
pub struct TitleTally {
    atomic: Arc<AtomicU64>,
    word: u64,
    changed: Instant,
}

fn state(word: u64, age: Duration) -> TitleState {
    // SFTitleState occupies the low three bits. The frame counter above
    // it advances even when successive pictures show the same title.
    match word & 7 {
        4 => TitleState::Ended,
        _ if age >= Duration::from_secs(1) => TitleState::Stale,
        0 => TitleState::Queued,
        1 => TitleState::Fading,
        2 => TitleState::Applied,
        _ => TitleState::Bypassed,
    }
}

#[cfg(target_os = "macos")]
impl TitleTally {
    /// Poll from the UI. A second without a new picture marks the status stale.
    pub fn status(&mut self) -> TitleState {
        // SAFETY: this object owns a retained SFTitleTally until Drop.
        let word = unsafe { sf_title_snapshot(self.native.as_ptr()) };
        if word != self.word {
            self.word = word;
            self.changed = Instant::now();
        }
        state(word, self.changed.elapsed())
    }
}

#[cfg(target_os = "macos")]
impl Drop for TitleTally {
    fn drop(&mut self) {
        // SAFETY: release exactly the retain transferred by sf_lower_third.
        unsafe { sf_title_release(self.native.as_ptr()) };
    }
}

#[cfg(not(target_os = "macos"))]
impl TitleTally {
    pub(crate) fn new_portable() -> (Self, Arc<AtomicU64>) {
        let atomic = Arc::new(AtomicU64::new(0));
        (
            Self {
                atomic: atomic.clone(),
                word: 0,
                changed: Instant::now(),
            },
            atomic,
        )
    }

    pub(crate) fn update_portable(atomic: &AtomicU64, raw_state: u64) {
        let prev = atomic.load(Ordering::Acquire);
        let next = (prev & !7).wrapping_add(8) | (raw_state & 7);
        atomic.store(next, Ordering::Release);
    }

    /// Poll from the UI. A second without a new picture marks the status stale.
    pub fn status(&mut self) -> TitleState {
        let word = self.atomic.load(Ordering::Acquire);
        if word != self.word {
            self.word = word;
            self.changed = Instant::now();
        }
        state(word, self.changed.elapsed())
    }
}

/// # Safety
/// `session` must be a live `SFCamera` handle owned by `Session`.
#[cfg(target_os = "macos")]
pub(crate) unsafe fn show_on_session(
    session: NonNull<c_void>,
    title: &LowerThird,
    fade: bool,
) -> Result<TitleTally, &'static str> {
    // SAFETY: native copies the validated strings during this call and
    // returns a retained SFTitleTally on success.
    let handle = unsafe {
        sf_lower_third(
            session.as_ptr(),
            title.title_cstr().as_ptr(),
            title.detail_cstr().map_or(ptr::null(), CStr::as_ptr),
            fade,
        )
    };
    Ok(TitleTally {
        native: NonNull::new(handle).ok_or("Could not queue the title.")?,
        word: 0,
        changed: Instant::now(),
    })
}

/// # Safety
/// `session` must be a live `SFCamera` handle owned by `Session`.
#[cfg(target_os = "macos")]
pub(crate) unsafe fn set_on_session(
    session: NonNull<c_void>,
    title: &str,
    detail: &str,
) -> Result<(), &'static str> {
    if let Some(parsed) = LowerThird::parse(title, detail)? {
        // SAFETY: upheld by the caller.
        unsafe { show_on_session(session, &parsed, false) }?;
    } else {
        // SAFETY: NULL strings clear the title and return no tally.
        unsafe { sf_lower_third(session.as_ptr(), ptr::null(), ptr::null(), false) };
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tally_expires_even_when_the_last_picture_had_the_title() {
        let fresh = Duration::from_millis(999);
        let stale = Duration::from_secs(1);
        assert_eq!(state(0, fresh), TitleState::Queued);
        assert_eq!(state(8 | 1, fresh), TitleState::Fading);
        assert_eq!(state(16 | 2, fresh), TitleState::Applied);
        assert_eq!(state(24 | 3, fresh), TitleState::Bypassed);
        assert_eq!(state(16 | 2, stale), TitleState::Stale);
        assert_eq!(state(0, stale), TitleState::Stale);
        assert_eq!(state(32 | 4, stale), TitleState::Ended);
    }

    #[test]
    fn validates_and_trims_single_and_two_line_titles() {
        let two = LowerThird::new("  Nocturne in E-flat  ", Some("  Chopin, Op. 9 No. 2  "))
            .expect("valid two-line lower-third");
        assert_eq!(two.title(), "Nocturne in E-flat");
        assert_eq!(two.detail(), Some("Chopin, Op. 9 No. 2"));
        assert_eq!(two.title_cstr().to_str().unwrap(), "Nocturne in E-flat");
        assert_eq!(
            two.detail_cstr().unwrap().to_str().unwrap(),
            "Chopin, Op. 9 No. 2"
        );

        let one =
            LowerThird::new("Interval", Some("   ")).expect("blank detail normalises to None");
        assert_eq!(one.title(), "Interval");
        assert_eq!(one.detail(), None);
        assert!(one.detail_cstr().is_none());

        let unicode = LowerThird::new("Dvořák: Symphony No. 9", Some("Fauré / Debussy"))
            .expect("valid Unicode strings");
        assert_eq!(unicode.title(), "Dvořák: Symphony No. 9");
        assert_eq!(unicode.detail(), Some("Fauré / Debussy"));
    }

    #[test]
    fn parse_handles_clear_and_rejects_orphan_detail() {
        assert_eq!(LowerThird::parse("", "").unwrap(), None);
        assert_eq!(LowerThird::parse("   ", "   ").unwrap(), None);
        assert!(LowerThird::parse("", "Op. 9 No. 2").is_err());
        assert!(LowerThird::parse("  ", "Op. 9 No. 2").is_err());
        let parsed = LowerThird::parse("Encore", "").unwrap().unwrap();
        assert_eq!(parsed.title(), "Encore");
        assert_eq!(parsed.detail(), None);
    }

    #[test]
    fn rejects_empty_title_control_chars_and_overlong_text() {
        assert!(LowerThird::new("", None).is_err());
        assert!(LowerThird::new("   ", None).is_err());
        assert!(LowerThird::new("Line 1\nLine 2", None).is_err());
        assert!(LowerThird::new("Line 1\rLine 2", None).is_err());
        assert!(LowerThird::new("Tab\there", None).is_err());
        assert!(LowerThird::new("Null\0byte", None).is_err());
        assert!(LowerThird::new("Valid", Some("Bad\x1b[31m")).is_err());
        assert!(LowerThird::new("Sep\u{2028}line", None).is_err());
        assert!(LowerThird::new("Valid", Some("Sep\u{2029}para")).is_err());

        let exact_title = "a".repeat(LowerThird::MAX_TITLE_CHARS);
        let exact_detail = "b".repeat(LowerThird::MAX_DETAIL_CHARS);
        assert!(LowerThird::new(&exact_title, Some(&exact_detail)).is_ok());

        let over_title = "a".repeat(LowerThird::MAX_TITLE_CHARS + 1);
        let over_detail = "b".repeat(LowerThird::MAX_DETAIL_CHARS + 1);
        assert!(LowerThird::new(&over_title, None).is_err());
        assert!(LowerThird::new("Valid", Some(&over_detail)).is_err());

        // 80 4-byte UTF-8 scalars = 320 bytes (at exact byte and char limit).
        let exact_mb = "𝄞".repeat(LowerThird::MAX_TITLE_CHARS);
        assert_eq!(exact_mb.len(), LowerThird::MAX_TITLE_BYTES);
        assert!(LowerThird::new(&exact_mb, None).is_ok());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn native_lower_third_compositor_selftest() {
        // SAFETY: self-contained native check using synthetic in-memory pixel buffers only.
        let code = unsafe { sf_lower_third_selftest() };
        assert_eq!(code, 0, "sf_lower_third_selftest failed at check {code}");
    }
}

#[cfg(all(test, target_os = "macos"))]
mod generated;
