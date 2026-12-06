# KnobHub

<p align="center">
  <img src="docs/images/startup.png" width="200" alt="The KnobHub startup screen: the name inside a ring in each app's colour">
</p>

A desk dashboard for the **Waveshare ESP32-S3 Knob Touch LCD 1.8**: a round
touchscreen inside a clicky rotary dial. KnobHub turns it into a small hub for
your PC:

- **Music**: Spotify now playing with full-screen album art. Turn the dial for volume, and tap the heart to like a song.
- **PC Stats**: CPU and GPU load and temperatures, RAM, VRAM and network speed.
- **Mixer**: Windows volume for the whole PC or for each app.
- **Discord**: who's in your voice channel and who's talking. Mute, deafen and leave from the dial.
- **Notifications**: Discord messages pop up over any screen.
- **Settings**: brightness, auto-dim, screen-off timers and haptic strength.

Music connects straight to Spotify over Wi-Fi. Everything else comes from a
small agent on a Windows PC, over the same USB cable that powers the knob.

| Home | Music | PC Stats |
|:---:|:---:|:---:|
| <img src="docs/images/home.png" width="220" alt="Home: a carousel of apps with Discord selected"> | <img src="docs/images/music.png" width="220" alt="Music: a song playing over its album art"> | <img src="docs/images/pc-stats.png" width="220" alt="PC Stats: CPU and GPU load, RAM, VRAM and network speed"> |
| **Mixer** | **Discord** | **Settings** |
| <img src="docs/images/mixer.png" width="220" alt="Mixer: master volume at 70"> | <img src="docs/images/discord.png" width="220" alt="Discord: a voice channel with one member talking, one muted and one deafened"> | <img src="docs/images/settings.png" width="220" alt="Settings: brightness at 100%"> |

## Contents

