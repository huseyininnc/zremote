//! Desktop access behind one trait so Windows and macOS can be added next to X11.

use anyhow::Result;
use zremote_proto::{InputEvent, Snapshot, WindowId};

#[cfg(target_os = "linux")]
mod uinput;
#[cfg(target_os = "linux")]
mod x11;
#[cfg(target_os = "linux")]
mod x11_window;

/// Prepares input devices ahead of the first window, so the first scroll is not lost
/// while the desktop picks up a new device.
pub fn warm_input() {
    #[cfg(target_os = "linux")]
    let _ = uinput::wheel();
}

/// What the last burst of desktop events touched, beyond what a new snapshot shows.
#[derive(Debug, Default)]
pub struct Change {
    pub icons: Vec<WindowId>,
}

pub trait WindowSource: Send {
    /// Current workspaces and user-facing windows (no panels, docks or desktop).
    fn snapshot(&mut self) -> Result<Snapshot>;

    /// The window's icon as PNG, at least 64 px when the application offers one.
    fn icon_png(&mut self, id: WindowId) -> Result<Option<Vec<u8>>>;

    /// Blocks until the desktop may have changed, then returns after the burst settles.
    fn wait_change(&mut self) -> Result<Change>;
}

#[cfg(target_os = "linux")]
pub fn open() -> Result<Box<dyn WindowSource>> {
    Ok(Box::new(x11::X11Source::connect()?))
}

#[cfg(not(target_os = "linux"))]
pub fn open() -> Result<Box<dyn WindowSource>> {
    anyhow::bail!("this platform is not supported yet")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowEvent {
    Damaged,
    Resized(u32, u32),
    Gone(String),
}

/// A window taken over by the phone. Dropping it puts the window back.
pub trait WindowSession: Send {
    fn size(&self) -> (u32, u32);
    /// Never blocks; returns what happened since the last call.
    fn poll_events(&mut self) -> Result<Vec<WindowEvent>>;
    /// The window's pixels as 32-bit BGRX rows, `size()` large.
    fn capture(&mut self) -> Result<Vec<u8>>;
    fn inject(&mut self, event: &InputEvent) -> Result<()>;
    /// Fits the window to a new view size (phone rotated); the saved original stays.
    fn refit(&mut self, view_width: u32, view_height: u32) -> Result<()>;
    fn restore(&mut self) -> Result<()>;
}

#[cfg(target_os = "linux")]
pub fn open_window(
    id: WindowId,
    view_width: u32,
    view_height: u32,
) -> Result<Box<dyn WindowSession>> {
    Ok(Box::new(x11_window::X11Window::open(
        id,
        view_width,
        view_height,
    )?))
}

#[cfg(not(target_os = "linux"))]
pub fn open_window(
    _id: WindowId,
    _view_width: u32,
    _view_height: u32,
) -> Result<Box<dyn WindowSession>> {
    anyhow::bail!("this platform is not supported yet")
}
