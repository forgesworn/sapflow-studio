use super::{Device, Frame, MAX_VIDEO_FRAME};
use crate::PixelFormat;
use std::{
    ffi::{CString, c_char, c_void},
    fs,
    path::PathBuf,
    ptr::NonNull,
    sync::Arc,
};

unsafe extern "C" {
    fn sf_v4l_open_profile(
        path: *const c_char,
        width: u32,
        height: u32,
        fps_num: u32,
        fps_den: u32,
        pixel_format: u32,
        out_pixel_format: *mut u32,
        out_stride: *mut u32,
    ) -> *mut c_void;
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
    width: u32,
    height: u32,
    pixel_format: PixelFormat,
    stride: usize,
    missed: u32,
}

impl Camera {
    pub fn open(id: &str, profile: crate::VideoProfile) -> Option<Self> {
        let node = id.split_once(':')?.0;
        if identity(node)?.as_str() != id {
            return None;
        }
        let path = CString::new(format!("/dev/{node}")).ok()?;
        let mut out_fmt = 0u32;
        let mut out_stride = 0u32;
        // SAFETY: path lives until open returns. This worker exclusively owns
        // the camera handle until Drop, including on the second identity check.
        let native = NonNull::new(unsafe {
            sf_v4l_open_profile(
                path.as_ptr(),
                profile.width,
                profile.height,
                profile.fps_num,
                profile.fps_den,
                profile.pixel_format as u32,
                &mut out_fmt,
                &mut out_stride,
            )
        })?;
        let pixel_format = PixelFormat::from_u32(out_fmt)?;
        let cap = pixel_format
            .buffer_bytes(profile.width, profile.height)
            .max((out_stride as usize) * (profile.height as usize) * 2)
            .clamp(4 * 1024 * 1024, MAX_VIDEO_FRAME);
        let camera = Self {
            native,
            buffer: vec![0; cap],
            width: profile.width,
            height: profile.height,
            pixel_format,
            stride: out_stride as usize,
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
            n => {
                let n = n as usize;
                let data = self.tight_frame(n)?;
                Ok(Some(Frame {
                    data,
                    width: self.width,
                    height: self.height,
                    pixel_format: self.pixel_format,
                    missed: std::mem::take(&mut self.missed),
                }))
            }
        }
    }

    fn tight_frame(&self, len: usize) -> Result<Arc<[u8]>, ()> {
        if self.pixel_format == PixelFormat::Mjpeg {
            return Ok(Arc::from(&self.buffer[..len]));
        }
        let expected = self.pixel_format.buffer_bytes(self.width, self.height);
        let w = self.width as usize;
        let h = self.height as usize;
        let (row_bytes, rows) = match self.pixel_format {
            PixelFormat::Nv12 => (w, h + h / 2),
            PixelFormat::P010 => (w * 2, h + h / 2),
            PixelFormat::Yuyv | PixelFormat::Uyvy => (w * 2, h),
            PixelFormat::Bgra => (w * 4, h),
            PixelFormat::Mjpeg => unreachable!(),
        };
        if self.stride <= row_bytes {
            if len < expected {
                return Err(());
            }
            return Ok(Arc::from(&self.buffer[..expected]));
        }
        if len < self.stride * (rows - 1) + row_bytes {
            return Err(());
        }
        let mut tight = Vec::with_capacity(expected);
        for row in 0..rows {
            let start = row * self.stride;
            tight.extend_from_slice(&self.buffer[start..start + row_bytes]);
        }
        Ok(tight.into())
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        // SAFETY: balances the successful open once, after the last read.
        unsafe { sf_v4l_close(self.native.as_ptr()) }
    }
}
