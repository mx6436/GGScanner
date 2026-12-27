use anyhow::anyhow;

use super::{FocusRequest, NativeWindow, NativeWindowHandle, Rect, Result};

/// Client-area rect in desktop coordinates. Under the gamescope controller the
/// captured target is the whole gamescope output anchored at (0, 0).
pub(super) fn client_rect(window: NativeWindowHandle) -> Result<Rect<i32>> {
    crate::gamescope::client_rect(window)
}

pub(super) fn is_valid(window: NativeWindowHandle) -> bool {
    crate::gamescope::is_alive(window)
}

/// Gamescope owns its own input seat; libei injection goes straight to it, so
/// there is no host-window foreground state to track.
pub(super) fn is_foreground(window: NativeWindowHandle) -> bool {
    is_valid(window)
}

pub(super) fn request_focus(window: NativeWindowHandle, _: bool) -> Result<FocusRequest> {
    if is_valid(window) {
        Ok(FocusRequest::Granted)
    } else {
        Err(anyhow!("gamescope instance {window} is not running"))
    }
}

pub(super) fn enumerate() -> Result<Vec<(NativeWindow, String)>> {
    Ok(crate::gamescope::find_instances()?
        .into_iter()
        .map(|instance| {
            (
                NativeWindow(instance.display_no),
                format!("gamescope-{}", instance.display_no),
            )
        })
        .collect())
}