- [Hardware](#hardware)
- [How it works](#how-it-works)
- [Using it](#using-it)
- [Setup](#setup)
  - [1. Flash the firmware](#1-flash-the-firmware)
  - [2. Build and run the PC agent](#2-build-and-run-the-pc-agent)
  - [3. Spotify (optional)](#3-spotify-optional)
  - [4. Discord (optional)](#4-discord-optional)
  - [5. Temperatures (optional)](#5-temperatures-optional)
- [Screenshots](#screenshots)
- [Troubleshooting](#troubleshooting)
- [Project layout](#project-layout)
- [Serial protocol](#serial-protocol)
- [Credits and license](#credits-and-license)

## Hardware

| | |
|---|---|
| Device | [Waveshare ESP32-S3-Knob-Touch-LCD-1.8](https://www.waveshare.com/esp32-s3-knob-touch-lcd-1.8.htm) |
| Chip | ESP32-S3, 16 MB flash, 8 MB octal PSRAM |
| Display | 1.8" round 360×360 LCD (SH8601, QSPI) |
| Touch | CST816 |
| Haptics | DRV2605 motor driver |
| Input | Rotary dial with detents |
| Cable | USB-C data cable to your PC |

Nothing else is needed: no soldering and no extra parts.

> **About the USB-C plug.** The board has two USB chips. With the plug one way
> round, Windows sees the ESP32-S3 itself (`USB VID 303A, PID 1001`, shown as a
> plain "USB Serial Device"). Flipped over, it sees a **CH340** serial adapter
> instead. KnobHub needs the ESP32-S3 port, for both flashing and the PC
> agent, so if you see a CH340 in Device Manager, flip the plug.

Pins used, in case you're adapting it to another board:

| Function | GPIO |
|---|---|
| LCD QSPI | CS 14, CLK 13, D0–D3 15–18, RST 21 |
| Backlight (PWM) | 47 |
| Dial | A 8, B 7 |
| I²C (touch at 0x15, DRV2605) | SDA 11, SCL 12 |

## How it works

```
                 Wi-Fi                          USB serial (JSON lines)
  Spotify Web API <────> Knob (ESP32-S3) <────────────────> knobhub-agent (Windows)
                                                             ├─ CPU/GPU/RAM/network (Windows APIs)
                                                             ├─ temperatures (LibreHardwareMonitor)
                                                             ├─ volume mixer (Windows Core Audio)
                                                             ├─ lock screen (WTS session events)
                                                             └─ Discord (local RPC pipe)
```

- **Firmware** (`firmware/KnobHub/`) is an Arduino sketch: `KnobHub.ino` plus
  one file per app in `src/screens/`. It draws each frame into a PSRAM framebuffer and pushes it to
  the panel over QSPI DMA.
- **The PC agent** (`pc_agent/`) is a small Rust program with no window. It
  finds the knob by its USB ID, sends it stats, mixer and Discord state, and
  takes volume, mute and Discord commands back. It reconnects by itself when
  the knob is unplugged or reflashed. Between messages it sleeps, so it takes
  about 3 MB of memory and a fraction of a percent of one CPU core.

Without the agent, Music and Settings still work, and the PC apps show
"Plug into your PC".

## Using it

**Everywhere**
- The **band across the top** of the screen is the home button. A line under
  the house icon marks where it ends.
- When the screen has dimmed or gone off, the first touch or dial turn only
  wakes it. It doesn't also press anything.
- Discord notifications pop up for 6 seconds. Tap to dismiss.

| App | Dial | Tap | Swipe |
|---|---|---|---|
| **Home** | Pick an app | Middle: open it. Sides: neighbouring app | |
| **Music** | Volume (ring shows briefly) | Middle: play/pause. Right: next. Left: restart song, or previous track near the start. Bottom band (heart): add to / remove from Liked Songs | Left: next. Right: same as tapping left |
| **PC Stats** | | | |
| **Mixer** | Volume of the shown app (ring shows briefly) | Middle: mute. Sides: switch app | Switch app |
| **Discord** | Choose **Mute**, **Leave call** or **Deafen** in the bottom bar | The bottom bar does what it shows. Leaving needs a second tap to confirm | Up/down scrolls the member list |
| **Settings** | Change the value (ring shows briefly) | Middle: flip on/off settings. Sides: next/previous setting | Next/previous setting |

**Settings** (saved on the knob)

| Setting | Options | Default |
|---|---|---|
| Brightness | 5–100% | 100% |
| Dim after | Never, 15 s – 10 min | 1 min |
| Dim to | 5–50% | 10% |
| Screen off after | Never, 1 min – 1 hr | 10 min |
| Off when PC locks | On / Off | On |
| Notifications wake | On / Off | On |
| Haptics | Off / Light / Strong | Strong |

"Off when PC locks" turns the screen off as soon as Windows locks (Win+L or a
timeout). It comes back on when you unlock or touch the knob.

## Setup

### 1. Flash the firmware

You can use the Arduino IDE (2.x) or `arduino-cli`.

**Board support**
- Install **esp32 by Espressif Systems**, version **3.3.x** (tested with 3.3.12).
- In the IDE: *Boards Manager*, search "esp32".
- With the CLI: `arduino-cli core install esp32:esp32`.

**Libraries** (Library Manager / `arduino-cli lib install "<name>"`)

| Library | Tested version |
|---|---|
| Adafruit GFX Library (and its dependency Adafruit BusIO) | 1.12.5 |
| ArduinoJson | 7.4.3 |
| JPEGDEC | 1.8.4 |
| SensorLib (by Lewis He) | 0.4.0 |

The display, dial and touch drivers are already included in the sketch.

**Get the code.** Clone or download the repo. The sketch is
`firmware/KnobHub/KnobHub.ino`; open that file in the Arduino IDE.

**Board settings**

| IDE menu | Value | CLI option |
|---|---|---|
| Board | ESP32S3 Dev Module | `esp32:esp32:esp32s3` |
| USB CDC On Boot | Enabled | `CDCOnBoot=cdc` |
| Flash Size | 16MB (128Mb) | `FlashSize=16M` |
| PSRAM | OPI PSRAM | `PSRAM=opi` |
| Partition Scheme | 16M Flash (3MB APP/9.9MB FATFS) | `PartitionScheme=app3M_fat9M_16MB` |

**Build and upload** to the ESP32-S3 port (see the USB note above):

```
arduino-cli compile --fqbn esp32:esp32:esp32s3:CDCOnBoot=cdc,FlashSize=16M,PSRAM=opi,PartitionScheme=app3M_fat9M_16MB firmware/KnobHub
arduino-cli upload -p COM3 --fqbn esp32:esp32:esp32s3:CDCOnBoot=cdc,FlashSize=16M,PSRAM=opi,PartitionScheme=app3M_fat9M_16MB firmware/KnobHub
```

Replace `COM3` with your port. The firmware builds without any credentials;
Music will just say "Setup needed" until you do step 3.

> If the PC agent is running, **stop it before uploading**. It holds the COM
> port open.

### 2. Build and run the PC agent

The agent is Windows-only, because it uses Windows audio, lock-screen and
graphics APIs. It's written in Rust, so building it takes the Rust toolchain:
install it from [rustup.rs](https://rustup.rs). The installer also offers to
set up Microsoft's C++ build tools, which Rust needs on Windows.

```
cd pc_agent
cargo build --release
target\release\knobhub-agent.exe
```

The build puts two programs in `pc_agent\target\release\`:

| Program | What it is |
|---|---|
| `knobhub-agent.exe` | The agent. It runs in the background, with no window. |
| `knobhub.exe` | A command-line tool, for [screenshots](#screenshots) and the [Spotify login](#3-spotify-optional). |

The agent logs to `pc_agent.log`. Look for `connected to knob on COMx` there.
Only one copy runs at a time: a second one notes that in the log and stops.

**Where it keeps its files.** The log, `discord.json`, the Discord token and
`screenshots\` are all in the `pc_agent` folder. If you copy the two programs
somewhere else, they use the folder they're in.

**Start it with Windows.** Press Win+R, run `shell:startup`, and create a
shortcut in that folder to
`C:\path\to\KnobHub\pc_agent\target\release\knobhub-agent.exe`.

**Stop it**, for example before flashing, or before building it again
(Windows can't replace a program that's running). Either end
`knobhub-agent.exe` in Task Manager, or run this in PowerShell:

```powershell
Stop-Process -Name knobhub-agent
```

**See what it sends.** Start the agent with the environment variable
`KNOBHUB_DEBUG` set to anything, and the log also gets every message to and
from the knob.

### 3. Spotify (optional)

You need **Spotify Premium**. Playback control needs it, and since February
2026 Spotify also requires a developer app's owner to have Premium. A
development-mode app is limited to 5 users, which is plenty for your own knob.

1. Go to the [Spotify developer dashboard](https://developer.spotify.com/dashboard)
   and **create an app**:
   - Redirect URI: exactly `http://127.0.0.1:8888/callback`
   - APIs used: **Web API**
2. In `firmware/KnobHub/`, copy `secrets.example.h` to `secrets.h` and fill in:
   - your **Wi-Fi** name and password (2.4 GHz only, as the ESP32 can't use 5 GHz)
   - the app's **Client ID** and **Client Secret**
3. Run the one-time login, from the `pc_agent` folder (build it first, as in
   step 2). A browser opens; log in and approve.

   ```
   target\release\knobhub spotify-login
   ```

   This writes `SPOTIFY_REFRESH_TOKEN` into `secrets.h`. If you moved the
   programs out of the repo, say where the file is:
   `knobhub spotify-login C:\path\to\secrets.h`.
4. Build and upload the firmware again.

Start playing something on any Spotify device and it shows up on the knob.
The heart turns green when the song is in your Liked Songs. Spotify often plays
a song under a different ID from the one you liked, and then says it isn't
liked. So the knob keeps its own copy of the list, in its flash, and matches
songs by their recording code (ISRC). The first start copies the list, which
takes a minute or two for a few thousand songs. Likes you make in the Spotify
app show up within about 5 minutes.
When Spotify issues a new refresh token, the knob saves it in flash, so you
only need to log in once.

`secrets.h` is in `.gitignore`. Don't commit it.

### 4. Discord (optional)

The Discord app and the notification pop-ups talk to the **Discord desktop
app** on the same PC, through its local RPC interface. Discord only lets an
application's owner (and its listed testers) use RPC. So everyone makes their
own Discord application; it takes a minute:

1. Go to the [Discord developer portal](https://discord.com/developers/applications)
   and click **New Application**. Name it anything, for example "KnobHub".
2. Under **OAuth2**:
   - Copy the **Client ID**.
   - Click **Reset Secret** and copy the **Client Secret**.
   - Add the redirect `http://127.0.0.1`. Discord requires one to be
     registered, though nothing is served there.
3. In `pc_agent/`, copy `discord.example.json` to `discord.json` and paste in both values.
4. Start (or restart) the agent with Discord running. Discord shows an
   **authorize** pop-up; accept it.

The agent saves the resulting token in `pc_agent/discord_token.json`, which is
gitignored, and refreshes it automatically. If a future version needs more
permissions, the agent asks you to approve again.

Permissions requested: `rpc`, `rpc.voice.read`, `rpc.voice.write` (for mute,
deafen and leave) and `rpc.notifications.read`.

### 5. Temperatures (optional)

CPU and GPU temperatures come from
[LibreHardwareMonitor](https://github.com/LibreHardwareMonitor/LibreHardwareMonitor):

1. Run LibreHardwareMonitor as administrator.
2. Turn on **Options → Remote Web Server → Run**, on the default port **8085**.

Without it, PC Stats shows load and memory but no temperatures.

## Screenshots

With the agent running and the knob plugged in, from the `pc_agent` folder:

```
target\release\knobhub screenshot          saved as screenshots\knob-<date>-<time>.png
target\release\knobhub screenshot music    saved as screenshots\music.png
```

The command prints where it saved the picture.

The knob sends its actual frame over USB, so screenshots come out sharp,
with no camera glare. They're round PNGs, transparent outside the screen, and
they ignore the current brightness. `screenshots/` is gitignored.

The pictures at the top of this page were taken this way. They're kept in
`docs/images/`.

## Troubleshooting

| Problem | Fix |
|---|---|
| Upload fails or the port is busy | Stop the PC agent first. Make sure you're on the ESP32-S3 port, not the CH340: flip the USB-C plug. |
| PC apps say "Plug into your PC" | Check the agent is running (`knobhub-agent.exe` in Task Manager) and `pc_agent.log` shows `connected to knob`. Only one program can hold the port at a time, so close any serial monitor. |
| `cargo build` fails with "Access is denied" | The agent is still running, so Windows won't replace it. Stop it first. |
| Screen is black after flashing | Turn the dial or touch it, as it may just be asleep. Check *Settings → Brightness*. |
| Music: "Setup needed" | `secrets.h` is missing or incomplete, or you didn't re-flash after `knobhub spotify-login`. |
| Music: "Spotify login failed" | Run `knobhub spotify-login` again and re-flash. |
| Music: "Nothing playing" | Start playback on any Spotify device. Ads and private sessions also show this. |
| Music: no heart | Your login predates the Liked Songs permission. Run `knobhub spotify-login` again and re-flash. Local files can't be liked, so they never show it. Spotify also limits how often the knob may ask it things; over that limit, a song can show no heart until Spotify allows it again. |
| Music: empty heart on a liked song | The knob is still copying your Liked Songs (the first minute or two after its first start), or you liked the song in the last 5 minutes. |
| Discord: "Not set up" | Fill in `discord.json`. |
| Discord: "Check Discord" | Accept the authorize pop-up in the Discord app. |
| Discord: "Access denied" | You declined the pop-up. Restart the agent to be asked again. |
| Discord: no mute/deafen effect | Check `pc_agent.log` for `SET_VOICE_SETTINGS failed`. Delete `discord_token.json` and restart the agent to re-authorize. |
| Dial turns the wrong way | Set `SWAP_KNOB_DIRECTION` to `1` in `firmware/KnobHub/KnobHub.ino`. |
| No temperatures | Start LibreHardwareMonitor with its web server on port 8085 (step 5). |

## Project layout

```
firmware/KnobHub/          Arduino sketch
  KnobHub.ino              main loop: dial, touch, haptics, app switching, auto-dim, redraws
  secrets.example.h        template for secrets.h (Wi-Fi and Spotify)
  src/drivers/             display + backlight, SH8601 panel, dial (from Espressif / Waveshare)
  src/ui/                  framebuffer, drawing helpers, text fitting
  src/screens/             one file per app: home, music, pc, mixer, voice, notification, settings
  src/services/            Spotify client and its copy of Liked Songs, serial link to the PC, saved settings
pc_agent/                  Windows companion, in Rust
  Cargo.toml               the two programs and what they're built from
  discord.example.json     template for discord.json
  src/main.rs              knobhub-agent.exe: the background agent
  src/bin/knobhub.rs       knobhub.exe: the command-line tool
  src/agent.rs             the agent's main loop: what goes to the knob, and when
  src/link.rs              serial link to the knob
  src/stats.rs, gpu.rs     CPU, RAM, network and GPU readings
  src/temps.rs             temperatures from LibreHardwareMonitor
  src/mixer.rs             volume mixer
  src/lock.rs              lock screen
  src/discord.rs           minimal Discord local-RPC client
  src/avatars.rs           Discord members' pictures, shrunk for the knob
  src/shots.rs             saves a PNG of the knob's screen
  src/cli.rs               the tool's commands: screenshot and spotify-login
  src/http.rs, ovl.rs,     helpers: HTTPS, waiting on the serial port and Discord
      log.rs, paths.rs     without polling, the log file, where files are kept
docs/images/               the screenshots shown in this README
```

`cargo test`, in `pc_agent`, runs the agent's tests. They read this PC's own
stats and mixer, and stand in for the knob, Discord and LibreHardwareMonitor.

Arduino only compiles subfolders inside a sketch's `src/` folder. That's why
the firmware code lives there.

## Serial protocol

The link runs at 115200 baud over the ESP32-S3's USB-CDC port. Each message is
one JSON object per line.

**PC to knob.** Each message's `t` field gives its type:

| `t` | Sent | Fields |
|---|---|---|
| `stats` | every second | `host`, `cpu`, `gpu` (%), `ram`/`vram` (`[used, total]` GB), `down`/`up` (bytes/s), `ct`/`gt` (°C or null), `lk` (1 = locked) |
| `mixer` | on change, and every 3 s | `s`: `[{id, n, v, m}]` (id, name, volume 0–100, muted) |
| `voice` | on change, and every 3 s | `st` (status), `ch`, `g` (channel, server), `sm`/`sd` (your mute/deafen), `u`: `[{id, n, s, m, d}]` |
| `avatar` | once per member | `id`, `px` (base64 32×32 RGB565) |
| `notify` | as they arrive | `title`, `body` |
| `shot` | on request | none: asks for a screenshot |

**Knob to PC.** Each command's `cmd` field gives its type:

| `cmd` | Fields |
|---|---|
| `vol` | `id`, `v` (0–100) |
| `mute` | `id`, `m` (0/1) |
| `leave` | (none) |
| `dmute` | `m` (0/1): your Discord mute |
| `ddeaf` | `d` (0/1): your Discord deafen |
| `shot` | `w`, `h`, `i`, `n`, `px`: screenshot chunk `i` of `n`, base64 little-endian RGB565 rows |

## Credits and license

In `firmware/KnobHub/src/drivers/`:

- `esp_lcd_sh8601.*` and `bidi_switch_knob.*` are Espressif components
  (Apache-2.0, see their headers). The dial driver has changes from Waveshare's
  demo code for this board.
- `lcd_init_cmds.h` is the panel init sequence from Waveshare's demo code.
- Everything else is under the [MIT License](LICENSE).

This project isn't affiliated with Spotify, Discord or Waveshare.
