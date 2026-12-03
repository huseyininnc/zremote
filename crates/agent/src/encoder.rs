//! H.264 encoding through an `ffmpeg` child process: NVENC when the GPU has it,
//! libx264 otherwise. Raw BGRX frames go in on stdin, Annex-B comes out on stdout.

use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::OnceLock;
use std::time::Instant;

use anyhow::{Context, Result, bail};

#[derive(Debug, Clone)]
pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub keyframe: bool,
    /// When the matching raw frame was handed to the encoder.
    pub submitted: Instant,
}

pub struct Encoder {
    child: Child,
    stdin: ChildStdin,
    width: u32,
    height: u32,
    submitted: std::sync::mpsc::Sender<Instant>,
    scratch: Vec<u8>,
}

fn codec_args() -> &'static [&'static str] {
    static ARGS: OnceLock<&'static [&'static str]> = OnceLock::new();
    ARGS.get_or_init(|| {
        let nvenc: &'static [&'static str] = &[
            "-c:v",
            "h264_nvenc",
            "-preset",
            "p1",
            "-tune",
            "ull",
            "-zerolatency",
            "1",
            "-delay",
            "0",
            "-rc",
            "cbr",
            "-b:v",
            "8M",
            "-bf",
            "0",
            "-g",
            "300",
            "-forced-idr",
            "1",
            "-profile:v",
            "high",
        ];
        let x264: &'static [&'static str] = &[
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-tune",
            "zerolatency",
            "-b:v",
            "6M",
            "-bf",
            "0",
            "-g",
            "300",
            "-profile:v",
            "high",
        ];
        let probe = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i"])
            .arg("color=black:s=256x256:d=0.1")
            .args(nvenc)
            .args(["-f", "null", "-"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if probe.is_ok_and(|s| s.success()) {
            tracing::info!("encoding with NVENC");
            nvenc
        } else {
            tracing::info!("NVENC unavailable, encoding with libx264");
            x264
        }
    })
}

