//! Microphone, speaker and camera: which ones a call uses.
//!
//! Asked before your first call, with your camera and your microphone's
//! level to see that they work, and again when what's connected changes.
//! In a call the same window (⋯ › Microphone and camera, or the call
//! window's settings button) changes them at once. What you choose is kept
//! (`store::DeviceSettings`) and used by every call from then on.

use std::sync::Arc;
use std::time::Duration;

use cubie_core::devices::{self, CameraPreview, Choice, Device, Devices, Lister, MicLevel};
use gpui::prelude::*;
use gpui::{
    App, Bounds, Context, Div, Entity, FontWeight, ObjectFit, SharedString, Subscription, Task,
    TitlebarOptions, WeakEntity, Window, WindowBounds, WindowOptions, div, px, rgb, size,
};

use crate::Shell;
use crate::assets::Icon;
use crate::call::{Call, Camera, RoomRef, Status, Video};
use crate::store::DeviceSettings;
use crate::theme::{ACCENT, BG, SPEAKING, STAGE, TEXT, TEXT_DIM, TEXT_FAINT, white};
use crate::ui::{
    Kind, Tone, avatar, button, dimmed_button, icon, round_button, rounded_video, tooltip,
};

const WIDTH: f32 = 440.0;
const HEIGHT: f32 = 740.0;
const PREVIEW_H: f32 = 216.0;
/// How often the window looks for devices that came or went.
const RELIST: Duration = Duration::from_secs(2);
/// How often the meter moves.
const METER: Duration = Duration::from_millis(33);

/// What the window is for.
enum Purpose {
    /// Before a call: Join starts it, if the shell's check `.1` is still
    /// the one under way.
    Join(RoomRef, u64),
    /// In a call: each choice takes effect at once. Weak: the window
    /// closes when the call ends or waits on hold, and keeps nothing of it.
    Call(WeakEntity<Call>),
}

/// Whether to ask before joining: never asked, or what's connected changed
/// since (and there's something to choose). Test instances (`CUBIE_NO_MIC`)
/// are only asked with `CUBIE_ASK_DEVICES` set.
pub fn should_ask(settings: &DeviceSettings, now: &Devices) -> bool {
    if cubie_core::no_mic() && std::env::var_os("CUBIE_ASK_DEVICES").is_none() {
        return false;
    }
    match &settings.seen {
        None => true,
        Some(seen) => *seen != now.fingerprint() && now.any_choice(),
    }
}

/// Before joining `room`: choose, look, then Join.
pub fn open_before_call(room: RoomRef, lister: Option<Arc<Lister>>, attempt: u64, cx: &mut App) {
    open(Purpose::Join(room, attempt), lister, cx);
}

/// The one before a call, if it's open, closes without joining.
pub fn close_before_call(cx: &mut App) {
    cx.defer(|cx| {
        for handle in cx.windows() {
            if let Some(window) = handle.downcast::<DeviceWindow>() {
                let _ = window.update(cx, |this, window, _| {
                    if this.joining() {
                        window.remove_window();
                    }
                });
            }
        }
    });
}

/// During `call`.
pub fn open_in_call(call: Entity<Call>, cx: &mut App) {
    open(Purpose::Call(call.downgrade()), None, cx);
}

/// The window that's open, in front.
pub fn focus(cx: &mut App) {
    cx.defer(|cx| {
        for handle in cx.windows() {
            if let Some(window) = handle.downcast::<DeviceWindow>() {
                let _ = window.update(cx, |_, window, _| window.activate_window());
            }
        }
    });
}

/// Not joining: Home again, unless a call started meanwhile.
fn back_home(cx: &mut App) {
    Shell::global(cx).update(cx, |shell, cx| {
        shell.cancel_join();
        if !shell.in_call() {
            shell.open_home(cx);
        }
    });
}

/// Deferred: it's asked for from inside the shell's update, and the
/// window reads the shell while it's being built.
fn open(purpose: Purpose, lister: Option<Arc<Lister>>, cx: &mut App) {
    cx.defer(move |cx| open_now(purpose, lister, cx));
}

