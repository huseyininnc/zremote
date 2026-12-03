# zremote

Open one Linux window on your Android phone, full screen, and use it with touch and the phone keyboard.

Remote desktop apps send the whole 1920×1080 screen and shrink it onto a 6-inch display. zremote streams a single window instead, and before it does, it resizes that window on the computer to the phone's aspect ratio. A terminal opened from the phone in portrait is a tall, narrow terminal with readable text. Close it on the phone and the window goes back to the workspace, position and size it had before.

![Window list, a terminal with the phone keyboard, the window switcher and Firefox, all on the phone](docs/media/phone.png)

![VS Code on the phone in landscape](docs/media/landscape.png)

## What it does

- Lists every workspace and window on the computer, with app icons, and keeps the list live as windows open, close and move.
- Tap a window to open it. If it sits on another workspace, the agent moves it to the workspace the computer is showing, raises it and fits it to the phone. Turn the phone and the window is refitted to landscape.
- Touch input: tap to click, drag to scroll, long press to right-click. Long press and then drag, or drag from the right edge, to hold the left button (text selection, scrollbars).
- The Apps button lists the computer's installed desktop apps (from their `.desktop` files, with theme icons). Tap one and it starts on the computer; its window opens on the phone as soon as it appears. Terminal-only tools are left out.
- Typing goes through a hidden text field, so the phone's own keyboard works, including autocorrect and other languages.
- A switcher strip (the ⇄ button, or a two-finger swipe) jumps between recently used windows. Switching takes about 250 ms on a home network.
- Video is H.264 from `ffmpeg`, using NVENC when there is an NVIDIA GPU and libx264 otherwise, decoded on the phone with MediaCodec.

Status: works daily on one Kali Linux (XFCE/xfwm4, X11) laptop and one CMF Phone 1. Windows and macOS agents are planned. Wayland is not supported.

## How it works

```
Android app (Kotlin, Compose)          Linux agent (Rust)
  UI, MediaCodec, touch, keyboard        X11: EWMH window list, XComposite capture,
        │  uniffi                         XDamage, XTest input
  zremote-mobile (Rust)  ── QUIC ──▶     ffmpeg H.264 encoder
                         over Tailscale
```

Networking and the protocol live in Rust on both sides. The phone app links a Rust library (`crates/mobile`) through uniffi and only handles UI, decoding and input in Kotlin. Control messages travel on one bidirectional QUIC stream; each video stream gets its own unidirectional stream. More detail in [docs/architecture.md](docs/architecture.md).

| Crate | Role |
| --- | --- |
| `crates/proto` | Message types, postcard encoding, length-prefixed frames |
| `crates/core` | QUIC endpoints (quinn + rustls), self-signed identity, fingerprint pinning, pairing codes, trusted device list |
| `crates/agent` | The `zremote-agent` binary: window source, capture, encoder, server |
| `crates/mobile` | Library for the Android app, exposed to Kotlin with uniffi |
| `android/` | The Android app |

## Security model

- The agent creates a self-signed certificate on first run and keeps it in `~/.config/zremote`.
- Pairing is a QR code shown by `zremote-agent serve --pair`. It holds the agent's address, its certificate fingerprint and a one-time token. The phone pins that fingerprint; the agent records the phone's certificate fingerprint in `trusted_devices`. Later connections from unknown devices are closed.
- By default the agent listens only on the machine's Tailscale IPv4 address, so it is reachable from your tailnet and nowhere else. No ports are opened on the router and no relay server is involved.
- Anyone who can connect as a trusted device can see and control the windows you open, so treat a paired phone like a logged-in session.

## Requirements