impl Encoder {
    /// `on_frame` runs on a reader thread for every access unit.
    pub fn start(
        width: u32,
        height: u32,
        mut on_frame: impl FnMut(EncodedFrame) + Send + 'static,
    ) -> Result<Self> {
        // 4:2:0 needs even dimensions; an odd last row or column is dropped.
        let (w, h) = (width & !1, height & !1);
        if w < 16 || h < 16 {
            bail!("window too small to encode: {width}x{height}");
        }
        let mut child = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "bgr0",
            ])
            .args([
                "-video_size",
                &format!("{w}x{h}"),
                "-framerate",
                "60",
                "-i",
                "pipe:0",
                "-an",
            ])
            .args(codec_args())
            .args(["-pix_fmt", "yuv420p", "-bsf:v", "h264_metadata=aud=insert"])
            .args(["-flush_packets", "1", "-f", "h264", "pipe:1"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .context("starting ffmpeg (is it installed?)")?;
        let stdin = child.stdin.take().context("ffmpeg stdin")?;
        let mut stdout = child.stdout.take().context("ffmpeg stdout")?;
        let (tx, rx) = std::sync::mpsc::channel::<Instant>();

        std::thread::Builder::new()
            .name("encoder-out".into())
            .spawn(move || {
                let mut splitter = AuSplitter::default();
                let mut buf = vec![0u8; 256 * 1024];
                let fd = stdout.as_raw_fd();
                loop {
                    // An access unit is complete when the next one starts or when ffmpeg
                    // goes quiet: it writes each packet in one burst.
                    let ready = poll_readable(fd, if splitter.pending() { 3 } else { -1 });
                    if !ready {
                        if let Some(au) = splitter.flush() {
                            emit(&mut on_frame, &rx, au);
                        }
                        continue;
                    }
                    match stdout.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            for au in splitter.push(&buf[..n]) {
                                emit(&mut on_frame, &rx, au);
                            }
                        }
                    }
                }
            })?;

        Ok(Self {
            child,
            stdin,
            width: w,
            height: h,
            submitted: tx,
            scratch: Vec::new(),
        })
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// `bgrx` holds rows of `src_width` 4-byte pixels, at least `size()` large.
    pub fn push(&mut self, bgrx: &[u8], src_width: u32) -> Result<()> {
        let row = self.width as usize * 4;
        let src_row = src_width as usize * 4;
        let frame: &[u8] = if src_row == row {
            &bgrx[..row * self.height as usize]
        } else {
            self.scratch.clear();
            for y in 0..self.height as usize {
                self.scratch
                    .extend_from_slice(&bgrx[y * src_row..y * src_row + row]);
            }
            &self.scratch
        };
        let _ = self.submitted.send(Instant::now());
        self.stdin.write_all(frame).context("writing to ffmpeg")?;
        Ok(())
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn emit(
    on_frame: &mut impl FnMut(EncodedFrame),
    submitted: &std::sync::mpsc::Receiver<Instant>,
    data: Vec<u8>,
) {
    let keyframe = nal_types(&data).any(|t| t == 5);
    // Parameter-set-only units are not frames; they ride along with the next one.
    let submitted = submitted.try_recv().unwrap_or_else(|_| Instant::now());
    on_frame(EncodedFrame {
        data,
        keyframe,
        submitted,
    });
}

fn poll_readable(fd: i32, timeout_ms: i32) -> bool {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid pollfd for the duration of the call.
    let n = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
    n > 0
}

/// Splits an Annex-B byte stream into access units at access unit delimiters (NAL 9).
#[derive(Default)]
struct AuSplitter {
    buf: Vec<u8>,
}

impl AuSplitter {
    fn pending(&self) -> bool {
        !self.buf.is_empty()
    }

    fn push(&mut self, data: &[u8]) -> Vec<Vec<u8>> {
        self.buf.extend_from_slice(data);
        let mut out = Vec::new();
        loop {
            // Look for an AUD after the one the buffer starts with.
            let starts: Vec<usize> = aud_positions(&self.buf).collect();
            match starts.iter().find(|&&p| p > 0) {
                Some(&next) => {
                    let rest = self.buf.split_off(next);
                    out.push(std::mem::replace(&mut self.buf, rest));
                }
                None => break,
            }
        }
        out
    }

    fn flush(&mut self) -> Option<Vec<u8>> {
        (!self.buf.is_empty()).then(|| std::mem::take(&mut self.buf))
    }
}

fn aud_positions(buf: &[u8]) -> impl Iterator<Item = usize> + '_ {
    (0..buf.len().saturating_sub(4)).filter(move |&i| {
        buf[i] == 0
            && buf[i + 1] == 0
            && buf[i + 2] == 0
            && buf[i + 3] == 1
            && buf[i + 4] & 0x1f == 9
    })
}

fn nal_types(au: &[u8]) -> impl Iterator<Item = u8> + '_ {
    (0..au.len().saturating_sub(3))
        .filter(move |&i| au[i] == 0 && au[i + 1] == 0 && au[i + 2] == 1)
        .map(move |i| au[i + 3] & 0x1f)
}

#[cfg(test)]
mod tests {
    use super::*;

    const AUD: [u8; 6] = [0, 0, 0, 1, 0x09, 0xf0];

    #[test]
    fn splits_on_access_unit_delimiters() {
        let mut s = AuSplitter::default();
        let mut stream = AUD.to_vec();
        stream.extend([0, 0, 0, 1, 0x65, 1, 2, 3]);
        stream.extend(AUD);
        stream.extend([0, 0, 0, 1, 0x41, 9]);
        let (a, b) = stream.split_at(9);
        assert!(s.push(a).is_empty());
        let aus = s.push(b);
        assert_eq!(aus.len(), 1);
        assert!(nal_types(&aus[0]).any(|t| t == 5));
        let last = s.flush().unwrap();
        assert_eq!(last.last(), Some(&9));
        assert!(!nal_types(&last).any(|t| t == 5));
    }
}