fn open_now(purpose: Purpose, lister: Option<Arc<Lister>>, cx: &mut App) {
    // One at a time: the one open shows itself, unless this one is for
    // another call (or none).
    for handle in cx.windows() {
        if let Some(existing) = handle.downcast::<DeviceWindow>() {
            let same = existing
                .read(cx)
                .is_ok_and(|w| match (&w.purpose, &purpose) {
                    (Purpose::Call(a), Purpose::Call(b)) => a.entity_id() == b.entity_id(),
                    _ => false,
                });
            let _ = existing.update(cx, |_, window, _| {
                if same {
                    window.activate_window();
                } else {
                    window.remove_window();
                }
            });
            if same {
                return;
            }
        }
    }
    let joining = matches!(purpose, Purpose::Join(..));
    let bounds = Bounds::centered(None, size(px(WIDTH), px(HEIGHT)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some(
                if joining {
                    "Before you join"
                } else {
                    "Microphone and camera"
                }
                .into(),
            ),
            appears_transparent: crate::ui::SEE_THROUGH_TITLEBAR,
            ..Default::default()
        }),
        is_resizable: false,
        ..Default::default()
    };
    let opened = cx.open_window(options, |window, cx| {
        cx.new(|cx| DeviceWindow::new(purpose, lister, window, cx))
    });
    if let Err(e) = opened {
        tracing::warn!("open devices window: {e:#}");
        if joining {
            back_home(cx);
        }
    }
}

