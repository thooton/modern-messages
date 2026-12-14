# Modern Messages (mm-server)

## Rules for agents

- **Never modify `README.md`.** It must be human-written: don't create, edit, reformat or rewrite
  it, for any reason. Put documentation in this file instead.
- **Commit and push straight to `master`.** Do not create feature branches or pull requests.

## About

Modern Messages: an iMessage and RCS bridge for flip phones (formerly `imsg-server`). The
repository is `modern-messages`; the server program it builds is `mm-server`.

The server talks to Apple through
[rustpush](https://github.com/OpenBubbles/rustpush), hosts its own registration relay on
the same TLS port, and keeps a small, low-power TLS push connection open to each paired phone. The
phone side ships in
[Messages Improved](https://github.com/thooton/wave_packages/tree/master/mods/messages) for the
Sonim XP3800.

Your phone number is registered with iMessage automatically: after pairing, the server asks the
phone to text Apple's registration gateway, the phone passes Apple's reply back, and the server
finishes the registration. Messages to iPhone users then go as iMessage; everyone else still gets
SMS.

What crosses the bridge:

- **Text**, 1:1 and group, with mentions, inline replies (shown with a short quote of the
  original) and subjects. Formatting and effects arrive as plain text.
- **Photos, videos, voice messages, audio and contacts**, both ways. The server downloads each
  attachment from Apple and gives the phone a screen-size preview it can show: JPEG or PNG at
  most 640 px (HEIC decoded), 240p H.264 video, AAC audio. "Save attachment" on the phone fetches
  the full-size file (HEIC becomes a full-resolution JPEG, HEVC video becomes H.264). What the
  phone sends (JPEG, 3GP, AMR) is converted to what iPhones show inline; a voice recording sent on
  its own arrives as an iPhone audio message (`Audio Message.caf`, Opus), so like any audio message
  it may expire on the iPhone unless kept. Other files (PDFs, zips, ...) arrive as
  `[File: name, size]` with no preview, and the phone downloads the original on demand.
- **Tapbacks**, shown as badges on the message, both ways (the phone sends the six standard ones).
- **Edits** (`... (edited)`, earlier versions kept), **unsends** (the message stays, marked
  `Unsent`), and group **renames, member changes and photo changes** as notices in the conversation.
- **Editing and unsending your own messages** from the phone, within Apple's limits (edit within
  15 minutes, up to 5 times; unsend within 2 minutes). Needs Messages Improved 1.8.0 or later.
- iMessage apps, Apple Cash, Check In and similar show a readable label such as `[Apple Cash]`.

## What you need

- A Linux server reachable from the internet on port 443, with a domain name pointing at it.
- A TLS certificate for that domain from a public CA (for example Let's Encrypt). Both the flip
  phone and the iPhone check it against their built-in trusted CAs.
- A jailbroken iPhone running [OpenBubbles/relayserver](https://github.com/OpenBubbles/relayserver),
  which supplies iOS validation data to this server's built-in relay.
- The flip phone, with the SIM for the number you want to use.
- `ffmpeg` and `heif-dec` on the server for photos and videos:
  `sudo apt install ffmpeg libheif-examples`. Without ffmpeg attachments arrive as placeholders;
  without `heif-dec`, ffmpeg older than 8.1 (Debian 13 has 7.1) shows only one 512 px tile of
  each iPhone photo.

## Install

Prebuilt Linux x86_64 binaries are published on the
[GitHub Releases](https://github.com/thooton/modern-messages/releases/latest) page:

```sh
curl -fsSLO https://github.com/thooton/modern-messages/releases/latest/download/mm-server-linux-x86_64.tar.gz
tar -xzf mm-server-linux-x86_64.tar.gz
sudo install -m 755 mm-server /usr/local/bin/mm-server
```

## Architecture: Reusable Core + Optional Bridge Server

This repository is a 3-crate Cargo workspace so the bridge server is completely optional:

| Crate | Purpose |
| --- | --- |
| `crates/mm-core` | Reusable Apple iMessage + Google RCS (Tachygram) protocol engine, router, media store, and keepalive/power policy — no server socket or pairing code. Compiles for both Linux/Windows servers and ARMv7 Android. |
| `crates/mm-server` | Optional always-on bridge server binary: port 443 TLS push listener, multi-client `Hub`, built-in iPhone registration relay, pairing, and optional `/rcs-bootstrap/` APK mirroring. |
| `crates/mm-android` | Thin JNI `cdylib` (`libmm_core.so`) wrapping `mm-core` directly inside `BMms` on the Sonim XP3800 (`armv7-linux-androideabi`, API 27). |

In **Messages > Settings > Modern messaging**, iMessage and RCS each independently select **Off**, **Direct (on phone)**, or **Via bridge server**, so you can run all-direct, all-server, or hybrid (for example, iMessage via bridge server + RCS directly on the phone).

### On-device keepalive & battery preservation (`mm-core`)

- **Apple APNs (`patches/rustpush-z-keepalive.patch`):** sends `SetState` (`0x14`) active/background hints and adaptively probes longer keepalive intervals (`300s -> 600s -> 900s -> 1200s -> 1500s`, up to 25 min) woken via Android `AlarmManager`.
- **Google Tachyon RCS (`RcsPowerMode::PowerAware`):** Google's `ReceiveMessagesRequest` carries no keepalive negotiation field and sends ~10s server `Pong` frames. In Direct mode, `mm-core` keeps `ReceiveMessages` open while the screen is on (and for 60s after sending) for instant delivery, then cleanly closes the stream when the screen turns off and uses `AlarmManager`-driven unary `PullMessages` wakeups (configurable 1–10 min, default 2 min) so the phone stays in deep sleep.

## Build

```sh
git clone https://github.com/thooton/modern-messages
cd modern-messages
scripts/setup.sh            # fetches and patches rustpush
cargo build --release       # builds mm-core + mm-server (needs Rust, protoc and a C toolchain)
sudo cp target/release/mm-server /usr/local/bin/
```

To cross-compile the on-device Android JNI library (`libmm_core.so`) for the Sonim XP3800 (ARMv7, API 27):

```sh
ANDROID_NDK_ROOT=/path/to/android-ndk bash scripts/build-android.sh \
    ../wave_packages/mods/messages/build/native/arm/libmm_core.so
```

rustpush is a git submodule; this repository does not include its code. `scripts/setup.sh` applies
`patches/rustpush-*.patch` (loading FairPlay certificates at runtime, configurable APNs keepalive and
`SetState` control, fixing packed APS key-table encoding and attachment retry timeouts, and
minimizing Apple IDS `id-query` lookups by preserving still-valid cached keys on empty responses and
backing off negative lookups). Passive target checks use `validate_targets` without
`x-required-for-message`, skip non-queryable numbers and known-mixed groups, and pause
automatically if Apple returns zero keys for an active incoming sender.

## Set up

```sh
sudo certbot certonly --standalone -d mm.example.com
sudo mkdir -p /var/lib/mm-server && cd /var/lib/mm-server
sudo mm-server init --domain mm.example.com
```

`init` writes `config.toml` (using the Let's Encrypt certificate paths for `--domain` unless you
pass `--cert` and `--key`), initializes the built-in relay credentials, and prints the WebSocket
provider URL for `OpenBubbles/relayserver`:

```text
wss://mm.example.com/api/v1/provider?t=<token>
```

On the jailbroken iPhone (SSH into the phone as `root` or `mobile`), write `/var/mobile/config.json`
with that URL and restart the `relayserver` LaunchDaemon (`KeepAlive` restarts it automatically
when killed):

```sh
printf '{"url":"wss://mm.example.com/api/v1/provider?t=<token>","state":null}\n' > /var/mobile/config.json
killall relayserver
```

(Or reload it explicitly with `launchctl unload /Library/LaunchDaemons/dev.copper.relayserver.plist
&& launchctl load /Library/LaunchDaemons/dev.copper.relayserver.plist`.)

You can print the URL again at any time with `sudo mm-server relay-url`. When `relayserver`
connects for the first time (or migrates from Beeper's relay), the built-in relay issues it a fresh
code and secret automatically, `relayserver` saves them into `/var/mobile/config.json`, and
`mm-server` locks to that single provider.

To activate a new device with Apple, `mm-server` needs FairPlay certificates in
`<apple_dir>/fairplay/` (by default `/var/lib/mm-server/apple/fairplay/`). Put each certificate
chain in `<name>.crt` (leaf first, then intermediates, ending at Apple Root CA; PEM or DER) with
its private key beside it as `<name>.key` (PEM or DER), then restart. With several pairs, each
activation picks one at random. They are loaded at startup, checked (key matches leaf, chain in
order), and only used for activation: an install that is already activated runs without them.

Next, pair the flip phone:

```sh
sudo mm-server pair
```

`pair` prints a pairing code and starts the server. Both `init` and `pair` use `config.toml` in the
current folder; pass `-c /path/to/config.toml` to use another.

On the phone, open **Messages > Settings > Advanced settings > Modern messaging**, enter
the server name and the code, and choose **Pair**. The phone then registers your number by itself;
it shows **iMessage is ready** when done.

A code works once, expires after 15 minutes, and stops working after 5 wrong tries. Run
`sudo mm-server pair` in `/var/lib/mm-server` again to pair another phone; if the server is
already running (for example as the service below), it picks up the new code.

## Automatic renewal and recovery

Apple's phone-number authentication certificate has a finite lifetime and can also be invalidated
early (IDS error 6005). `mm-server` handles both automatically:

- **Proactive renewal:** by default, 7 days before the phone auth certificate expires (`[renewal]
  lead_days = 7` in `config.toml`), the server asks the connected flip phone to perform the SMS
  registration handshake while the existing login still works, then swaps in the renewed credentials
  without an outage. If the phone is offline, renewal waits until it connects (or retries daily if an
  attempt times out).
- **Automatic recovery:** if Apple returns IDS error 6005, the server immediately schedules SMS
  re-authentication and rebuilds the iMessage session once the phone completes it.
- **Keep the iPhone provider online:** Apple IDS re-registration requests validation data from the
  built-in relay. If the iPhone provider is offline, `mm-server` retries automatically and
  triggers an immediate re-registration as soon as the iPhone reconnects.

Apple currently issues the phone auth certificate for 10 years, so in practice the SMS renewal runs
after a 6005, while the IDS registration is renewed through the relay every few weeks. The phone's
Renewal line (REG_INFO `renew_at_ms`) shows whichever of the two comes first, and "Relay offline"
when the iPhone provider is not connected (the next re-registration then needs it back).

**SMS cost notice:** each phone-number registration and renewal sends an outgoing SMS from the flip
phone to Apple's carrier registration gateway (often an international number, depending on your
carrier). Some mobile plans charge per international SMS.

## Run as a service

Once the phone shows **iMessage is ready**, stop `pair` with Ctrl-C and install the service:

```ini
# /etc/systemd/system/mm-server.service
[Unit]
Description=mm-server
After=network-online.target
Wants=network-online.target

[Service]
WorkingDirectory=/var/lib/mm-server
ExecStart=/usr/local/bin/mm-server run
Restart=always

[Install]
WantedBy=multi-user.target
```

```sh
sudo systemctl enable --now mm-server
```

### Upgrading from imsg-server

Only the names changed: the binary, the service and the documented state folder are now
`mm-server`, and the config file, state and Apple registration carry over as they are. Either
keep the old folder (`WorkingDirectory=/var/lib/imsg-server`) or move it:

```sh
sudo systemctl disable --now imsg-server
sudo mv /var/lib/imsg-server /var/lib/mm-server
sudo rm /usr/local/bin/imsg-server /etc/systemd/system/imsg-server.service
```

Paths written into `config.toml` (`rcs_dir`, `apple_dir`, ...) still point at the old folder
after a move; update them too. Paired phones keep working.

## Google RCS (Tachygram)

`mm-server` also includes a built-in Google RCS provider backend that shares the same TLS push
connection and binary protocol with Messages Improved. You can run Apple-only, RCS-only,
or both Apple iMessage and Google RCS simultaneously (Messages Improved prefers iMessage when a
recipient supports both, falls back to RCS for RCS-capable numbers, and uses carrier SMS/MMS
otherwise).

Supported RCS features:

- **1:1 and group chats** (Tachygram `Messaging` + `Group` RPCs, member changes and renames).
- **Rich media** via Copper HTTP File Transfer (photos, videos, audio, files, and automatic
  EXIF-free thumbnails when `ffmpeg` is installed), using the same `MediaStore` preview/full-size
  pipeline as iMessage.
- **Reactions / tapbacks** (standard tapbacks and custom emoji, add and remove), **inline replies**,
  **message edits**, **unsends / revokes** (`RevokeMessagesById`), and **RFC 3862 `message/cpim`**
  unwrapping for iOS 18+ and carrier RCS interop.
- **Scytale (Signal Protocol v3) E2EE** (`X3DH` + `Double Ratchet` + `MediaDecryptor`) when the
  device's Scytale identity and prekeys are imported from `bugle_db`.
- **Clean-device one-time setup + pure-HTTPS renewal**: Messages Improved bundles the OS-side
  `GmsCompatShim` directly in its Magisk module and downloads the 3 temporary Google bootstrap APKs
  (~294 MB total) on demand from the public `rcs-bootstrap` GitHub release by default (or from a
  paired `mm-server`, an optional HTTPS mirror, or locally staged files). After first-time
  registration completes, Messages Improved uninstalls all temporary Google apps, deletes the
  downloaded APKs, and refreshes its rotating ACS/Tachygram tokens purely over HTTPS without Google
  Play Services installed.

`mm-server init` enables `[rcs]` automatically (`enabled = true`). You can adjust RCS settings in
`config.toml`:

```toml
[apple]
enabled = true                 # set to false for RCS-only mode

[rcs]
enabled = true
# rcs_dir = "/var/lib/mm-server/rcs"
# bootstrap_dir = "/var/lib/mm-server/rcs/bootstrap"
strip_media_metadata = true    # strip EXIF/GPS/XMP/IPTC/COM/video/audio metadata before upload
sanitize_filenames = true      # replace local filenames with generic ones (photo.jpg, video.mp4)
send_delivery_receipts = true  # IMDN delivered only; read/displayed receipts are never sent
```

### Clean-device RCS setup (recommended)

Google's proprietary APKs are not kept in the git tree. Instead, the three verified Google-signed
ARM32 (`armeabi-v7a`) builds are published as assets on the
[`rcs-bootstrap` GitHub release](https://github.com/thooton/modern-messages/releases/tag/rcs-bootstrap)
(`https://github.com/thooton/modern-messages/releases/download/rcs-bootstrap`), and Messages Improved
downloads them from there by default — **no bridge server or server-side staging is required**.

| Filename | Package | Verified XP3800 build | Size | Pinned SHA-256 |
| --- | --- | --- | --- | --- |
| `gsf.apk` | `com.google.android.gsf` | `8.0.0` (API 26/27) | 3.6 MB | `20a2ce3c44305a20c6d6c2d6805152083a15b15c5b1defc81dd64d4167806e69` |
| `gms.apk` | `com.google.android.gms` | `26.49.31 (040400)` | 165.2 MB | `85a10559364093015b65fd7664c09bfed3a1295c3f76050356dc6c0e927d4f4c` |
| `bugle_bootstrap.apk` | `com.google.android.apps.messaging` | `messages.android_20230529_03_RC01` | 125.6 MB | `a3a63f77f74f4674da77ac279151452ee30ba43e1de767457047373879ea7b9d` |

Requirements and caveats:

- **Root / Magisk:** one-time RCS bootstrap requires root (Magisk) and Messages Improved installed
  as a Magisk module (which supplies the OS-side `GmsCompatShim` in `services.jar`).
- **Download size (~294 MB):** the three APKs total ~294 MB; use Wi-Fi and ensure sufficient free
  storage in `/data` for temporary download and installation.
- **Verification SMS and rate limits:** Google's phone-number verification sends/receives carrier
  verification SMS during setup. Avoid running setup repeatedly in a short window, as Google and
  carriers rate-limit verification SMS attempts.

On the flip phone (works both standalone in **Direct (on phone)** mode with no server and when
paired with `mm-server`), open **Messages > Settings > Advanced settings > Modern messaging > Set up
RCS** and follow the privacy notice wizard. Messages Improved locates the APKs in this order, always
verifying downloaded files against the pinned SHA-256 hashes above before installing:

1. Locally pre-staged files on the phone (`/data/adb/rcs_bootstrap/`,
   `/data/adb/modules/messages_improved/rcs_bootstrap/`, or `/data/local/tmp/`).
2. A paired `mm-server` (`GET /rcs-bootstrap/<name>` over authenticated TLS), if staged there.
3. An optional custom HTTPS base URL set in **Modern messaging > RCS bootstrap URL**.
4. The public `rcs-bootstrap` GitHub release (default).

Setup runs headlessly in the background, verifies pure-HTTPS token renewal, removes the temporary
Google apps and cached APKs, and (when using a bridge server) pushes scrubbed Tachygram credentials
to `mm-server`.

#### Optional: staging bootstrap APKs on `mm-server`

Server-side staging is only needed if you run an offline/LAN server or want paired phones to fetch
the APKs from your server instead of GitHub:

```sh
# Download all 3 APKs from the public rcs-bootstrap release (default, no --base-url needed):
sudo mm-server -c /var/lib/mm-server/config.toml rcs-bootstrap fetch
# Or fetch from your own HTTPS mirror:
sudo mm-server -c /var/lib/mm-server/config.toml rcs-bootstrap fetch --base-url https://mirror.example.com/rcs-apks
# Or import local APK files:
sudo mm-server -c /var/lib/mm-server/config.toml rcs-bootstrap import --dir /path/to/apks
# Verify staged files:
sudo mm-server -c /var/lib/mm-server/config.toml rcs-bootstrap status
```

### Manual XML credential import (optional)

If you already provisioned RCS externally and want to import credentials (and optional Scytale E2EE
keys) directly:

```sh
python3 scripts/export_bugle_e2ee.py --bugle-db /path/to/bugle_db --out /tmp/e2ee.json
sudo mm-server -c /var/lib/mm-server/config.toml rcs-import \
    --xml /path/to/provisioning_engine_state_cache.xml \
    --e2ee-json /tmp/e2ee.json
rm -f /tmp/e2ee.json
```

### RCS Privacy Protections

When communicating with Google's Tachygram and Copper HTTP FT endpoints, `mm-server` sends only
what is strictly necessary for message delivery:

- **Metadata stripping (default on):** outgoing JPEG and PNG images have all `APP1..APP15`
  (EXIF, GPS coordinates, camera serials, XMP, IPTC, ICC, embedded thumbnails) and `COM` comments
  stripped losslessly in pure Rust; video and audio pipelines pass `-map_metadata -1` to `ffmpeg`.
- **Filename sanitization (default on):** local filenames (which often contain capture timestamps
  or device models) are replaced with generic extension-matched names (`photo.jpg`, `video.mp4`,
  `audio.m4a`, `document.pdf`) before upload.
- **Zero read receipts or typing indicators:** `mm-server` never sends IMDN `displayed` (read)
  receipts or `im-iscomposing` typing indicators. Delivery receipts (`delivered`) can also be
  disabled with `send_delivery_receipts = false`.
- **Host-scoped credentials:** Google Tachyon `Authorization: Bearer` tokens and gRPC headers are
  strictly restricted to `*.googleapis.com` HTTPS hosts and are never sent to third-party or
  carrier file-transfer servers.
- **Scrubbed phone credential sync:** Messages Improved strips IMSI, IMEI, ICCID, SIP digest
  secrets, and carrier IMS fields before pushing only the 6 minimal Tachygram/Copper fields over
  TLS.
- **Zero telemetry or contact-book scraping:** no Clearcut analytics, Phenotype flags, SafeUrl
  link checks, spam reporting, or unsolicited bulk contact lookups are ever performed; only the
  recipient of an opened thread is checked on demand.
- **Bootstrap SMS privacy filter (`TelephonyProvider`):** during the brief one-time RCS setup window,
  Messages Improved filters `READ_SMS` queries from temporary Google packages so they can never read
  existing user SMS or MMS history — only the new incoming verification SMS arriving inside the active
  setup window.
- **Log redaction:** phone numbers are redacted to their last 4 digits (`***0199`) and tokens,
  keys, and message contents are never logged.

## Files

Everything the server keeps lives next to `config.toml`. Keep these private and back them up:

| Path | Contents |
| --- | --- |
| `config.toml` | Settings, renewal lead time, and the hashed tokens of paired phones |
| `apple/` | Apple device identity, registration, and built-in relay secret/provider state |
| `rcs/` | Google RCS credentials (`credentials.json`), Scytale E2EE state (`e2ee_state.json`), group cache (`groups.json`), and staged bootstrap APKs (`bootstrap/`) |
| `state/` | Per-phone message queues, pending pairing code, and `apple_status.json` |
| `state/media/` | Attachments (originals, previews and full-size copies), kept 30 days |

After a photo or other attachment uploads, the bridge gives its iMessage send up to 90 seconds
for initial delivery progress. That lets it retry an unconfirmed Apple push with the same message
ID; it does not upload the file again or send it as carrier MMS. Text keeps its shorter deadline.

Attachment handling can be tuned in `config.toml`:

```toml
[media]
retention_days = 30          # how long "Save attachment" can still fetch the full-size file
# ffmpeg = "/usr/bin/ffmpeg" # ffprobe is looked up next to it
```

Messages wait in `state/` for a phone that's offline, up to 5000 per phone (or 64 MB); beyond that
the oldest are dropped. A paired phone that hasn't connected for 90 days is taken to be gone (for
example one that was paired again and got a new id) and gets nothing queued; the log says which,
and you can remove its `[[clients]]` entry from `config.toml`.

Losing `state/` (a new server, a restore from an old backup) doesn't confuse the phone: each side's
message numbering carries a random epoch, so when either side's state is new the other starts
over instead of dropping its messages as already seen. Messages that were still queued in the lost
state are gone, nothing else.

The server and the phone must run the same protocol version: protocol 2 (this release) needs
Messages Improved 1.5.0 or later, and Messages Improved 1.6.2 or later needs this release (its
HELLO carries the epochs; older protocol 2 servers refuse it). Update the server first, then the
phone; messages still queued for a protocol 1 phone are not readable by the new one.

## Testing without Apple

`mm-server run --no-apple` (or `pair --no-apple`) skips Apple. It still runs the built-in relay
(so you can test `relayserver` connectivity), simulates phone-number setup (any `REG-RESP` is accepted;
the number is kept in `state_dir/echo_handle`, so a set-up phone stays set up across restarts),
and echoes every sent message back, attachments included. A message starting with a command makes
the other side act instead:

| Send | The other side |
| --- | --- |
| `/react 0`…`/react 5`, `/react 🔥` | reacts to it (love, like, dislike, laugh, emphasize, question, or an emoji) |
| `/reply text` | answers with an inline reply to it |
| `/edit text`, `/unsend` | edits or unsends its last echoed message |
| `/photo`, `/video`, `/voice`, `/sticker` | sends a 12 MP photo, a 1080p MOV, a CAF voice message or a PNG sticker (needs ffmpeg) |
| `/file` | sends a 150 KB PDF (a file with no preview, downloaded on demand) |
| `/photos` | sends one message with four attachments (photo, sticker, photo, video) |

Edits and unsends of your own messages are accepted (nothing is sent back); an edit to `/fail` is
refused, to try the phone's error message.
| `/group text` | starts a group with you and a third person; the next group commands act on it |
| `/gsay text` | says something in that group |
| `/rename name`, `/icon` | renames the group, changes its photo |
| `/add handle`, `/remove handle` | adds or removes a group member (`tel:+1…` or `mailto:…`) |

Messages Improved's `tools/testing/imessage_interop_test.py` drives this mode end to end.

## License

AGPL-3.0-only. rustpush, fetched as a submodule, has its own license.
