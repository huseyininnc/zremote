//! Wire messages shared by the agent and every client.
//!
//! Every message travels as a frame: a 4-byte little-endian length followed by the
//! postcard encoding of the message. The control stream carries `ClientMsg` from the
//! phone and `ServerMsg` from the agent.

use serde::{Deserialize, Serialize};

/// Bumped on any incompatible change to the types below.
pub const PROTOCOL_VERSION: u32 = 3;

/// Largest frame either side accepts. Icons are the biggest payload in this phase.
pub const MAX_FRAME_LEN: u32 = 4 * 1024 * 1024;

/// QUIC application close code: the device is not in the agent's trust list.
pub const CLOSE_NOT_PAIRED: u32 = 1;
/// QUIC application close code: the two sides speak different protocol versions.
pub const CLOSE_PROTOCOL: u32 = 2;

/// Native window id on the host (X11 window id, HWND, CGWindowID).
pub type WindowId = u64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workspace {
    pub index: u32,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowInfo {
    pub id: WindowId,
    pub title: String,
    /// Application identifier: WM_CLASS class on X11, used to group and to pick an icon.
    pub app_id: String,
    /// `None` when the window is shown on every workspace.
    pub workspace: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub workspaces: Vec<Workspace>,
    pub current_workspace: u32,
    /// In stacking order, bottom first.
    pub windows: Vec<WindowInfo>,
    pub active_window: Option<WindowId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DesktopEvent {
    WindowAdded(WindowInfo),
    WindowChanged(WindowInfo),
    WindowRemoved(WindowId),
    /// PNG bytes. Sent after `WindowAdded` and whenever the icon changes.
    WindowIcon {
        id: WindowId,
        png: Vec<u8>,
    },
    WorkspacesChanged(Vec<Workspace>),
    CurrentWorkspace(u32),
    ActiveWindow(Option<WindowId>),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ClientMsg {
    Hello {
        protocol_version: u32,
        device_name: String,
        /// One-time token from the QR code. Needed only while the device is not yet trusted.
        pairing_token: Option<String>,
    },
    /// Bring the window to the desktop's current workspace, fit it to the phone's view
    /// (pixels, any orientation) and stream it. Replaces any window already streaming.
    OpenWindow {
        id: WindowId,
        view_width: u32,
        view_height: u32,
    },
    /// Stop streaming and put the window back where it was.
    CloseWindow,
    Input(InputEvent),
    /// Asks for the applications that can be started; answered by `Apps`, then `AppIcon`s.
    ListApps,
    /// Starts the application with this `AppEntry::id`.
    LaunchApp {
        id: String,
    },
}

/// An application the computer can start (a desktop entry on Linux).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppEntry {
    pub id: String,
    pub name: String,
    pub comment: String,
    /// Lowercase names its windows are likely to carry as `WindowInfo::app_id`, so the
    /// phone can recognize the window a launch opens.
    pub window_classes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Key {
    Enter,
    Backspace,
    Delete,
    Tab,
    Escape,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
}

/// Pointer positions are fractions (0..1) of the streamed frame, so they stay valid
/// while the window is resized.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum InputEvent {
    PointerMove {
        x: f32,
        y: f32,
    },
    Button {
        button: MouseButton,
        pressed: bool,
        x: f32,
        y: f32,
    },
    /// In wheel clicks; positive `dy` scrolls down, positive `dx` scrolls right.
    Scroll {
        dx: f32,
        dy: f32,
    },
    Text(String),
    Key(Key),
}

/// One encoded H.264 access unit (Annex-B), sent on the stream's own unidirectional
/// QUIC stream so video never waits behind control messages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoFrame {
    pub pts_us: u64,
    pub keyframe: bool,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServerMsg {
    Hello {
        protocol_version: u32,
        host_name: String,
        os: String,
    },
    Snapshot(Snapshot),
    Event(DesktopEvent),
    /// Frames for `id` follow on a new unidirectional stream; sent again when the size changes.
    StreamStarted {
        id: WindowId,
        width: u32,
        height: u32,
    },
    StreamEnded {
        id: WindowId,
        reason: String,
    },
    /// Sorted by name.
    Apps(Vec<AppEntry>),
    AppIcon {
        id: String,
        png: Vec<u8>,
    },
    LaunchFailed {
        id: String,
        reason: String,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("frame of {0} bytes exceeds the {MAX_FRAME_LEN} byte limit")]
    TooLarge(usize),
    #[error("malformed message: {0}")]
    Decode(#[from] postcard::Error),
}

/// Encodes `msg` as a complete frame, length prefix included.
pub fn encode_frame<T: Serialize>(msg: &T) -> Result<Vec<u8>, FrameError> {
    let mut buf = vec![0u8; 4];
    let mut buf = postcard::to_extend(msg, std::mem::take(&mut buf))?;
    let len = buf.len() - 4;
    if len > MAX_FRAME_LEN as usize {
        return Err(FrameError::TooLarge(len));
    }
    buf[..4].copy_from_slice(&(len as u32).to_le_bytes());
    Ok(buf)
}

/// Reads the payload length from a frame header and checks it against the limit.
pub fn frame_len(header: [u8; 4]) -> Result<usize, FrameError> {
    let len = u32::from_le_bytes(header);
    if len > MAX_FRAME_LEN {
        return Err(FrameError::TooLarge(len as usize));
    }
    Ok(len as usize)
}

/// Decodes a frame payload (the bytes after the length prefix).
pub fn decode_payload<'a, T: Deserialize<'a>>(payload: &'a [u8]) -> Result<T, FrameError> {
    Ok(postcard::from_bytes(payload)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip<T>(msg: T)
    where
        T: Serialize + for<'a> Deserialize<'a> + PartialEq + std::fmt::Debug,
    {
        let frame = encode_frame(&msg).unwrap();
        let len = frame_len(frame[..4].try_into().unwrap()).unwrap();
        assert_eq!(len, frame.len() - 4);
        let back: T = decode_payload(&frame[4..]).unwrap();
        assert_eq!(back, msg);
    }

    fn window(id: WindowId) -> WindowInfo {
        WindowInfo {
            id,
            title: "zremote – Terminal ğüşiöç".into(),
            app_id: "Xfce4-terminal".into(),
            workspace: Some(2),
        }
    }

    #[test]
    fn server_messages_roundtrip() {
        roundtrip(ServerMsg::Hello {
            protocol_version: PROTOCOL_VERSION,
            host_name: "laptop".into(),
            os: "linux".into(),
        });
        roundtrip(ServerMsg::Snapshot(Snapshot {
            workspaces: (0..4)
                .map(|i| Workspace {
                    index: i,
                    name: format!("{}", i + 1),
                })
                .collect(),
            current_workspace: 3,
            windows: vec![window(0x3a0_0007), window(0x420_0003)],
            active_window: Some(0x420_0003),
        }));
        for ev in [
            DesktopEvent::WindowAdded(window(1)),
            DesktopEvent::WindowChanged(window(1)),
            DesktopEvent::WindowRemoved(1),
            DesktopEvent::WindowIcon {
                id: 1,
                png: vec![0x89, b'P', b'N', b'G'],
            },
            DesktopEvent::WorkspacesChanged(vec![]),
            DesktopEvent::CurrentWorkspace(0),
            DesktopEvent::ActiveWindow(None),
        ] {
            roundtrip(ServerMsg::Event(ev));
        }
    }

    #[test]
    fn client_messages_roundtrip() {
        roundtrip(ClientMsg::Hello {
            protocol_version: PROTOCOL_VERSION,
            device_name: "CMF Phone 1".into(),
            pairing_token: Some("00ff".into()),
        });
        roundtrip(ClientMsg::OpenWindow {
            id: 0x420_0003,
            view_width: 1080,
            view_height: 2400,
        });
        roundtrip(ClientMsg::CloseWindow);
        roundtrip(ClientMsg::ListApps);
        roundtrip(ClientMsg::LaunchApp {
            id: "firefox-esr.desktop".into(),
        });
        for ev in [
            InputEvent::PointerMove { x: 0.5, y: 0.25 },
            InputEvent::Button {
                button: MouseButton::Right,
                pressed: true,
                x: 0.1,
                y: 0.9,
            },
            InputEvent::Scroll { dx: 0.0, dy: -3.0 },
            InputEvent::Text("merhaba ğüş".into()),
            InputEvent::Key(Key::Enter),
        ] {
            roundtrip(ClientMsg::Input(ev));
        }
    }

    #[test]
    fn stream_messages_roundtrip() {
        roundtrip(ServerMsg::Apps(vec![AppEntry {
            id: "org.xfce.mousepad.desktop".into(),
            name: "Mousepad".into(),
            comment: "Simple text editor".into(),
            window_classes: vec!["mousepad".into()],
        }]));
        roundtrip(ServerMsg::AppIcon {
            id: "org.xfce.mousepad.desktop".into(),
            png: vec![0x89, b'P', b'N', b'G'],
        });
        roundtrip(ServerMsg::LaunchFailed {
            id: "gone.desktop".into(),
            reason: "no such application".into(),
        });
        roundtrip(ServerMsg::StreamStarted {
            id: 7,
            width: 470,
            height: 1044,
        });
        roundtrip(ServerMsg::StreamEnded {
            id: 7,
            reason: "window closed".into(),
        });
        roundtrip(VideoFrame {
            pts_us: 33_333,
            keyframe: true,
            data: vec![0, 0, 0, 1, 0x67],
        });
    }

    #[test]
    fn oversized_frame_is_rejected() {
        let header = (MAX_FRAME_LEN + 1).to_le_bytes();
        assert!(matches!(frame_len(header), Err(FrameError::TooLarge(_))));

        let big = ServerMsg::Event(DesktopEvent::WindowIcon {
            id: 1,
            png: vec![0; MAX_FRAME_LEN as usize],
        });
        assert!(matches!(encode_frame(&big), Err(FrameError::TooLarge(_))));
    }

    #[test]
    fn garbage_payload_is_an_error() {
        assert!(decode_payload::<ServerMsg>(&[0xff, 0xff, 0xff]).is_err());
    }
}

impl Snapshot {
    /// Events that turn `self` into `next`. Stacking order is not carried over.
    pub fn diff(&self, next: &Snapshot) -> Vec<DesktopEvent> {
        let mut events = Vec::new();
        if self.workspaces != next.workspaces {
            events.push(DesktopEvent::WorkspacesChanged(next.workspaces.clone()));
        }
        for old in &self.windows {
            if !next.windows.iter().any(|w| w.id == old.id) {
                events.push(DesktopEvent::WindowRemoved(old.id));
            }
        }
        for new in &next.windows {
            match self.windows.iter().find(|w| w.id == new.id) {
                None => events.push(DesktopEvent::WindowAdded(new.clone())),
                Some(old) if old != new => events.push(DesktopEvent::WindowChanged(new.clone())),
                Some(_) => {}
            }
        }
        if self.current_workspace != next.current_workspace {
            events.push(DesktopEvent::CurrentWorkspace(next.current_workspace));
        }
        if self.active_window != next.active_window {
            events.push(DesktopEvent::ActiveWindow(next.active_window));
        }
        events
    }

    /// Applies an event received from the agent. Icon events do not touch the snapshot.
    pub fn apply(&mut self, event: &DesktopEvent) {
        match event {
            DesktopEvent::WindowAdded(w) | DesktopEvent::WindowChanged(w) => {
                match self.windows.iter_mut().find(|x| x.id == w.id) {
                    Some(slot) => *slot = w.clone(),
                    None => self.windows.push(w.clone()),
                }
            }
            DesktopEvent::WindowRemoved(id) => self.windows.retain(|w| w.id != *id),
            DesktopEvent::WindowIcon { .. } => {}
            DesktopEvent::WorkspacesChanged(ws) => self.workspaces = ws.clone(),
            DesktopEvent::CurrentWorkspace(i) => self.current_workspace = *i,
            DesktopEvent::ActiveWindow(id) => self.active_window = *id,
        }
    }
}

#[cfg(test)]
mod model_tests {
    use super::*;

    fn win(id: WindowId, title: &str, ws: Option<u32>) -> WindowInfo {
        WindowInfo {
            id,
            title: title.into(),
            app_id: "kitty".into(),
            workspace: ws,
        }
    }

    fn sorted(mut s: Snapshot) -> Snapshot {
        s.windows.sort_by_key(|w| w.id);
        s
    }

    #[test]
    fn diff_then_apply_reaches_the_new_snapshot() {
        let old = Snapshot {
            workspaces: vec![Workspace {
                index: 0,
                name: "1".into(),
            }],
            current_workspace: 0,
            windows: vec![
                win(1, "a", Some(0)),
                win(2, "b", Some(0)),
                win(3, "c", None),
            ],
            active_window: Some(1),
        };
        let new = Snapshot {
            workspaces: vec![
                Workspace {
                    index: 0,
                    name: "1".into(),
                },
                Workspace {
                    index: 1,
                    name: "web".into(),
                },
            ],
            current_workspace: 1,
            windows: vec![
                win(1, "a renamed", Some(0)),
                win(3, "c", Some(1)),
                win(4, "d", Some(1)),
            ],
            active_window: Some(4),
        };

        let events = old.diff(&new);
        assert!(events.contains(&DesktopEvent::WindowRemoved(2)));
        assert!(events.contains(&DesktopEvent::WindowAdded(win(4, "d", Some(1)))));
        assert_eq!(events.len(), 7);

        let mut patched = old.clone();
        for e in &events {
            patched.apply(e);
        }
        assert_eq!(sorted(patched), sorted(new.clone()));
        assert!(new.diff(&new).is_empty());
    }
}
