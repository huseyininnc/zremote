# Architecture

zremote has two programs: `zremote-agent` on the Linux computer and the Android app. They talk over one QUIC connection. Everything that touches the network or the protocol is Rust and is shared between the two sides; the Kotlin code in the app draws the UI, decodes video and turns touches into input events.

## Connection

- Transport: QUIC (quinn 0.11, rustls with the ring provider, TLS 1.3). Keep-alive every 5 s, idle timeout 10 s.
- Path MTU discovery is capped at 1252 bytes of UDP payload, because `tailscale0` has an MTU of 1280.
- Both sides use self-signed certificates (rcgen). The phone pins the agent's SHA-256 fingerprint from the QR code. The agent accepts any client certificate at the TLS layer, then looks the fingerprint up in its trusted device list and closes the connection with code `CLOSE_NOT_PAIRED` (1) if it is unknown and no valid pairing token was sent.
- The pairing URI is `zremote://pair?a=<ip:port>&fp=<sha256>&t=<token>`. The token works once, while `serve --pair` is running.
- The phone reconnects on its own after a network drop and reopens the window it was showing.

## Streams and messages

Messages are postcard-encoded and framed with a 4-byte little-endian length (maximum 4 MiB).

The bidirectional stream carries control:

- Client to agent: `Hello` (protocol version, device name, optional pairing token), `OpenWindow { id, view_width, view_height }`, `CloseWindow`, `Input(InputEvent)`.
- Agent to client: a full `Snapshot` of workspaces and windows, then `DesktopEvent`s (window added, changed, removed, icon, workspaces, current workspace, active window), `StreamStarted { id, width, height }` and `StreamEnded`.

Video goes on unidirectional streams, one per window size. Each starts with its `StreamStarted` header followed by `VideoFrame { pts_us, keyframe, data }` messages holding Annex-B H.264. Keeping video off the control stream means a large keyframe never delays a click. When the window size changes (the phone was rotated), the agent finishes the old stream and opens a new one; the phone drops frames from any stream older than the newest.

Pointer coordinates in `InputEvent` are fractions of the streamed frame (0..1), so they stay valid while the window is being resized.

## Agent

`crates/agent/src/platform/x11.rs` builds the window list from EWMH properties (`_NET_CLIENT_LIST_STACKING`, `_NET_WM_DESKTOP`, `_NET_WM_NAME`, `WM_CLASS`) and skips docks, desktops and windows with `_NET_WM_STATE_SKIP_TASKBAR`. Icons come from `_NET_WM_ICON`, are converted to PNG at 64 px or more, and are sent once per change.

Opening a window (`platform/x11_window.rs`):

1. Remember its workspace, geometry and fullscreen or maximized state.
2. If it is on another workspace, move it to the current one (`_NET_WM_DESKTOP`). xfwm4 unmaps windows on hidden workspaces, and an unmapped window has no pixmap to capture.
3. Clear fullscreen and maximized, then resize it with `_NET_MOVERESIZE_WINDOW` to the largest size with the phone's aspect ratio that fits the work area minus the frame decorations.
4. Activate and raise it.

Closing restores geometry first, then the maximized or fullscreen state, then the workspace, and calls `sync()`; xfwm4 ignores a resize request for a window that is already on a hidden workspace.

Capture uses XComposite (`NameWindowPixmap`) and XDamage. A frame is grabbed only after damage, at most every 16 ms, and fed as raw BGRX into an `ffmpeg` child process. `encoder.rs` probes for `h264_nvenc` (preset p1, ultra-low-latency tune, CBR 8 Mbit/s, no B-frames) and falls back to `libx264` ultrafast/zerolatency at 6 Mbit/s.

Input is injected with XTest, except scrolling: XTest can only press wheel buttons 4-7, and toolkits that read XInput2 scroll valuators (kitty among them) ignore those. When `/dev/uinput` is writable the agent creates a virtual device named "zremote wheel" and sends `REL_WHEEL`/`REL_WHEEL_HI_RES` events through it, at the pointer position XTest set. Before text or key events the agent gives the window focus, because XTest delivers keys to whichever window has focus.

## Phone

`crates/mobile` exposes a `Session` object and a `DesktopListener` callback interface to Kotlin with uniffi 0.33. It owns the QUIC connection, applies `DesktopEvent`s to its snapshot and hands the app full state updates, icons and video frames.

The Android app (`android/`) is Jetpack Compose with Material 3:

- `PairingScreen`: scans the QR code with Google's code scanner, so the app does not need the camera permission.
- `DesktopScreen`: workspace filter chips, search and the window list.
- `WindowScreen`: a `SurfaceView` fed by `VideoDecoder` (MediaCodec), the touch handler, the keyboard bridge and the window switcher.
- `KeyboardBridge`: an off-screen text field. Each change is sent as the difference from the text the computer already has, so autocorrect turns into backspaces plus the new word.

Touch mapping: tap is a left click; drag scrolls in wheel steps; long press is a right click; long press then drag, or a drag starting within 28 dp of the right edge, holds the left button; a horizontal two-finger swipe switches to the previous or next window.
