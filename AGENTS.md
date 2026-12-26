# Cubie: notes for agents

Read README.md first. Plan: docs/PLAN.md. Decisions: docs/ARCHITECTURE.md.

## Priorities
- **Footprint first.** Keep binaries small and CPU and memory low. Don't add a dependency without a reason.
- **UI is minimal and custom.** It's built on GPUI with no widget library. Less on screen is better (docs/UI.md).
- `crates/core` contains no UI code. Media logic goes there.
- Phones: `apps/ios` (Swift, UIKit, no packages) uses the system's components and colours (no custom controls or fixed colours outside the call's video tiles, faces and the room chat's bubbles) and is views only; what it shows comes from `crates/mobile`, which wraps `crates/core` without its `denoise` and `transcribe` features. The mobile budget in PLAN.md is a floor: raise a limit only when a real call hits it.

## Conventions
- In PLAN.md, finished tasks are marked `[x] ~~task~~` and finished stages `## ~~Stage N~~ ✅`. Update it as work lands.
- Run `make check` (clippy with `-D warnings`, svelte-check, and release notes checks) and `cargo fmt --all` before committing.
- Cargo needs `vendor/webrtc-sys` (crates.io source + `vendor/webrtc-sys.patch`, gitignored). `make` targets create it; in a fresh checkout run `dev/vendor-webrtc-sys.sh` before plain `cargo`.
- Commit locally only. Push only when asked. A push to `main` that touches `apps/server`, `apps/web` or `crates/protocol` deploys them to production (`.github/workflows/deploy.yml`, docs/DEPLOY.md).

## Release notes: keep `releases/next.md` current

After every task that changes something people can see or use in Cubie
(the Mac app, the Windows app, the iPhone app, or the web client), add or
update an item in `releases/next.md` in the same pull request. That file
becomes the next release's GitHub release notes, so write it for users:

- One `## ` heading per change, in the user's words, then one or two sentences
  on what they can do now. Not PR titles, not implementation details.
- Merge with what is already there: extend an existing item rather than add a
  second one about the same feature, and put one-liners in a
  `## Smaller improvements` list at the end.
- Leave out changes nobody outside the team notices: refactors, tests, CI,
  dependency bumps, internal tooling.
- A screenshot only when it helps: small, cropped to the control that changed,
  sample data only (never real rooms or people), saved as
  `releases/next/<lower-case-name>.png` and linked as
  `![Alt text](next/<name>.png)`.
- `make check-releases` checks the file.

The user guide on the site (`/docs/`) is `apps/web/site/docs/*.md`, one page
per topic with `title:`, `section:`, `order:` and `summary:` in its front
matter. When a change makes a page there wrong, fix the page in the same pull
request; a new page needs only the file.

Format and the shipping steps: `releases/README.md`. Cutting a release:
the `release-cubie` skill (`.claude/skills/release-cubie/SKILL.md`).

## Never
- Kill the user's `make dev` or `make web` (ports 7880, 8080 and 5173). Run your own stack with `source dev/isolated-env.sh` from the repository root. It allocates fresh database/outbox/native state, matches the browser Origin to Vite 5273, and configures LiveKit 7980 and server 8180. Do not source `dev/dev.env` or use the ordinary `make dev` for isolated tests. Launch commands are in docs/DEPLOY.md. Point the app at it with both `--server "$CUBIE_API"` and `--web "$CUBIE_PUBLIC_URL"`.
- Capture the user's screen. T3 Code has Screen Recording permission, so ScreenCaptureKit sees real windows. Don't open the share picker and don't share a display or another app's window. Use the `share-own` script action and read only numbers and logs.
- Turn on the real camera without asking. Use `CUBIE_FAKE_CAMERA=1 --camera` instead.
- Touch other projects on the VPS (`root@testron.dev`), which is shared. Run `nginx -t` before every reload.