pub struct DeviceWindow {
    purpose: Purpose,
    lister: Option<Arc<Lister>>,
    /// `None` until the first list is in.
    devices: Option<Devices>,
    choice: Choice,
    /// Before a call: join with the camera on. In one: the call's camera.
    camera_on: bool,
    /// Your camera shown here only (before a call, or in one with the
    /// call's camera off).
    preview: Option<(Video, CameraPreview)>,
    /// A preview turned off and still letting go of the camera.
    releasing: Option<CameraPreview>,
    camera_error: Option<String>,
    meter: Option<MicLevel>,
    level: f32,
    mic_error: Option<String>,
    /// Hears why the preview (or the meter) failed: replaced with it, so
    /// one that's gone can't clear its successor.
    preview_failed: Option<Task<()>>,
    meter_failed: Option<Task<()>>,
    _tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl DeviceWindow {
    fn new(
        purpose: Purpose,
        lister: Option<Arc<Lister>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let choice = Shell::global(cx).read(cx).store.devices.choice();
        let mut subscriptions = Vec::new();
        let camera_on = match &purpose {
            Purpose::Join(..) => {
                // Closed without joining: back to Home (a `--room` launch
                // has none, and no windows would quit the app).
                window.on_window_should_close(cx, |_, cx| {
                    back_home(cx);
                    true
                });
                true
            }
            Purpose::Call(call) => match call.upgrade() {
                Some(call) => {
                    // The call's camera turning on or off changes what's
                    // shown. The call ended or waits on hold: nothing left
                    // to change, and the meter lets go of the microphone.
                    subscriptions.push(cx.observe_in(&call, window, |this, call, window, cx| {
                        let call = call.read(cx);
                        if call.status == Status::Ended || call.away {
                            window.remove_window();
                            return;
                        }
                        let on = call.camera != Camera::Off;
                        if on != this.camera_on {
                            this.camera_on = on;
                            this.show_camera(cx);
                        }
                        cx.notify();
                    }));
                    subscriptions.push(cx.observe_release_in(&call, window, |_, _, window, _| {
                        window.remove_window();
                    }));
                    call.read(cx).camera != Camera::Off
                }
                None => {
                    cx.defer_in(window, |_, window, _| window.remove_window());
                    false
                }
            },
        };
        // In a call, closing it is "Done": what was chosen is kept. Before
        // one, only joining keeps it; cancelled, it's asked again next time.
        subscriptions.push(cx.on_release(|this: &mut Self, cx| {
            if !this.joining() {
                this.keep(cx);
            }
        }));
        let mut this = Self {
            purpose,
            lister,
            devices: None,
            choice,
            camera_on,
            preview: None,
            releasing: None,
            camera_error: None,
            meter: None,
            level: 0.0,
            mic_error: None,
            preview_failed: None,
            meter_failed: None,
            _tasks: Vec::new(),
            _subscriptions: subscriptions,
        };
        this._tasks.push(this.watch_devices(cx));
        this._tasks.push(this.watch_level(cx));
        this.show_camera(cx);
        this.listen(cx);
        this
    }

    fn joining(&self) -> bool {
        matches!(self.purpose, Purpose::Join(..))
    }

    /// Lists now, then every [`RELIST`] while the window is open.
    fn watch_devices(&self, cx: &mut Context<Self>) -> Task<()> {
        let given = self.lister.clone();
        cx.spawn(async move |this, cx| {
            let lister = match given {
                Some(lister) => lister,
                None => {
                    cx.background_spawn(async move { Arc::new(Lister::new()) })
                        .await
                }
            };
            loop {
                let list = {
                    let lister = lister.clone();
                    cx.background_spawn(async move { lister.list() }).await
                };
                let more = this.update(cx, |this, cx| {
                    this.lister.get_or_insert_with(|| lister.clone());
                    if this.devices.as_ref() != Some(&list) {
                        this.devices = Some(list);
                        cx.notify();
                    }
                });
                if more.is_err() {
                    break;
                }
                cx.background_executor().timer(RELIST).await;
            }
        })
    }

    /// Moves the meter while something is heard.
    fn watch_level(&self, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(METER).await;
                let alive = this.update(cx, |this, cx| {
                    let level = this.meter.as_ref().map_or(0.0, MicLevel::level);
                    if (level - this.level).abs() > 0.01 {
                        this.level = level;
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
    }

    /// Your camera, here: the call's when it's on, else a preview of the
    /// one chosen while the switch is on.
    fn show_camera(&mut self, cx: &mut Context<Self>) {
        // The next one opens once this one has let go of its camera.
        let before = self.release_preview();
        self.camera_error = None;
        let calls_own = matches!(&self.purpose, Purpose::Call(_)) && self.camera_on;
        if !self.camera_on || calls_own {
            // Off: it stops now, and whatever opens the camera next waits.
            if let Some(before) = &before {
                before.stop();
            }
            self.releasing = before;
            cx.notify();
            return;
        }
        let (video, sink) = Video::new("device-preview", None, Some(30), cx);
        let (tx, rx) = async_channel::bounded::<String>(1);
        let preview = devices::preview_camera(self.choice.camera.clone(), sink, before, move |e| {
            let _ = tx.try_send(e);
        });
        self.preview_failed = Some(cx.spawn(async move |this, cx| {
            if let Ok(e) = rx.recv().await {
                let _ = this.update(cx, |this, cx| {
                    tracing::warn!("camera preview: {e}");
                    this.camera_error = Some(e);
                    this.preview = None;
                    cx.notify();
                });
            }
        }));
        self.preview = Some((video, preview));
        cx.notify();
    }

    /// The preview shown, or the one still letting go of the camera: for
    /// whatever opens it next to wait on.
    fn release_preview(&mut self) -> Option<CameraPreview> {
        let shown = self.preview.take().map(|(_, preview)| preview);
        let releasing = self.releasing.take();
        // Both: the shown one opened after the other let go.
        shown.or(releasing)
    }

    /// The chosen microphone's level, for the meter.
    fn listen(&mut self, cx: &mut Context<Self>) {
        let before = self.meter.take();
        self.mic_error = None;
        let (tx, rx) = async_channel::bounded::<String>(1);
        self.meter = Some(devices::listen_to_mic(
            self.choice.microphone.clone(),
            before,
            move |e| {
                let _ = tx.try_send(e);
            },
        ));
        self.meter_failed = Some(cx.spawn(async move |this, cx| {
            if let Ok(e) = rx.recv().await {
                let _ = this.update(cx, |this, cx| {
                    tracing::warn!("mic level: {e}");
                    this.mic_error = Some(e);
                    cx.notify();
                });
            }
        }));
    }

    fn choose_microphone(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        if self.choice.microphone == name {
            return;
        }
        self.choice.microphone = name;
        self.listen(cx);
        self.apply_sound(cx);
    }

    fn choose_speaker(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        if self.choice.speaker == name {
            return;
        }
        self.choice.speaker = name;
        self.apply_sound(cx);
    }

    fn choose_camera(&mut self, id: String, cx: &mut Context<Self>) {
        if self.choice.camera.as_ref() == Some(&id) {
            return;
        }
        self.choice.camera = Some(id);
        if let Some(call) = self.call() {
            // The call's camera, if it's on, changes over to the new one.
            devices::choose(self.choice.clone());
            call.update(cx, |c, cx| c.camera_changed(cx));
        }
        self.show_camera(cx);
    }

    /// In a call, the sound changes over now. Before one, nothing changes
    /// until Join: cancelled, the last choice stands.
    fn apply_sound(&mut self, cx: &mut Context<Self>) {
        if let Some(call) = self.call() {
            devices::choose(self.choice.clone());
            call.read(cx).use_chosen_devices();
        }
        cx.notify();
    }

    /// The call this window changes, while it's there.
    fn call(&self) -> Option<Entity<Call>> {
        match &self.purpose {
            Purpose::Call(call) => call.upgrade(),
            Purpose::Join(..) => None,
        }
    }

    fn toggle_camera(&mut self, cx: &mut Context<Self>) {
        match &self.purpose {
            Purpose::Join(..) => {
                self.camera_on = !self.camera_on;
                self.show_camera(cx);
            }
            // The observer above follows what the call does. Turned on,
            // it opens once the preview here has let go of the camera.
            Purpose::Call(call) => {
                let call = call.clone();
                let preview = self.release_preview();
                cx.spawn(async move |_, cx| {
                    if let Some(preview) = preview {
                        cx.background_spawn(async move { preview.wait() }).await;
                    }
                    let _ = call.update(cx, |c, cx| c.toggle_camera(cx));
                })
                .detach();
            }
        }
    }

    /// Remember the choice, and what was connected when it was made.
    fn keep(&mut self, cx: &mut App) {
        let seen = self.devices.as_ref().map(Devices::fingerprint);
        let choice = self.choice.clone();
        devices::choose(choice.clone());
        Shell::global(cx).update(cx, |shell, _| {
            let kept = &mut shell.store.devices;
            kept.microphone = choice.microphone;
            kept.speaker = choice.speaker;
            kept.camera = choice.camera;
            if let Some(seen) = seen {
                kept.seen = Some(seen);
            }
            shell.store.save();
        });
    }

    /// `devices-join`, `devices-cancel` and `devices-camera` in a
    /// snapshot script.
    #[cfg(feature = "snapshot")]
    pub fn scripted(&mut self, action: &str, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            "devices-join" => self.join(window, cx),
            "devices-cancel" => {
                back_home(cx);
                window.remove_window();
            }
            "devices-camera" => self.toggle_camera(cx),
            _ => tracing::warn!(%action, "script: unknown devices action"),
        }
    }

    fn join(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Purpose::Join(room, attempt) = &self.purpose else {
            return;
        };
        // Not before what's connected is known: that's what's remembered.
        if self.devices.is_none() {
            return;
        }
        let (room, attempt) = (room.clone(), *attempt);
        let camera = self.camera_on;
        self.keep(cx);
        // The camera and microphone are the call's from here: it starts
        // once this window has let go of them (the shell stays busy).
        let preview = self.release_preview();
        let meter = self.meter.take();
        let lister = self.lister.clone();
        Shell::global(cx).update(cx, |_, cx| {
            cx.spawn(async move |shell, cx| {
                cx.background_spawn(async move {
                    if let Some(preview) = preview {
                        preview.wait();
                    }
                    if let Some(meter) = meter {
                        meter.wait();
                    }
                })
                .await;
                let _ = shell.update(cx, |shell, cx| {
                    if shell.preflight_is(attempt) {
                        shell.start_call_now(room, Some(camera), lister, cx)
                    }
                });
            })
            .detach();
        });
        window.remove_window();
    }

    fn preview_view(&self, cx: &mut Context<Self>) -> Div {
        let frame = match &self.purpose {
            Purpose::Call(call) if self.camera_on => call.upgrade().and_then(|call| {
                call.read(cx)
                    .me
                    .read(cx)
                    .video
                    .as_ref()
                    .and_then(|v| v.sink.latest())
            }),
            _ => self.preview.as_ref().and_then(|(v, _)| v.sink.latest()),
        };
        let name = Shell::global(cx).read(cx).args.name.clone();
        let caption = if let Some(e) = &self.camera_error {
            Some(e.clone())
        } else if !self.camera_on {
            Some("Your camera is off".to_owned())
        } else if frame.is_none() {
            Some("Starting your camera…".to_owned())
        } else {
            None
        };
        let camera_on = self.camera_on;
        div()
            .relative()
            .w_full()
            .h(px(PREVIEW_H))
            .flex_none()
            .rounded(px(14.0))
            .bg(rgb(STAGE))
            .overflow_hidden()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.0))
            .map(|el| match frame {
                Some(frame) => el.child(div().absolute().inset_0().child(rounded_video(
                    frame,
                    14.0,
                    0.0,
                    ObjectFit::Cover,
                ))),
                None => el.child(avatar(&name, 72.0)).children(caption.map(|c| {
                    div()
                        .px(px(24.0))
                        .text_size(px(12.0))
                        .text_color(rgb(TEXT_DIM))
                        .text_center()
                        .child(c)
                })),
            })
            .child(
                div()
                    .absolute()
                    .bottom(px(12.0))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(
                        round_button(
                            "camera",
                            if camera_on {
                                Icon::Video
                            } else {
                                Icon::VideoOff
                            },
                            38.0,
                            if camera_on { Tone::Plain } else { Tone::Off },
                        )
                        .tooltip(tooltip(if camera_on {
                            "Turn camera off"
                        } else {
                            "Turn camera on"
                        }))
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_camera(cx))),
                    ),
            )
    }
}

