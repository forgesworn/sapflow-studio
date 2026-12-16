use super::{Device, Frame, MAX_JPEG};
use std::{
    ffi::{CString, c_char, c_void},
    fs,
    path::PathBuf,
    ptr::NonNull,
    sync::Arc,
};

unsafe extern "C" {
    fn sf_v4l_open(path: *const c_char) -> *mut c_void;
    fn sf_v4l_read(camera: *mut c_void, bytes: *mut u8, capacity: usize, missed: *mut u32) -> i32;
    fn sf_v4l_close(camera: *mut c_void);
}

// Enumeration only reads sysfs. Recheck identity around open so a replug
// cannot silently switch to another camera with the same video number.
fn identity(node: &str) -> Option<String> {
    let index = node.strip_prefix("video")?.parse::<u32>().ok()?;
    if node != format!("video{index}") {
        return None;
    }
    let path = fs::canonicalize(PathBuf::from("/sys/class/video4linux").join(node)).ok()?;
    Some(format!("{node}:{}", path.to_str()?))
}

pub(super) fn devices() -> Vec<Device> {
    let Ok(entries) = fs::read_dir("/sys/class/video4linux") else {
        return vec![];
    };
    let mut devices: Vec<_> = entries
        .flatten()
        .filter_map(|entry| {
            let node = entry.file_name().into_string().ok()?;
            let id = identity(&node)?;
            let name = fs::read_to_string(entry.path().join("name")).ok()?;
            Some(Device::camera(format!("{} ({node})", name.trim()), id))
        })
        .collect();
    devices.sort_by(|a, b| a.name.cmp(&b.name));
    devices
}

pub(super) struct Camera {
    native: NonNull<c_void>,
    buffer: Vec<u8>,
    missed: u32,
}

impl Camera {
    pub fn open(id: &str) -> Option<Self> {
        let node = id.split_once(':')?.0;
        if identity(node)?.as_str() != id {
            return None;
        }
        let path = CString::new(format!("/dev/{node}")).ok()?;
        // SAFETY: path lives until open returns. This worker exclusively owns
        // the camera handle until Drop, including on the second identity check.
        let native = NonNull::new(unsafe { sf_v4l_open(path.as_ptr()) })?;
        let camera = Self {
            native,
            buffer: vec![0; MAX_JPEG],
            missed: 0,
        };
        (identity(node)?.as_str() == id).then_some(camera)
    }
    pub fn read(&mut self) -> Result<Option<Frame>, ()> {
        // SAFETY: exclusive handle, writable buffer and count for this call.
        let len = unsafe {
            sf_v4l_read(
                self.native.as_ptr(),
                self.buffer.as_mut_ptr(),
                self.buffer.len(),
                &mut self.missed,
            )
        };
        match len {
            ..0 => Err(()),
            0 => Ok(None),
            _ => Ok(Some(Frame {
                jpeg: Arc::from(&self.buffer[..len as usize]),
                missed: std::mem::take(&mut self.missed),
            })),
        }
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        // SAFETY: balances the successful open once, after the last read.
        unsafe { sf_v4l_close(self.native.as_ptr()) }
    }
}