Computer:
- Linux with an X11 session and an EWMH window manager (tested on xfwm4).
- `ffmpeg` in `PATH`, built with `h264_nvenc` or `libx264`.
- [Tailscale](https://tailscale.com), or another network you pass with `--bind`.
- Write access to `/dev/uinput` for scrolling (see below). Without it the agent scrolls with XTest wheel buttons, which kitty and some other apps ignore.
- Rust 1.85 or newer (edition 2024).

Phone:
- Android 8.0 (API 26) or newer, arm64.
- Google Play services, for the QR scanner.

## Download

Prebuilt files are on the [Releases](https://github.com/huseyininnc/zremote/releases) page:

- `zremote-<version>.apk`: the Android app (arm64, Android 8.0+). Install it with `adb install` or open it on the phone and allow installs from that source.
- `zremote-agent-<version>-linux-x86_64`: the agent. Copy it to `~/.local/bin/zremote-agent`, `chmod +x` it, and continue with the service and uinput steps below.

Each release lists SHA-256 checksums in `SHA256SUMS`.

## Build and run the agent

```sh
cargo build --release -p zremote-agent
install -Dm755 target/release/zremote-agent ~/.local/bin/zremote-agent

zremote-agent list            # print workspaces and windows once
zremote-agent serve --pair    # serve and show a QR code for a new phone
```

`serve` options: `--bind <ip>` (default: `tailscale ip -4`), `--port <n>` (default 47800), `--config-dir <dir>`.

To keep it running after login, a systemd user service:

```ini
# ~/.config/systemd/user/zremote-agent.service
[Unit]
Description=zremote agent

[Service]
Environment=DISPLAY=:0
Environment=XAUTHORITY=%h/.Xauthority
ExecStart=%h/.local/bin/zremote-agent serve
Restart=always
RestartSec=5
KillSignal=SIGINT

[Install]
WantedBy=default.target
```

```sh
systemctl --user daemon-reload
systemctl --user enable --now zremote-agent
```

Scrolling goes through a virtual wheel on `/dev/uinput`, because XTest wheel clicks never reach apps that read XInput2 scroll events (kitty, and Claude Code running in it). Let the `input` group use it and add yourself to that group:

```sh
echo 'KERNEL=="uinput", GROUP="input", MODE="0660", OPTIONS+="static_node=uinput"' \
  | sudo tee /etc/udev/rules.d/60-zremote-uinput.rules
echo uinput | sudo tee /etc/modules-load.d/uinput.conf
sudo udevadm control --reload && sudo udevadm trigger --name-match=uinput
sudo usermod -aG input "$USER"   # then log out and back in
```

The agent logs `scrolling through a uinput wheel` when it can use it.

To pair another phone, stop the service and run `zremote-agent serve --pair` in a terminal once.

## Build the Android app

You need the Android SDK with an NDK, JDK 17 or newer, the Rust target and `cargo-ndk`:

```sh
rustup target add aarch64-linux-android
cargo install cargo-ndk
sdkmanager "ndk;28.2.13676358"
```

Then:

```sh
cd android
./gradlew assembleDebug
adb install app/build/outputs/apk/debug/app-debug.apk
```

Gradle runs `scripts/build-android-lib.sh` before each build. It compiles `libzremote_mobile.so` for arm64 with `cargo ndk` and generates the Kotlin bindings with uniffi.

A signed release build reads its keystore from Gradle properties, normally in `~/.gradle/gradle.properties`:

```properties
ZREMOTE_STORE_FILE=/path/to/release.jks
ZREMOTE_STORE_PASSWORD=...
ZREMOTE_KEY_ALIAS=...
```

Without them `./gradlew assembleRelease` produces an unsigned APK.

## Development

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

`cargo run -p zremote-core --example probe` is a desktop test client that connects to an agent and prints what it receives. `zremote-agent watch` prints window events as they happen, and `zremote-agent capture <id>` encodes a window to an `.h264` file with timings.

## Known limitations

- X11 only. On Wayland there is no way for a normal client to list, move and capture other apps' windows.
- xfwm4 unmaps windows on hidden workspaces, which is why a window is moved to the visible workspace before capture. While you use it on the phone, it is also on the laptop screen.
- One window at a time per phone.
- No audio.
- The app is built for arm64 only.

## License

MIT, see [LICENSE](LICENSE).
