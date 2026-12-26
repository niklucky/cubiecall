//! Dev only (`--features snapshot`): headless UI checks.
//!
//! - `CUBIE_SNAPSHOT_DIR`: every window is rendered to a PNG there every two
//!   seconds. AppKit effects (circle clipping, blur) are not part of the image.
//!   A window macOS has stopped drawing (hidden behind others, or the screen
//!   is locked) is drawn for the image, so runs work on a locked Mac too.
//! - `CUBIE_SCRIPT="4:regular 8:minimal 12:leave"`: runs the same actions as
//!   the buttons at the given second: `regular`, `minimal`, `leave`, `quick`
//!   (quick call from home), `mic`, `camera`, `share` (opens the picker),
//!   `hover` / `stack` (the capsule opens its row of controls, or of the
//!   people in its stack, as if hovered), `hover-name` (shows your name card),
//!   `unhover` (closes the card), `top`
//!   (moves it to the top of its screen), `panel` / `people`
//!   (the call window's side panel, on the transcript or people tab),
//!   `share-own` / `share-own-60` (shares one of Cubie's own windows with
//!   that preset, so tests never capture anything else on screen; with
//!   `CUBIE_FAKE_SCREEN` set, a synthetic test pattern instead),
//!   `stop-share` (never opens the picker), `fullscreen` (the first screen
//!   share from someone else goes fullscreen, or back), `record` (starts or
//!   stops your recording), `record-screen` (records the synthetic screen;
//!   needs `CUBIE_FAKE_SCREEN`), `hover-rec` / `record-choice` (the
//!   capsule's recording row, or its choice of what to record), `recordings`
//!   (home's Recordings tab), `home-room=<name>` / `home-call` /
//!   `home-history` / `home-people` / `home-poke` / `home-poke=<name>` (Home
//!   on a room's page, its latest call, the History list, the room's People
//!   tab, or poking a participant from it), `summary` / `summarize` (home's Summary tab,
//!   or that and Summarize on the selected call), `settings-summaries`
//!   (Settings on its Summaries tab), `add-model` (there, Add model under
//!   the first provider), `list-models` / `list-models=<part of a name>`
//!   (then List all models…, narrowed), `transcribe` (starts or stops your transcript;
//!   with `CUBIE_MODELS_DIR` pointing at models already downloaded),
//!   `transcript-window` (opens or closes it), `transcribe-choice` /
//!   `hover-transcript` (the capsule's rows), `settings`, `ask` (asks the
//!   first other Mac that can transcribe, or hands yours over to it),
//!   `accept` / `decline` (answers the question you're asked), `play`
//!   (Home plays the selected call from its first line, muted),
//!   `settings-recording` (its Recording tab), `try` (Try it with your
//!   voice: test instances speak `CUBIE_FAKE_MIC`, a 48 kHz float WAV),
//!   `each-voice` (records each voice in its own file too), `quit-overlay`
//!   (keeps the quit hint visible for screenshots), `appearance-light` /
//!   `appearance-dark` (override this app's appearance for screenshots),
//!   `sign-in-email=<address>` (types it in the sign-in window and presses
//!   Continue), `sign-in-code=<file>` (types the code in that file, a local
//!   mail outbox's "Your Cubie code: 482913"; a wrong one if there is no
//!   such file), `name=<name>` (answers "What should people call you?"),
//!   `home` (Window › Show Home), `call-home` (the pill's and the call
//!   window's Home), `dock` (a click on the Dock icon), `close-home`,
//!   `call-window` (Window › Call Window), `minimize` (Window › Minimize,
//!   on the active window), `invite` (Invite modal for the call's room),
//!   `poke-away` (pokes the first person who stepped away from the call),
//!   `poke-join` / `poke-no` (answers a poke: join that call while this one
//!   waits, or not now), `leave-waiting` (leaves the call on hold),
//!   `open-url=<url>` (as if another app or a page opened that link),
//!   `paste-link=<text>` (opens Home's Join with a link and types it there),
//!   `join-pasted` (presses its Join), `prompt-answer=<n>` (presses button
//!   `n`, from 0, of the question the app asks: with a script running,
//!   questions such as "Join …?" go to the log, not the screen).

