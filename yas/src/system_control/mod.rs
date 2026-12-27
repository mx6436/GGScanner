mod gesture;

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(target_os = "windows")]
pub mod windows;

#[cfg(target_os = "linux")]
pub use linux::gamescope_control::GamescopeControl as SystemControl;
#[cfg(target_os = "macos")]
pub use macos::macos_control::MacOSControl as SystemControl;
#[cfg(target_os = "windows")]
pub use windows::windows_control::WindowsSystemControl as SystemControl;

/// Initialize the selected native backend and fail before any game input if
/// required Linux input access is unavailable. Windows needs no preflight.
/// On Linux the handle selects the gamescope instance (EIS socket).
pub fn prepared_control(window: crate::window::NativeWindowHandle) -> anyhow::Result<SystemControl> {
    #[cfg(target_os = "linux")]
    let control = {
        let mut control = SystemControl::new(window);
        control.prepare()?;
        control
    };
    #[cfg(not(target_os = "linux"))]
    let control = {
        let _ = window;
        SystemControl::new()
    };
    Ok(control)
}