/// A list's row: a check by the one in use.
fn row(id: SharedString, label: String, chosen: bool) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .h(px(30.0))
        .px(px(8.0))
        .flex()
        .items_center()
        .gap(px(8.0))
        .rounded(px(7.0))
        .cursor_pointer()
        .hover(|s| s.bg(white(0.06)))
        .child(
            div()
                .size(px(16.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .when(chosen, |el| el.child(icon(Icon::Check, 14.0, rgb(ACCENT)))),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(if chosen { rgb(TEXT) } else { rgb(TEXT_DIM) })
                .when(chosen, |el| el.font_weight(FontWeight::MEDIUM))
                .child(label),
        )
}

fn heading(glyph: Icon, title: &'static str) -> Div {
    div()
        .mt(px(14.0))
        .mb(px(4.0))
        .px(px(8.0))
        .flex()
        .items_center()
        .gap(px(7.0))
        .text_size(px(12.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(TEXT_DIM))
        .child(icon(glyph, 13.0, rgb(TEXT_DIM)))
        .child(title)
}

/// The `at`th device's name, and which of that name it is if it isn't the
/// first: "USB Audio (2)".
fn label(list: &[Device], at: usize) -> String {
    let name = &list[at].name;
    match list[..at].iter().filter(|d| &d.name == name).count() {
        0 => name.clone(),
        before => format!("{name} ({})", before + 1),
    }
}

/// The sound devices with "System default" first.
fn sound_rows(
    kind: &'static str,
    list: &[Device],
    chosen: &Option<String>,
) -> Vec<(SharedString, String, bool, Option<String>)> {
    // A choice that isn't connected now counts as the default.
    let chosen = chosen.as_ref().filter(|c| list.iter().any(|d| &d.id == *c));
    let mut rows = vec![(
        SharedString::from(format!("{kind}-default")),
        "System default".to_owned(),
        chosen.is_none(),
        None,
    )];
    rows.extend(list.iter().enumerate().map(|(i, d)| {
        (
            SharedString::from(format!("{kind}-{i}")),
            label(list, i),
            chosen == Some(&d.id),
            Some(d.id.clone()),
        )
    }));
    rows
}

impl Render for DeviceWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let joining = self.joining();
        let devices = self.devices.clone();
        let preview = self.preview_view(cx);

        let mut list = div().flex().flex_col();
        match &devices {
            None => {
                list = list.child(
                    div()
                        .mt(px(18.0))
                        .px(px(8.0))
                        .text_color(rgb(TEXT_FAINT))
                        .child("Looking for your devices…"),
                );
            }
            Some(d) => {
                if !d.cameras.is_empty() {
                    list = list.child(heading(Icon::Video, "Camera"));
                    // Nothing chosen (or not here): the system's, listed first.
                    let chosen = self
                        .choice
                        .camera
                        .as_ref()
                        .filter(|c| d.cameras.iter().any(|cam| &cam.id == *c))
                        .cloned()
                        .or_else(|| d.cameras.first().map(|c| c.id.clone()));
                    for (i, camera) in d.cameras.iter().enumerate() {
                        let id = camera.id.clone();
                        list =
                            list.child(
                                row(
                                    format!("camera-{i}").into(),
                                    label(&d.cameras, i),
                                    chosen.as_ref() == Some(&camera.id),
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| this.choose_camera(id.clone(), cx),
                                )),
                            );
                    }
                }
                list = list
                    .child(heading(Icon::Mic, "Microphone"))
                    .child(self.meter_view());
                for (id, label, chosen, value) in
                    sound_rows("mic", &d.microphones, &self.choice.microphone)
                {
                    list = list.child(row(id, label, chosen).on_click(cx.listener(
                        move |this, _, _, cx| this.choose_microphone(value.clone(), cx),
                    )));
                }
                list = list.child(heading(Icon::Volume, "Speaker"));
                for (id, label, chosen, value) in
                    sound_rows("speaker", &d.speakers, &self.choice.speaker)
                {
                    list = list.child(row(id, label, chosen).on_click(
                        cx.listener(move |this, _, _, cx| this.choose_speaker(value.clone(), cx)),
                    ));
                }
            }
        }

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .text_size(px(13.0))
            .pt(px(if crate::ui::SEE_THROUGH_TITLEBAR {
                40.0
            } else {
                16.0
            }))
            .child(
                div()
                    .px(px(24.0))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(17.0))
                            .font_weight(FontWeight::BOLD)
                            .child(if joining {
                                "Check your microphone and camera"
                            } else {
                                "Microphone and camera"
                            }),
                    )
                    .child(div().text_color(rgb(TEXT_DIM)).child(if joining {
                        "Choose what Cubie uses. It's kept for your next calls."
                    } else {
                        "Changes apply to the call now."
                    }))
                    .child(div().mt(px(12.0)).child(preview)),
            )
            .child(
                div()
                    .id("devices")
                    .flex_1()
                    .min_h_0()
                    .px(px(16.0))
                    .pb(px(8.0))
                    .overflow_y_scroll()
                    .child(list),
            )
            .child(
                div()
                    .flex_none()
                    .px(px(24.0))
                    .py(px(14.0))
                    .border_t_1()
                    .border_color(white(0.06))
                    .flex()
                    .justify_end()
                    .gap(px(8.0))
                    .when(joining, |el| {
                        el.child(
                            button("cancel", "Cancel", None, Kind::Secondary, false).on_click(
                                cx.listener(|_, _, window, cx| {
                                    back_home(cx);
                                    window.remove_window();
                                }),
                            ),
                        )
                        .child(if self.devices.is_some() {
                            button("join", "Join", Some(Icon::Phone), Kind::Primary, false)
                                .on_click(cx.listener(|this, _, window, cx| this.join(window, cx)))
                        } else {
                            dimmed_button("join", "Join", Some(Icon::Phone), Kind::Primary, false)
                        })
                    })
                    .when(!joining, |el| {
                        el.child(
                            button("done", "Done", None, Kind::Primary, false)
                                .on_click(cx.listener(|_, _, window, _| window.remove_window())),
                        )
                    }),
            )
    }
}

impl DeviceWindow {
    /// How loud the chosen microphone is, or why it can't be heard.
    fn meter_view(&self) -> Div {
        if let Some(e) = &self.mic_error {
            return div()
                .px(px(8.0))
                .mb(px(4.0))
                .text_size(px(12.0))
                .text_color(rgb(TEXT_FAINT))
                .child(e.clone());
        }
        div()
            .mx(px(8.0))
            .mb(px(6.0))
            .flex()
            .items_center()
            .gap(px(10.0))
            .child(
                div()
                    .flex_1()
                    .h(px(5.0))
                    .rounded_full()
                    .bg(white(0.08))
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .w(gpui::relative(self.level.clamp(0.0, 1.0)))
                            .rounded_full()
                            .bg(rgb(SPEAKING)),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(11.0))
                    .text_color(rgb(TEXT_FAINT))
                    .child("Say something"),
            )
    }
}