use std::time::Duration;

use gpui::App;

pub fn start(cx: &mut App) {
    run_script(cx);
    let Ok(dir) = std::env::var("CUBIE_SNAPSHOT_DIR") else {
        return;
    };
    let _ = std::fs::create_dir_all(&dir);
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            cx.update(|cx| {
                for handle in cx.windows() {
                    let id = handle.window_id().as_u64();
                    let _ = handle.update(cx, |_, window, cx| {
                        // macOS stops drawing windows nobody can see (behind
                        // others, or the screen is locked): draw this one
                        // here, so its image is of now and it sizes itself.
                        if crate::platform::on_screen(window) == Some(false) {
                            window.draw(cx).clear(cx);
                        }
                        let size = window.bounds().size;
                        let path = format!(
                            "{dir}/window-{id}-{}x{}.png",
                            (size.width / gpui::px(1.0)) as u32,
                            (size.height / gpui::px(1.0)) as u32
                        );
                        match window.render_to_image() {
                            Ok(image) => {
                                if let Err(e) = image.save(&path) {
                                    tracing::warn!("snapshot {path}: {e}");
                                }
                            }
                            Err(e) => tracing::warn!("snapshot {path}: {e:#}"),
                        }
                    });
                }
            });
        }
    })
    .detach();
}

fn run_script(cx: &mut App) {
    let Ok(script) = std::env::var("CUBIE_SCRIPT") else {
        return;
    };
    let mut steps: Vec<(u64, String)> = script
        .split_whitespace()
        .filter_map(|step| {
            let (at, action) = step.split_once(':')?;
            Some((at.parse().ok()?, action.to_owned()))
        })
        .collect();
    steps.sort();
    cx.spawn(async move |cx| {
        let mut elapsed = 0;
        for (at, action) in steps {
            cx.background_executor()
                .timer(Duration::from_secs(at.saturating_sub(elapsed)))
                .await;
            elapsed = at;
            // Not a link's text: an invitation's carries its token.
            let shown = match action.split_once('=') {
                Some((name @ ("open-url" | "paste-link"), _)) => name,
                _ => action.as_str(),
            };
            tracing::info!(action = %shown, "script");
            cx.update(|cx| act(&action, cx));
        }
    })
    .detach();
}

