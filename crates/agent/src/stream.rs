//! One window streamed to one phone: capture, encode and input on a dedicated thread.

use std::sync::mpsc::{self, TryRecvError};
use std::time::{Duration, Instant};

use anyhow::Result;
use tokio::sync::mpsc as tmpsc;
use zremote_proto::{InputEvent, WindowId};

use crate::encoder::{EncodedFrame, Encoder};
use crate::platform::{self, WindowEvent};

pub enum Command {
    Input(InputEvent),
    /// Same window asked again: fit to the new view and restart the encoder, which
    /// gives the phone a fresh keyframe.
    Refit {
        view_width: u32,
        view_height: u32,
    },
    Stop,
}

pub enum Output {
    /// A new encoder started; frames that follow have this size.
    Started {
        width: u32,
        height: u32,
    },
    Frame(EncodedFrame),
    Ended(String),
}

/// Frames are taken at most this often, even when the window redraws faster.
const FRAME_INTERVAL: Duration = Duration::from_millis(16);

pub struct StreamHandle {
    pub id: WindowId,
    /// Tags this stream's outputs, so late output of a replaced stream is ignored.
    pub seq: u64,
    commands: mpsc::Sender<Command>,
}

impl StreamHandle {
    pub fn input(&self, event: InputEvent) {
        let _ = self.commands.send(Command::Input(event));
    }

    pub fn refit(&self, view_width: u32, view_height: u32) {
        let _ = self.commands.send(Command::Refit {
            view_width,
            view_height,
        });
    }
}

impl Drop for StreamHandle {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Stop);
    }
}

pub fn start(
    id: WindowId,
    view_width: u32,
    view_height: u32,
    seq: u64,
    out: tmpsc::Sender<(u64, Output)>,
) -> Result<StreamHandle> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name(format!("stream-{id:#x}"))
        .spawn(move || {
            let reason = match run(id, view_width, view_height, seq, &rx, &out) {
                Ok(reason) => reason,
                Err(e) => format!("{e:#}"),
            };
            tracing::info!(window = format!("{id:#x}"), reason, "stream ended");
            let _ = out.blocking_send((seq, Output::Ended(reason)));
        })?;
    Ok(StreamHandle {
        id,
        seq,
        commands: tx,
    })
}

fn run(
    id: WindowId,
    view_width: u32,
    view_height: u32,
    seq: u64,
    commands: &mpsc::Receiver<Command>,
    out: &tmpsc::Sender<(u64, Output)>,
) -> Result<String> {
    let mut session = platform::open_window(id, view_width, view_height)?;
    // Give the window manager a moment to apply the new size before the first frame.
    std::thread::sleep(Duration::from_millis(120));
    session.poll_events()?;

    let new_encoder = |w: u32, h: u32| -> Result<Encoder> {
        let frames = out.clone();
        let enc = Encoder::start(w, h, move |f| {
            let _ = frames.blocking_send((seq, Output::Frame(f)));
        })?;
        let (width, height) = enc.size();
        let _ = out.blocking_send((seq, Output::Started { width, height }));
        Ok(enc)
    };
    let (w, h) = session.size();
    let mut encoder = new_encoder(w, h)?;
    let mut dirty = true;
    let mut last_frame = Instant::now() - FRAME_INTERVAL;

    let reason = loop {
        loop {
            match commands.try_recv() {
                Ok(Command::Input(event)) => {
                    if let Err(e) = session.inject(&event) {
                        tracing::warn!("input failed: {e:#}");
                    }
                }
                Ok(Command::Refit {
                    view_width,
                    view_height,
                }) => {
                    session.refit(view_width, view_height)?;
                    std::thread::sleep(Duration::from_millis(120));
                    session.poll_events()?;
                    let (w, h) = session.size();
                    encoder = new_encoder(w, h)?;
                    dirty = true;
                }
                Ok(Command::Stop) | Err(TryRecvError::Disconnected) => {
                    session.restore()?;
                    return Ok("closed".into());
                }
                Err(TryRecvError::Empty) => break,
            }
        }
        let mut gone = None;
        for event in session.poll_events()? {
            match event {
                WindowEvent::Damaged => dirty = true,
                WindowEvent::Resized(w, h) => {
                    encoder = new_encoder(w, h)?;
                    dirty = true;
                }
                WindowEvent::Gone(reason) => gone = Some(reason),
            }
        }
        if let Some(reason) = gone {
            break reason;
        }
        if dirty && last_frame.elapsed() >= FRAME_INTERVAL {
            // Fails while the window is unmapped; the next MapNotify marks it dirty again.
            if let Ok(pixels) = session.capture() {
                let (cw, _) = session.size();
                if cw >= encoder.size().0 {
                    encoder.push(&pixels, cw)?;
                }
                last_frame = Instant::now();
            }
            dirty = false;
        }
        std::thread::sleep(Duration::from_millis(4));
    };
    session.restore()?;
    Ok(reason)
}
