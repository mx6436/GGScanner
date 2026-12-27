use std::ffi::{c_char, CStr};

use anyhow::{anyhow, Result};
use image::RgbImage;

use super::Capturer;
use crate::positioning::Rect;

#[repr(C)]
struct GsCapture {
    _private: [u8; 0],
}

unsafe extern "C" {
    fn gs_capture_create(node_id: u32) -> *mut GsCapture;
    fn gs_capture_init(cap: *mut GsCapture, width: *mut i32, height: *mut i32) -> i32;
    fn gs_capture_frame(
        cap: *mut GsCapture,
        out_rgb: *mut *mut u8,
        width: *mut i32,
        height: *mut i32,
    ) -> i32;
    fn gs_capture_free_frame(rgb: *mut u8);
    fn gs_capture_destroy(cap: *mut GsCapture);
    fn gs_capture_last_error(cap: *const GsCapture) -> *const c_char;
}

fn last_error(cap: *const GsCapture) -> String {
    if cap.is_null() {
        return "capture is null".into();
    }
    unsafe { CStr::from_ptr(gs_capture_last_error(cap)) }
        .to_string_lossy()
        .into_owned()
}

/// Captures the gamescope output through the PipeWire stream node advertised
/// by `gamescope_pipewire`. Frame dimensions come from the negotiated stream.
pub struct GamescopeCapturer {
    cap: *mut GsCapture,
    width: u32,
    height: u32,
    warned_stale: std::cell::Cell<bool>,
}

impl GamescopeCapturer {
    pub fn new(display_no: u32) -> Result<Self> {
        let instance = crate::gamescope::probe(display_no)?;
        let cap = unsafe { gs_capture_create(instance.pipewire_node_id) };
        if cap.is_null() {
            return Err(anyhow!(
                "failed to create gamescope PipeWire capture for node {}",
                instance.pipewire_node_id
            ));
        }

        let mut width = 0i32;
        let mut height = 0i32;
        let rc = unsafe { gs_capture_init(cap, &mut width, &mut height) };
        if rc < 0 || width <= 0 || height <= 0 {
            let message = last_error(cap);
            unsafe { gs_capture_destroy(cap) };
            return Err(anyhow!(
                "failed to initialize gamescope PipeWire capture: {message}"
            ));
        }
        if width != instance.width || height != instance.height {
            unsafe { gs_capture_destroy(cap) };
            return Err(anyhow!(
                "gamescope PipeWire frame size {width}x{height} does not match wl_output size {}x{}",
                instance.width,
                instance.height
            ));
        }
        crate::log_info!(
            "Gamescope 截图已初始化: display={}, node={}, {}x{}",
            "Gamescope capture initialized: display={}, node={}, {}x{}",
            display_no,
            instance.pipewire_node_id,
            width,
            height
        );
        Ok(Self {
            cap,
            width: width as u32,
            height: height as u32,
            warned_stale: std::cell::Cell::new(false),
        })
    }

    fn capture_full(&self) -> Result<RgbImage> {
        let mut out: *mut u8 = std::ptr::null_mut();
        let mut width = 0i32;
        let mut height = 0i32;
        let rc = unsafe { gs_capture_frame(self.cap, &mut out, &mut width, &mut height) };
        if rc < 0 {
            let message = last_error(self.cap);
            return Err(anyhow!("gamescope PipeWire capture failed: {message}"));
        }
        if out.is_null() || width <= 0 || height <= 0 {
            let message = last_error(self.cap);
            return Err(anyhow!(
                "gamescope PipeWire capture returned no frame: {message}"
            ));
        }
        if rc == 1 && !self.warned_stale.replace(true) {
            crate::log_warn!(
                "等待 gamescope 新帧超时，已复用上一帧",
                "Timed out waiting for a fresh gamescope frame; reusing the previous frame"
            );
        }
        if width as u32 != self.width || height as u32 != self.height {
            return Err(anyhow!(
                "gamescope frame size changed from {}x{} to {width}x{height}",
                self.width,
                self.height
            ));
        }
        let len = width as usize * height as usize * 3;
        let data = unsafe { std::slice::from_raw_parts(out as *const u8, len).to_vec() };
        unsafe { gs_capture_free_frame(out) };
        Ok(RgbImage::from_raw(width as u32, height as u32, data)
            .expect("captured RGB buffer length matches frame dimensions"))
    }
}

impl Drop for GamescopeCapturer {
    fn drop(&mut self) {
        if !self.cap.is_null() {
            unsafe { gs_capture_destroy(self.cap) };
            self.cap = std::ptr::null_mut();
        }
    }
}

impl Capturer<RgbImage> for GamescopeCapturer {
    fn capture_rect(&self, rect: Rect<i32>) -> Result<RgbImage> {
        anyhow::ensure!(
            rect.width > 0 && rect.height > 0,
            "capture dimensions must be positive"
        );
        let frame = self.capture_full()?;
        let fw = frame.width() as i64;
        let fh = frame.height() as i64;
        let req_w = i64::from(rect.width);
        let req_h = i64::from(rect.height);
        let left = i64::from(rect.left);
        let top = i64::from(rect.top);

        if left == 0 && top == 0 && req_w == fw && req_h == fh {
            return Ok(frame);
        }

        let x0 = left.max(0).min(fw);
        let y0 = top.max(0).min(fh);
        let x1 = (left + req_w).max(0).min(fw);
        let y1 = (top + req_h).max(0).min(fh);
        if x1 <= x0 || y1 <= y0 {
            return Ok(RgbImage::from_pixel(
                rect.width as u32,
                rect.height as u32,
                image::Rgb([0, 0, 0]),
            ));
        }

        let iw = (x1 - x0) as u32;
        let ih = (y1 - y0) as u32;
        let crop = image::imageops::crop_imm(&frame, x0 as u32, y0 as u32, iw, ih).to_image();
        if iw as i64 == req_w && ih as i64 == req_h {
            return Ok(crop);
        }

        let mut canvas =
            RgbImage::from_pixel(rect.width as u32, rect.height as u32, image::Rgb([0, 0, 0]));
        let paste_x = (x0 - left).max(0) as u32;
        let paste_y = (y0 - top).max(0) as u32;
        image::imageops::replace(&mut canvas, &crop, i64::from(paste_x), i64::from(paste_y));
        Ok(canvas)
    }
}