fn act(action: &str, cx: &mut App) {
    use crate::Shell;
    use crate::call::{Call, Mode};

    let appearance = match action {
        "appearance-light" => Some(gpui::WindowAppearance::Light),
        "appearance-dark" => Some(gpui::WindowAppearance::Dark),
        _ => None,
    };
    if let Some(appearance) = appearance {
        cx.set_window_appearance(Some(appearance));
        return;
    }

    if let Some(email) = action.strip_prefix("sign-in-email=") {
        crate::sign_in::script_email(email, cx);
        return;
    }
    if let Some(file) = action.strip_prefix("sign-in-code=") {
        let code = std::fs::read_to_string(file)
            .ok()
            .and_then(|mail| {
                mail.split("code: ")
                    .nth(1)
                    .map(|rest| rest.chars().take(6).collect())
            })
            .unwrap_or_else(|| "000000".to_owned());
        crate::sign_in::script_code(&code, cx);
        return;
    }
    if let Some(url) = action.strip_prefix("open-url=") {
        let url = url.to_owned();
        Shell::global(cx).update(cx, |s, cx| match s.find_link(&url) {
            Some(link) => s.open_link(link, true, cx),
            None => tracing::warn!("script: not a call link"),
        });
        return;
    }
    if let Some(text) = action.strip_prefix("paste-link=") {
        crate::home::script_paste_link(text, cx);
        return;
    }
    if action == "join-pasted" {
        crate::home::script_join_pasted(cx);
        return;
    }
    if let Some(n) = action.strip_prefix("prompt-answer=") {
        crate::links::script::answer(n.parse().unwrap_or(0));
        return;
    }
    if let Some(name) = action.strip_prefix("name=") {
        crate::onboarding::script_name(name, cx);
        return;
    }

    if action == "quit-overlay" {
        #[cfg(target_os = "macos")]
        crate::quit::preview(cx);
        return;
    }

    if action.starts_with("room-settings") || action.starts_with("room-icon") {
        for handle in cx.windows() {
            if let Some(home) = handle.downcast::<crate::home::Home>() {
                let _ = home.update(cx, |home, window, cx| {
                    home.script_room_settings(action, window, cx)
                });
            }
        }
        return;
    }
    if action.starts_with("devices-") {
        for handle in cx.windows() {
            if let Some(devices) = handle.downcast::<crate::devices::DeviceWindow>() {
                let _ = devices.update(cx, |d, window, cx| d.scripted(action, window, cx));
            }
        }
        return;
    }
    if action == "room-new" {
        crate::rooms::open(None, cx);
        return;
    }
    // "room-manage", or "room-manage=Family" for the room whose name
    // starts so.
    if let Some(name) = action.strip_prefix("room-manage") {
        let name = name.strip_prefix('=').unwrap_or_default();
        let id = Shell::global(cx)
            .read(cx)
            .store
            .rooms
            .iter()
            .find(|r| r.name.starts_with(name))
            .map(|r| r.id.clone());
        if let Some(id) = id {
            crate::rooms::open(Some(id), cx);
        }
        return;
    }
    if action.starts_with("room-") {
        for handle in cx.windows() {
            if let Some(room) = handle.downcast::<crate::rooms::RoomAccess>() {
                let _ = room.update(cx, |v, _, cx| v.scripted(action, cx));
            }
        }
        return;
    }
    if matches!(
        action,
        "hover"
            | "hover-name"
            | "stack"
            | "unhover"
            | "hover-rec"
            | "record-choice"
            | "transcribe-choice"
            | "hover-transcript"
            | "column-left"
            | "column-right"
            | "lying"
            | "lying-top"
            | "tuck-left"
            | "tuck-bottom"
            | "untuck"
            | "hide"
            | "unhide"
            | "big"
            | "float"
            | "ghost"
            | "unghost"
            | "context"
            | "uncontext"
    ) {
        for handle in cx.windows() {
            if let Some(capsule) = handle.downcast::<crate::capsule::Capsule>() {
                let which = match action {
                    "stack" => "people",
                    "hover-rec" => "recording",
                    "record-choice" => "record-choice",
                    "transcribe-choice" => "transcribe-choice",
                    "hover-transcript" => "transcript",
                    "unhover" => "none",
                    "hover" => "controls",
                    other => other,
                };
                let _ = capsule.update(cx, |c, _, cx| c.show(which, cx));
            }
        }
        return;
    }
    if action == "top" {
        for handle in cx.windows() {
            if let Some(capsule) = handle.downcast::<crate::capsule::Capsule>() {
                let _ =
                    capsule.update(cx, |_, window, cx| crate::platform::move_to_top(window, cx));
            }
        }
        return;
    }
    if action == "panel" || action == "people" {
        for handle in cx.windows() {
            if let Some(regular) = handle.downcast::<crate::regular::Regular>() {
                let _ = regular.update(cx, |r, _, cx| r.show_panel(action == "people", cx));
            }
        }
        return;
    }
    if let Some(rest) = action.strip_prefix("share-own") {
        // `share-own` (15 fps) or e.g. `share-own-60`.
        let fps: u32 = rest.trim_start_matches('-').parse().unwrap_or(15);
        let preset = cubie_core::ScreenSharePreset::PRESETS
            .into_iter()
            .find(|p| p.fps == fps)
            .unwrap_or(cubie_core::ScreenSharePreset::PRESETS[1]);
        let shell = Shell::global(cx);
        if std::env::var_os("CUBIE_FAKE_SCREEN").is_some() {
            // The source is ignored: the test pattern is shared instead.
            if let Some(call) = shell.read(cx).call() {
                let source = cubie_core::SourceId::Display(0);
                call.update(cx, |c, cx| c.share(source, preset, cx));
            }
            return;
        }
        #[cfg(target_os = "macos")]
        cx.spawn(async move |cx| match cubie_core::own_window().await {
            Ok(Some(source)) => {
                cx.update(|cx| {
                    if let Some(call) = shell.read(cx).call() {
                        call.update(cx, |c, cx| c.share(source, preset, cx));
                    }
                });
            }
            Ok(None) => tracing::warn!("script: no window of our own to share"),
            Err(e) => tracing::warn!("script: {e:#}"),
        })
        .detach();
        // Only ScreenCaptureKit shares a single window of ours.
        #[cfg(not(target_os = "macos"))]
        tracing::warn!("script: share-own needs CUBIE_FAKE_SCREEN here");
        return;
    }
    if action == "play" {
        for handle in cx.windows() {
            if let Some(home) = handle.downcast::<crate::home::Home>() {
                let _ = home.update(cx, |h, _, cx| h.play_first_line(cx));
            }
        }
        return;
    }
    if action.starts_with("home-") {
        for handle in cx.windows() {
            if let Some(home) = handle.downcast::<crate::home::Home>() {
                let _ = home.update(cx, |h, _, cx| h.scripted(action, cx));
            }
        }
        return;
    }
    if action == "recordings" {
        for handle in cx.windows() {
            if let Some(home) = handle.downcast::<crate::home::Home>() {
                let _ = home.update(cx, |h, _, cx| h.show_recordings(cx));
            }
        }
        return;
    }
    if action == "settings" {
        crate::settings::open(cx);
        return;
    }
    if action == "bubble-each" || action == "no-caption" {
        Shell::global(cx).update(cx, |s, cx| {
            if action == "bubble-each" {
                s.store.call.bubble_each = !s.store.call.bubble_each;
            } else {
                s.store.call.caption_line = !s.store.call.caption_line;
            }
            cx.notify();
        });
        return;
    }
    if action == "summary" || action == "summarize" {
        for handle in cx.windows() {
            if let Some(home) = handle.downcast::<crate::home::Home>() {
                let _ = home.update(cx, |h, _, cx| {
                    h.show_summary(cx);
                    if action == "summarize" {
                        h.summarize(cx);
                    }
                });
            }
        }
        return;
    }
    if let Some(typed) = action
        .strip_prefix("list-models")
        .map(|rest| rest.strip_prefix('=').filter(|t| !t.is_empty()))
    {
        for handle in cx.windows() {
            if let Some(settings) = handle.downcast::<crate::settings::Settings>() {
                let _ = settings.update(cx, |s, _, cx| s.show_listing(typed, cx));
            }
        }
        return;
    }
    if action == "settings-summaries" || action == "add-model" {
        crate::settings::open_summaries(cx);
        for handle in cx.windows() {
            if let Some(settings) = handle.downcast::<crate::settings::Settings>() {
                let _ = settings.update(cx, |s, _, cx| {
                    if action == "add-model" {
                        s.show_adding(cx)
                    } else {
                        s.show_summaries(cx)
                    }
                });
            }
        }
        return;
    }
    if action == "settings-call" {
        for handle in cx.windows() {
            if let Some(settings) = handle.downcast::<crate::settings::Settings>() {
                let _ = settings.update(cx, |s, _, cx| s.show_call(cx));
            }
        }
        return;
    }
    if action == "each-voice" {
        Shell::global(cx).update(cx, |s, _| s.store.recording.each_voice = true);
        return;
    }
    if action == "settings-recording" || action == "try" {
        for handle in cx.windows() {
            if let Some(settings) = handle.downcast::<crate::settings::Settings>() {
                let _ = settings.update(cx, |s, _, cx| {
                    if action == "try" {
                        s.start_trial(cx)
                    } else {
                        s.show_recording(cx)
                    }
                });
            }
        }
        return;
    }
    if action == "quit" {
        cx.quit();
        return;
    }
    // Home during a call: Window › Show Home (`home`), the Dock icon
    // (`dock`), and closing it again (`close-home`).
    if action == "home" {
        #[cfg(target_os = "macos")]
        cx.dispatch_action(&crate::menus::ShowHome);
        #[cfg(not(target_os = "macos"))]
        Shell::global(cx).update(cx, |s, cx| s.show_home(cx));
        return;
    }
    #[cfg(target_os = "macos")]
    if action == "minimize" {
        tracing::info!("minimize: active window {:?}", cx.active_window());
        cx.dispatch_action(&crate::menus::Minimize);
        return;
    }
    #[cfg(target_os = "macos")]
    if action == "dock" {
        crate::menus::reopen(cx);
        return;
    }
    if action == "close-home" {
        for handle in cx.windows() {
            if let Some(home) = handle.downcast::<crate::home::Home>() {
                let _ = home.update(cx, |_, window, _| window.remove_window());
            }
        }
        return;
    }
    let shell = Shell::global(cx);
    if action == "quick" {
        shell.update(cx, |s, cx| s.quick_call(cx));
        return;
    }
    let Some(call) = shell.read(cx).call() else {
        tracing::warn!(%action, "script: no call");
        return;
    };
    call.update(cx, |c: &mut Call, cx| match action {
        "regular" => c.set_mode(Mode::Regular, cx),
        "call-window" => c.show_window(cx),
        "call-home" => c.show_home(cx),
        "minimal" => c.set_mode(Mode::Minimal, cx),
        "leave" => c.leave(cx),
        "mic" => c.toggle_mic(cx),
        "hold" => c.hold_to_talk(true, cx),
        "release" => c.hold_to_talk(false, cx),
        "nudge" => c.talking_while_muted(cx),
        "camera" => c.toggle_camera(cx),
        "share" => c.toggle_share(cx),
        "record" => c.toggle_record(cx),
        "transcribe" => c.toggle_transcribe(cx),
        "ask" => match c.capable(cx).first() {
            Some((identity, ..)) => {
                let identity = identity.clone();
                c.ask_to_transcribe(&identity, cx)
            }
            None => tracing::warn!("script: no other Mac can transcribe"),
        },
        "accept" => c.accept_prompt(cx),
        "decline" => c.decline_prompt(cx),
        // A poke: join its call (this one waits), or not now; and leave
        // the call that waits.
        "poke-join" => c.accept_poke(cx),
        "poke-no" => c.decline_poke(cx),
        "leave-waiting" => c.leave_waiting(cx),
        // Poke the first person who stepped away from this call.
        "poke-away" => {
            let away = c.others.iter().find_map(|m| {
                let m = m.read(cx);
                m.away.then(|| (m.identity.clone(), m.name.clone()))
            });
            match away {
                Some((identity, name)) => {
                    c.poke_someone(crate::call::principal_of(&identity), &name, cx)
                }
                None => tracing::warn!("script: nobody is away"),
            }
        }
        "invite" => c.invite(cx),
        "devices" => c.open_devices(cx),
        "transcript-window" => {
            let open = !c.transcript_open;
            c.set_transcript_open(open, cx)
        }
        // Records Cubie's own screen pattern: only with CUBIE_FAKE_SCREEN.
        "record-screen" => {
            if std::env::var_os("CUBIE_FAKE_SCREEN").is_some() {
                let preset = cubie_core::ScreenSharePreset::PRESETS[1];
                c.record_screen(cubie_core::SourceId::Display(0), preset, cx)
            } else {
                tracing::warn!("script: record-screen needs CUBIE_FAKE_SCREEN");
            }
        }
        "stop-share" => {
            if c.sharing.is_some() {
                c.toggle_share(cx)
            }
        }
        "fullscreen" => match c.screens.first().map(|s| s.read(cx).key.clone()) {
            Some(key) if c.is_fullscreen(&key) => c.close_fullscreen(&key, cx),
            Some(key) => c.open_fullscreen(key, None, cx),
            None => tracing::warn!("script: nobody is sharing"),
        },
        other => tracing::warn!(action = other, "script: unknown action"),
    });
}