## Testing the desktop app
- `CUBIE_DATA_DIR=/tmp/cubie-data` keeps the user's rooms and history out of tests (and gives the instance a Keychain entry of its own: delete it after, `security delete-generic-password -s com.cubiecall.session -a "<server>:<data dir>"`).
- Without a session the app opens its sign-in window, not Home (`--name X` opens Home without one). With `--features snapshot`, `CUBIE_SCRIPT` signs in for you: `sign-in-email=<address>`, then `sign-in-code=<file>` with the isolated outbox's file for that address (`$CUBIE_MAIL_DIR/<sha256 of the address>.txt`; a file that isn't there types a wrong code), then `name=<name>` if the account has none. The address needs an account already: make it on the isolated web.
- `CUBIE_NO_MIC=1` starts the app without opening an audio device (and mutes Home's player). Put test variables on the command itself or `export` them in a bash script: zsh doesn't word-split `$VARS`, so `env $COMMON app` silently drops them, and an instance without `CUBIE_NO_MIC` opens the real microphone. Check with `ps eww -p <pid>`.
- `--features snapshot` with `CUBIE_SNAPSHOT_DIR` saves a PNG of every window. The AppKit capsule clip and blur don't show in it, and a window hidden behind others stops drawing, so its PNG keeps an old frame. `CUBIE_SCRIPT` actions `hover`, `unhover`, `stack`, `top`, `panel` and `people` (and `CUBIE_PANEL=transcript|people`) reach the new UI states. The widget's states: `column-left`, `column-right`, `lying`, `lying-top`, `tuck-left`, `tuck-bottom`, `untuck`, `ghost` / `unghost` (the drop outline), `hide` / `unhide` (the first camera's bubble), `big` and `float` (your bubble), `hold` / `release`, `nudge`, `bubble-each`, `no-caption`, `context` / `uncontext` (the right-click menu, which opens on the real screen), `settings-call`. Bubbles are windows of their own, so each gets its own PNG; where they are is in the log (`place window …`). The display must be awake: a sleeping one draws nothing, and the script's steps then change nothing you can see.
- Call links: `open-url=<url>` acts as if another app opened it (`cubie://join/<room>`, `cubie://invite/<token>`), `paste-link=<text>` then `join-pasted` uses Home's Join with a link. With a script running, the app's questions ("Join “…”?", why a link can't get you in) go to the log as `asking …` instead of the screen; `prompt-answer=<n>` presses button `n` (0 is Join or OK). On the iPhone, open a `cubie://` link with the bound `agent-device open com.cubiecall.ios <url>` and accept the system's "Open in Cubie?".
- `CUBIE_SCRIPT="4:regular 8:leave"` presses buttons on a timer (`src/snapshot.rs`), in whole seconds. Building it in zsh, write `"${t}:leave"`: `$t:leave` applies zsh's `:l` modifier and the step silently never runs.
- Pokes and calls on hold need two instances in two rooms, each with its own `CUBIE_DATA_DIR` and `CUBIE_TEST_SESSION_FILE` (an app session per account, minted with `curl` as for the iPhone below), and someone else in the first room (a guest from `dev/guests.mjs`), or the call is left instead of held. Script: `invite` then `room-poke=<name>` in one; `poke-join`, `poke-no`, `leave-waiting` in the other; `poke-away` pokes whoever stepped away. Look for `poked`, `stepping away`, `set away … tracks=N` and `back in the call` in the logs; a guest's page shows `cubieRoom.remoteParticipants` with the attribute `cubie.away`.
- If ports 7980, 8180 and 5273 are taken, another session's isolated stack is running: leave it, and after sourcing `dev/isolated-env.sh` override `CUBIE_BIND`, `CUBIE_API`, `CUBIE_PUBLIC_URL`, `LIVEKIT_PUBLIC_URL`, `LIVEKIT_API_URL` and the ports in `$CUBIE_LIVEKIT_CONFIG` (Vite: `pnpm dev --port <n> --strictPort`, which reads `CUBIE_API`).
- `CUBIE_FAKE_SCREEN=1` (or `=1600x900`) with the `share-own` script action shares a test pattern instead of anything on screen. Two app instances can share at once this way.
- Without a terminal the app logs to `~/Library/Logs/Cubie/`, which is the user's log. Run test instances under `script -q -t 0 <logfile> <app> … < /dev/null` to keep them out of it: without `-t 0` the last 30 s of the log are lost when the instance is killed, which looks like a hang.
- Test guests in any room that lets guests in, production included: `node dev/guests.mjs join <room link> [Name ...]` starts a headless Chrome per guest with a made-up camera and a recorded voice (they take turns speaking, ten seconds each; their own sound output is muted). `mic <Name>`, `camera <Name>`, `status`, `leave`. It presses the join page's own buttons, so it needs no dev-only autojoin.
- Headless web participant: Chrome with `--headless=new --use-fake-device-for-media-stream --use-fake-ui-for-media-stream`, opening `?room=<created-room-id>&autojoin=1&mic=0`. Autojoin exists only in Vite development mode on localhost, never in production. First authenticate against the isolated API using its local mail outbox and create a public test room; unknown room IDs are rejected. The headless browser uses the ordinary guest/session admission flow (private rooms require an authenticated invited browser). `mic=0` keeps audio off; omit it only with fake media configured. The room is `window.cubieRoom`, and its stats can be read over the DevTools protocol. To make it speak, add `--use-file-for-fake-audio-capture=<16-bit WAV>` (`say -o x.wav --file-format=WAVE --data-format=LEI16@48000 "…"`) and `--no-sandbox`, or Chrome can't read the file and sends silence. It sends silence too for a path with `..` in it. Check with the track's `getRTCStatsReport()`: `media-source` should show `totalAudioEnergy` above 0. Editing the web app while it runs hot-reloads the page, which joins again without leaving: restart Chrome after.
- `CUBIE_NO_MIC` instances skip the pre-call "Check your microphone and camera" window; `CUBIE_ASK_DEVICES=1` shows it anyway (with two made-up microphones and speakers, and `CUBIE_FAKE_MIC` moving its meter). It's asked once per data dir: a fresh `CUBIE_DATA_DIR` asks again. Script actions `devices-join`, `devices-cancel`, `devices-camera` press its buttons; `devices` opens it in a call.
- Settings › Try it in a test instance speaks `CUBIE_FAKE_MIC` (a 48 kHz float WAV) instead of the microphone.
- Transcription: `CUBIE_MODELS_DIR=<dir>` points at models already downloaded (named as in `crates/stt/src/catalog.rs`), so tests don't fetch 740 MB. `CUBIE_STT_MODELS=<dir> cargo test -p cubie-stt -- --ignored` runs two `say` voices through the real model.
- Noise suppression: `CUBIE_DENOISE=webrtc` (WebRTC's filter) or `=off` instead of DeepFilterNet, and `CUBIE_DENOISE_LIMIT=15/30` (dB while talking / in pauses, or `none`) for a stronger model, for A/B. `python3 dev/denoise-eval.py` runs real voices and noise through a call's audio processing and scores every chain; listen in `target/denoise-eval/out/`. Its recordings are cached for every checkout in `~/Library/Caches/cubie-denoise-eval` (Wikimedia makes a burst of downloads wait 10 minutes).
- Measure memory with `dev/measure.sh <pid>`, which reports the physical footprint, not RSS. RSS once hid a 3 GB IOSurface leak.

## Testing the iOS app
- `make ios-sim` builds for the Simulator (Rust core, Swift bindings, then Xcode). Don't pass `CODE_SIGNING_ALLOWED=NO`: an unsigned build has no Keychain, and signing in fails with "A required entitlement isn't present".
- Launch arguments: `-server "$CUBIE_API" -web "$CUBIE_PUBLIC_URL"` point it at the isolated stack (the Simulator shares the Mac's localhost); `-room <id>` joins at launch. Debug builds only: `-session <token>` (mint one with `curl`: `/api/auth/request` with the email and `"app":true`, then `/api/auth/verify` with the `id` it answered, the code from the isolated outbox and `"app":true`; send `X-Cubie: 1`) and `-log <file>` for the engine's log.
- In the Simulator the app sets `CUBIE_NO_MIC` and `CUBIE_FAKE_CAMERA` itself: its microphone is the Mac's real one, and it has no camera. Never pass `-mic YES` without asking.
- Signing in for real: type an account's email in the app, then the 6-digit code from the isolated outbox (`Your Cubie code: …` in `$CUBIE_MAIL_DIR/<sha256 of the email>.txt`). The account has to exist already: the app can't register one (make it on the isolated web, from an admin's `/api/auth/invites` or a private room's invitation). An address without an account is refused at once, in words (twenty refusals an hour per requester, then 429 for every address). The server sends at most three codes to one address from one requester in 15 minutes and says nothing when it stops: `DELETE FROM rate_limits` in the isolated database starts the count again.
- In a Svelte attribute `{8}` is an expression: write a regex quantifier as `pattern={'[a-f0-9]{8}'}`, or the rule silently becomes `[a-f0-9]8` and the field rejects everything.
- The app left in the user's Device panel keeps talking to the server it was launched with. If that's your isolated stack, leave the stack running when you hand back (and say so), or the user's next tap fails with "Can't reach Cubie". To bring a stopped stack back with its rooms and sessions, start the three processes again on the same `CUBIE_TEST_DIR` rather than sourcing `dev/isolated-env.sh` afresh (it makes a new, empty one).
- Its process is a Mac process: `dev/measure.sh $(pgrep -f "CoreSimulator/Devices/.*/Cubie.app/Cubie")`. Measure release builds.
- The Simulator has six sample contacts (Kate Bell, kate-bell@mac.com, and others). Give one an account on the isolated server (an admin's `/api/auth/invites`, opened in a browser, then the code from the outbox) to see "On Cubie". It can't send texts, so Invite falls back to the share sheet. The system's contacts prompt has a second page: press "Share All 6 Contacts" by its coordinates.
- People to talk to: `node dev/guests.mjs join "$CUBIE_PUBLIC_URL/?room=<public room id>" Anna Max`.
- To fill a call's history, script a guest's page over DevTools (`http://127.0.0.1:9411/json` for the first guest, `window.cubieRoom` in development): `cubieRoom.localParticipant.setAttributes({"quipcall.recording":"audio"})`, a `"quipcall.transcribing"` claim (`"<model>@<unix ms>"`) and then `publishData` of `{"type":"lines","lines":[…]}` on the topic `quipcall.transcript`, and a canvas `captureStream()` track published with `source: "screen_share"` for a share that captures no screen.
- After changing `crates/mobile`'s public items, `dev/ios-core.sh` rewrites `apps/ios/Cubie/Generated/cubie_mobile.swift`; names that are Swift keywords (`private`, `public`) come out in backticks, so avoid them.

## Building for Windows
- From the Mac, check or build with cargo-xwin (`cargo install cargo-xwin`, `brew install llvm lld ninja`), with Homebrew's keg-only LLVM and lld first on PATH for clang-cl, lld-link and llvm-rc: `PATH="/opt/homebrew/opt/llvm@22/bin:/opt/homebrew/opt/lld@22/bin:$PATH" CARGO_TARGET_DIR=target/win cargo xwin clippy --target x86_64-pc-windows-msvc -p cubie-desktop -- -D warnings`. Debug builds only: release needs the Windows SDK's `fxc.exe` for GPUI's shaders, so CI (`release-windows.yml`) makes them.
- `platform_mac.rs` / `platform_win.rs` and `video_mac.rs` / `video_win.rs` share one API, chosen by `cfg` in `main.rs`. Add to both, or the other platform stops compiling.
- GPUI embeds the exe's manifest (Common Controls 6, per-monitor DPI); `build.rs` adds only the icon and version. A second manifest fails the link.

## macOS gotchas
- Ask for mic and camera access with AVCaptureDevice before WebRTC touches them. A prompt raised by WebRTC itself blocks its audio thread and freezes the call.
- Any thread that handles libwebrtc Objective-C frames needs an autorelease pool per frame (`autorelease_pool`).
- Never change a window's style mask at runtime: it crashes Macs with a Touch Bar. Floating windows are created borderless through the patched GPUI in `vendor/`.
- Never change an NSView's class at runtime (`object_setClass`, AccessKit's `SubclassingAdapter`). AppKit's Touch Bar observes the responder chain with KVO and can throw when removing its observer after a class change. Use a fixed view class and AccessKit's plain adapter.
- Defer AppKit frame changes with a `foreground_executor` spawn. Defer opening a window from inside an entity update with `cx.defer`, or GPUI panics.
- Keep the camera on H.264 with zero-copy rendering: it uses about 40% less CPU than VP8.
- Mac builds need `MACOSX_DEPLOYMENT_TARGET=12.3`. Below that, the Swift libraries link via `@rpath` and the app won't start. Dev builds are ad-hoc signed, so macOS asks for permissions again after every build. Mac releases use the highglossy FZE Developer ID identity (team `8BSJZG6B89`) and the `cubie-notary` notarization profile in the release Mac's Keychain. Preserve the identity's private key and the Sparkle signing key when moving to another Mac; see docs/DEPLOY.md. Switching from the old self-signed identity may require users to grant permissions again.
- GPUI compiles its shaders at runtime (the `runtime_shaders` feature), so no Metal toolchain is needed. `apps/desktop/build.rs` adds `-ObjC`; without it, libwebrtc's Objective-C categories are dropped.
- This Mac's network runs a fake-IP proxy, so local `dig` gives wrong answers. Resolve names from the VPS instead.
