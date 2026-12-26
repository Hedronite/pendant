<p align="center">
  <img src="docs/brand/lockup.jpg" alt="Pendant by Hedronite" width="420">
</p>

<p align="center"><strong>The pendant for your actual computer.</strong></p>

<p align="center">
  <img alt="Graphite #111513" src="https://img.shields.io/badge/graphite-%23111513-111513">
  <img alt="Teal #0F5C56" src="https://img.shields.io/badge/teal-%230F5C56-0F5C56">
  <img alt="Gold #C9A227" src="https://img.shields.io/badge/gold-%23C9A227-C9A227">
</p>

# Pendant

Pendant is a phone-sized web app for the **herdr** session already running on your computer.

It is not a cloud product and not a remote terminal. Herdr stays the local brain. Pendant is a thin client: a loopback HTTP bridge plus a PWA you open on your phone.

## Run locally

You need a Rust toolchain (1.89+; app uses 1.99.1 via `rust-toolchain.toml`) and, for live data, herdr 0.9.x running on the same machine.

```bash
cargo run -p pendant
```

Then open [http://127.0.0.1:8780](http://127.0.0.1:8780).

| Variable | Default |
| --- | --- |
| `PENDANT_BIND` | `127.0.0.1:8780` |
| `PENDANT_HERDR_SOCK` | `~/.config/herdr/herdr.sock` |

The process refuses `PENDANT_BIND` unless the address is loopback. `0.0.0.0`, `::`, and any other non-loopback address are refused.

## Phone access (Tailscale Serve)

On the machine running herdr and Pendant, publish the loopback bridge on your tailnet:

```bash
tailscale serve --bg --https=8443 http://127.0.0.1:8780
```

Pendant HTTPS is port `8443`, proxying `http://127.0.0.1:8780`. Port `443` is not the Pendant route. Set `PENDANT_SERVE_ORIGIN` to the exact origin a browser sends on that route. Leaving it unset makes those requests `403`.

Only Serve's HTTP-proxy mode is supported, with exactly that command. The local-only gate on pairing trusts the forwarding header Serve adds, so a raw TCP forward, a TLS-terminated TCP forward, or any other proxy that does not add `X-Forwarded-For` defeats the gate. Do not use one.

## Phone app (built on a Mac)

The phone app lives in `app/`: an [nsh](https://github.com/longbridge/nsh) shell over the bridge, its own Cargo workspace. It is built and run on a Mac with Xcode, never on the machine serving herdr.

**Toolchain:**
- nsh CLI 0.11.0, installed under `~/.nsh` with `nsh` on `PATH`.
- Xcode with an iOS simulator runtime.
- Rust targets `aarch64-apple-ios`, `aarch64-apple-ios-sim` and `aarch64-linux-android`.
- Android SDK (platform-tools, build-tools, emulator), NDK r27 and JDK 17. `ANDROID_HOME` and `JAVA_HOME` must be set.

**Build.** The app learns its bridge at build time from your Serve origin:

```bash
cd app
export PENDANT_BRIDGE_URL=https://<your-host>.<your-tailnet>.ts.net:8443   # your own Serve origin
export PENDANT_BUILD_SHA=$(git rev-parse --short HEAD)   # optional: logged as "build <sha>" at start
nsh package --target ios-simulator
nsh package --target android --abi arm64-v8a
```

**Android `USE_BIOMETRIC` step.** It is required before installing:

```bash
python3 android/add-biometric-permission.py .nsh/out/Pendant.apk
```

The device key asks for BiometricPrompt on every signature, and nsh 0.11.0 has no way to add a manifest permission. This step:
- adds exactly one `<uses-permission android:name="android.permission.USE_BIOMETRIC"/>` to the packaged manifest;
- realigns the APK and re-signs it with the debug key nsh used (`~/.android/debug.keystore`), using SDK build-tools only;
- refuses to finish unless `aapt2 dump xmltree` shows that permission as the only change.

The device key's Java (`app/android/*.java`) is compiled to dex by `app/build.rs` for Android builds only, from source; nothing is fetched or prebuilt.

**Install and pair:**

```bash
xcrun simctl install booted .nsh/out/Pendant.app
adb install -r .nsh/out/Pendant.apk
```

- Pair by opening the bridge's `pendant://pair?code=…` link on the device. The payload is a one-time secret: do not log it, paste it into chat or commit it.
- Each pairing makes a new device key.
- A simulator or emulator biometric is fine for development. It is never evidence of a real pairing.

**D1 folder probe.** `pendant://d1` opens a page that runs the phone's own folder picker (iOS `UIDocumentPickerViewController`, Android `ACTION_OPEN_DOCUMENT_TREE`). It counts the `.md` files the app can read and reports whether access survives a restart. `app/tools/d1-fixture.sh DIR` writes a made-up fixture to try it on (25 top-level notes, 3 other files, one nested folder of 5). The probe links nothing.

## Offline Notes

The phone app embeds `lapis-lattice` and `lapis-notes` (`v0.8.2`) for local-first Markdown search, reading, wikilink/backlink navigation, folder browsing, and non-overwriting Quick Capture. It works completely offline with **zero cloud, bridge, HTTP, WebSocket, or WebView egress**.

- **iOS (`I1` in-place):** Opens the user-selected folder through a security-scoped bookmark stored at `<data_dir>/d1-folder`, renews stale bookmarks atomically, and balances `start/stopAccessingSecurityScopedResource` with RAII (`ScopedVault`).
- **Android (`A1` `DocumentsContract` mirror):** Requests read+write persistable tree permission with graceful read-only fallback. `syncMirror` skips hidden files/dirs and non-`.md` entries, rejects unsafe display names (`..`, `/`, `\`, NUL), delta-copies by `(size, lastModified)` into `<data_dir>/vault-mirror/`, and prunes deleted files. Quick Capture writes back to the picked tree via `DocumentsContract.createDocument` and refuses to overwrite existing files. Zero `MANAGE_EXTERNAL_STORAGE` permission is requested.
- **Private index storage:** The SQLite FTS5 index lives strictly outside the vault/mirror directory (`Library/Application Support/Pendant/notes-index` with `NSURLIsExcludedFromBackupKey` on iOS; `<data_dir>/no_backup/notes-index` on Android).
- **Non-overwriting Quick Capture:** New notes are written into `inbox/` with `YYYY-MM-DD` stamps via `lapis_notes::create_new`. Duplicate titles are refused cleanly without modifying existing file bytes.
- **Routes & deep links:** Tap **Notes** in the Agents header, open `pendant://notes` or `pendant://notes/capture`, or launch with `PENDANT_START=notes` / `PENDANT_START=notes-capture` / `PENDANT_START=notes-fixture` (synthetic 28-note offline fixture vault for smoke checks).

## Interactive Terminal

The phone app includes a native `nsh_base::Terminal` view backed by `herdr terminal session control` with **`TAKEOVER = false`** (never steals focus or evicts another attached controller).

- **Locked by default:** Opening a pane starts strictly in **Read-Only** mode (`read_only = true`). Zero `input`, `resize`, or `scroll` messages are sent while locked, and resize events are never sent for observe-only panes.
- **1-tap Unlock Input & Lock:** Tap **Unlock Input** to complete a foreground biometric grant (`/v1/grant` + `/v1/challenge`) and signed WebSocket `attach` (`pendant-attach:v1`). On attach, the terminal focuses and resets its resize tracker. Tap **Lock** (or leave the screen) to send `detach`, clear sticky `Ctrl`, and keep read-only frames flowing.
- **Mobile Key Bar & IME hygiene:** When unlocked, a horizontal key bar exposes `Esc`, `Tab`, sticky one-shot `Ctrl`, arrows (`←`/`↑`/`↓`/`→`), `^C`, `^D`, `PgUp`, and `PgDn` (clearing the hidden input sink after write keys). `send_composing` stays `false`, mobile smart quotes/dashes normalize to ASCII shell equivalents while preserving CJK/kana/emoji UTF-8, and input chunks split safely on UTF-8 boundaries (`<= 4096` B).
- **Takeover-off & disconnect safety:** If another client controls the pane, `herdr` refuses with `already_attached` and the UI surfaces a clear refusal banner while staying read-only. Dropping the WebSocket releases the active input grant and resets control to **Read-Only** (never silently re-attaches).
- **Routes & smoke hooks:** `pendant://terminal/<pane>` opens a live pane terminal; `pendant://terminal-bench` (`PENDANT_START=terminal-bench`) runs an offline 1,200-frame ANSI flood benchmark; `pendant://terminal-echo` (`PENDANT_START=terminal-echo`) runs a deterministic 20-sample smart-quotes/IME echo smoke check.

## Tools Tab (Read-Only)

The phone app includes a strictly **read-only** **Tools** tab backed by loopback bridge `GET /v1/tools/*` endpoints for inspecting local tooling status without exposing secrets, request bodies, or host paths:

- **Endpoints (GET-only, `POST` returns `405`):**
  - `GET /v1/tools/summary` — concurrent summary across all four tools (`3s` per-tool timeout, `256 KiB` stdout cap, isolated degradation so one hung or missing tool never blocks the rest).
  - `GET /v1/tools/vigil` — fleet colour, host states, authority verdicts, and active alerts via `vigil.nu summary --json` (never reads token files).
  - `GET /v1/tools/geode` — **metadata-only** (`audit`, `custody`, `keyring` counts and intactness; `metadata_only: true`, zero secret values).
  - `GET /v1/tools/facet` — **metadata-only** (`sessions`, `history`, `pins`; zero bodies, headers, or `cwd` paths).
  - `GET /v1/tools/phantom` — indexed repository counts and freshness via `phantom repos --json`.
- **Host path scrubbing:** All responses drop or scrub absolute host paths (for example `/Users/`, `/home/`, `/var/`, `/private/`, `/tmp/`, `~/`) before returning JSON.
- **No shell interpolation:** Tool commands invoke fixed argv arrays with no `sh -c`. Override binaries explicitly with `PENDANT_VIGIL_BIN` / `PENDANT_VIGIL_SCRIPT`, `PENDANT_GEODE_BIN`, `PENDANT_FACET_BIN`, and `PENDANT_PHANTOM_BIN`.
- **Routes & smoke hook:** Tap **Tools** in the Agents header, open `pendant://tools`, or launch the deterministic offline fixture with `pendant://tools-fixture` / `PENDANT_START=tools-fixture`.

## Security

- **Loopback only.** The bridge binds 127.0.0.1/::1 and refuses any other `PENDANT_BIND`. Do not port-forward it or front it with anything public.
- **Tailnet only, never Funnel.** Tailscale Serve publishes the bridge to every device and user your tailnet ACLs allow, including shared nodes. Restrict port 8443 on the host with ACLs if your tailnet is shared. Never run `tailscale funnel` for Pendant: that puts it on the public internet.
- **Serve HTTP proxy only.** Use exactly the `tailscale serve --https=8443 http://127.0.0.1:8780` form above. A raw or TLS-terminated TCP forward drops `X-Forwarded-For` and defeats the host-only gate on pairing.
- **Writes need a paired device.** Prompts, keys, approvals and new worktrees over Serve require a device paired on the host and a fresh biometric-backed signature. Pairing and revoke run on the host only. Treat the pairing link as a one-time secret.
- **Reads do not.** Any tailnet peer that can reach the Serve origin can read the agent list, agent output and the inbox. Don't run Pendant on a tailnet you share with people who shouldn't see your agents.

## Workspace

| Crate | Role |
| --- | --- |
| `pendant` | Binary: runs the bridge and serves the PWA |
| `pendant-bridge` | Loopback HTTP (`/v1/…`) |
| `pendant-herdr` | herdr Unix-socket client (CLI JSON fallback) |
| `pendant-web` | Static PWA assets |

This tree is version `0.0.1` to match the crates.io name reserve. Packages are `publish = false`. Bump past `0.0.1` when a real crate ships.

## License

MIT. Third-party notices, including nsh (Apache-2.0), are in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
