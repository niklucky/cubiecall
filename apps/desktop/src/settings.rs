//! Settings (⌘, or the gear on Home), in two tabs.
//!
//! - **Transcription**: the language spoken and the model, plus whether the
//!   transcript window opens by itself and whether this Mac starts when
//!   asked. Models download only when chosen, to Application Support, and can
//!   be removed again. "Try it" runs the model on your microphone.
//! - **Recording**: what Record offers first, each voice in its own file too,
//!   and the folder.
//! - **Summaries**: the language model that summarizes calls (Claude,
//!   OpenAI, DeepSeek, GLM, a local server, or any other OpenAI-compatible
//!   one), its model, API key (kept in the Keychain) and address, and the
//!   user's own instructions. Test sends a one-word request.

use std::collections::{HashMap, HashSet};

use cubie_core::summarize::{self, Endpoint, Listed, PROVIDERS, Provider};
use cubie_core::trial::{self, Trial, TrialEvent};
use cubie_core::{ModelInfo, catalog};
use gpui::prelude::*;
use gpui::{
    App, Bounds, Context, Div, Entity, FontWeight, KeyBinding, PathPromptOptions, Stateful,
    Subscription, Task, TitlebarOptions, Window, WindowBounds, WindowOptions, actions, div, px,
    rgb, size,
};

use crate::Shell;
use crate::assets::Icon;
use crate::models::{Models, State};
use crate::store;
use crate::summaries::Summaries;
use crate::text_input::{InputEvent, TextInput};
use crate::theme::{ACCENT, BG, FIELD, LINE, RAISED, RAISED_2, TEXT, TEXT_DIM, TEXT_FAINT, white};
use crate::ui::{Kind, button};

actions!(settings, [OpenSettings]);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new(primary!(","), OpenSettings, None)]);
    cx.on_action(|_: &OpenSettings, cx| open(cx));
}

/// Open Settings, or bring it to the front.
pub fn open(cx: &mut App) {
    open_at(None, cx);
}

/// Open Settings on its Summaries tab.
pub fn open_summaries(cx: &mut App) {
    open_at(Some(Tab::Summaries), cx);
}

fn open_at(tab: Option<Tab>, cx: &mut App) {
    for handle in cx.windows() {
        if let Some(existing) = handle.downcast::<Settings>() {
            let _ = existing.update(cx, |settings, window, cx| {
                if let Some(tab) = tab {
                    settings.tab = tab;
                    cx.notify();
                }
                window.activate_window()
            });
            return;
        }
    }
    let bounds = Bounds::centered(None, size(px(560.0), px(600.0)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some("Settings".into()),
            appears_transparent: crate::ui::SEE_THROUGH_TITLEBAR,
            ..Default::default()
        }),
        window_min_size: Some(size(px(480.0), px(420.0))),
        ..Default::default()
    };
    let _ = cx
        .open_window(options, |_, cx| {
            cx.new(|cx| {
                let mut settings = Settings::new(cx);
                if let Some(tab) = tab {
                    settings.tab = tab;
                }
                settings
            })
        })
        .inspect_err(|e| tracing::warn!("open settings: {e:#}"));
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Transcription,
    Recording,
    Call,
    Summaries,
}

/// Test, on a model's row.
enum Check {
    Checking,
    Works,
    Failed(String),
}

/// The Summaries tab: its fields, and what it's waiting for.
struct SummaryFields {
    /// Adding a model under this provider.
    adding: Option<&'static str>,
    new_model: Entity<TextInput>,
    /// Each provider's key field, made when first shown.
    keys: HashMap<&'static str, Entity<TextInput>>,
    key_error: Option<(&'static str, String)>,
    /// Other's address.
    url: Entity<TextInput>,
    instructions: Entity<TextInput>,
    /// Each provider's models, as it lists them: asked once when the tab
    /// shows, to know what each model takes and which are gone.
    listed: HashMap<&'static str, Result<Vec<Listed>, String>>,
    listing: HashSet<&'static str>,
    asked: HashSet<&'static str>,
    /// "List all models…" was pressed: all of them are offered.
    show_all: HashSet<&'static str>,
    checks: HashMap<u64, Check>,
    _work: HashMap<String, Task<()>>,
    _keys: Vec<Subscription>,
}

/// "Try it with your voice".
enum Try {
    Idle,
    Starting,
    Listening,
    Failed(String),
}

pub struct Settings {
    shell: Entity<Shell>,
    models: Entity<Models>,
    tab: Tab,
    try_state: Try,
    trial: Option<Trial>,
    /// What you said in the try: id, text, final.
    tried: Vec<(u64, String, bool)>,
    _trial_task: Option<Task<()>>,
    _subscriptions: [Subscription; 5],
    fields: SummaryFields,
}

impl Settings {
    fn new(cx: &mut Context<Self>) -> Self {
        let shell = Shell::global(cx);
        let models = Models::global(cx);
        let fields = {
            let s = &shell.read(cx).store.summaries;
            let url = s
                .connected("custom")
                .map(|p| p.base_url.clone())
                .unwrap_or_default();
            let instructions = s.instructions.clone();
            SummaryFields {
                adding: None,
                new_model: cx.new(|cx| TextInput::new("", "Model name", cx).with_max_len(120)),
                keys: HashMap::new(),
                key_error: None,
                url: cx.new(|cx| {
                    TextInput::new(url, "https://openrouter.ai/api/v1", cx).with_max_len(300)
                }),
                instructions: cx.new(|cx| {
                    TextInput::new(
                        instructions,
                        "Anything else: \"keep it short\", \"write in English\"…",
                        cx,
                    )
                    .with_max_len(500)
                }),
                listed: HashMap::new(),
                listing: HashSet::new(),
                asked: HashSet::new(),
                show_all: HashSet::new(),
                checks: HashMap::new(),
                _work: HashMap::new(),
                _keys: Vec::new(),
            }
        };
        let subscriptions = [
            cx.observe(&shell, |_, _, cx| cx.notify()),
            cx.observe(&models, |_, _, cx| cx.notify()),
            cx.subscribe(&fields.new_model, |this, _, event, cx| match event {
                InputEvent::Submit => this.add_model(cx),
                InputEvent::Cancel => {
                    this.fields.adding = None;
                    cx.notify();
                }
                // What's typed narrows the list.
                InputEvent::Changed => cx.notify(),
            }),
            cx.subscribe(&fields.url, |this, input, event, cx| {
                let Some(custom) = summarize::provider("custom") else {
                    return;
                };
                match event {
                    // A draft while it's typed: nothing goes to it, and
                    // summaries keep the address before, until Enter, Test,
                    // Save key or List all models takes it.
                    InputEvent::Changed => cx.notify(),
                    InputEvent::Submit => {
                        this.commit_url(cx);
                        this.list_models(custom, false, cx);
                    }
                    InputEvent::Cancel => {
                        let url = this
                            .shell
                            .read(cx)
                            .store
                            .summaries
                            .connected("custom")
                            .map(|p| p.base_url.clone())
                            .unwrap_or_default();
                        input.update(cx, |i, cx| i.set_text(url, cx));
                    }
                }
            }),
            cx.subscribe(&fields.instructions, |this, input, event, cx| {
                if let InputEvent::Changed = event {
                    let text = input.read(cx).text().to_owned();
                    this.edit_summaries(cx, |s| s.instructions = text);
                }
            }),
        ];
        Self {
            fields,
            shell,
            models,
            tab: Tab::Transcription,
            try_state: Try::Idle,
            trial: None,
            tried: Vec::new(),
            _trial_task: None,
            _subscriptions: subscriptions,
        }
    }

    /// Snapshot tests: the Recording tab.
    #[cfg(feature = "snapshot")]
    pub fn show_recording(&mut self, cx: &mut Context<Self>) {
        self.tab = Tab::Recording;
        cx.notify();
    }

    /// Run the model on your microphone until Stop (30 s at most).
    pub fn start_trial(&mut self, cx: &mut Context<Self>) {
        if self.trial.is_some() {
            return;
        }
        let settings = self.shell.read(cx).store.transcription.clone();
        let trial = trial::start(settings.model(), store::models_dir(), settings.language);
        let events = trial.events.clone();
        self.trial = Some(trial);
        self.tried.clear();
        self.try_state = Try::Starting;
        self._trial_task = Some(cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                let done = matches!(event, TrialEvent::Done | TrialEvent::Failed(_));
                let alive = this.update(cx, |this, cx| {
                    match event {
                        TrialEvent::Listening => this.try_state = Try::Listening,
                        TrialEvent::Line(line) => {
                            if line.done {
                                tracing::debug!(text = %line.text, "tried");
                            }
                            let at = this.tried.iter().position(|(id, ..)| *id == line.id);
                            match (at, line.text.is_empty()) {
                                (Some(at), true) => {
                                    this.tried.remove(at);
                                }
                                (Some(at), false) => {
                                    this.tried[at] = (line.id, line.text, line.done)
                                }
                                (None, false) => this.tried.push((line.id, line.text, line.done)),
                                (None, true) => {}
                            }
                        }
                        TrialEvent::Done => {
                            this.trial = None;
                            this.try_state = Try::Idle;
                        }
                        TrialEvent::Failed(e) => {
                            this.trial = None;
                            this.try_state = Try::Failed(e);
                        }
                    }
                    cx.notify();
                });
                if done || alive.is_err() {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn stop_trial(&mut self, cx: &mut Context<Self>) {
        if let Some(trial) = &self.trial {
            trial.stop();
        }
        cx.notify();
    }

    fn set_recording(&self, cx: &mut Context<Self>, f: impl FnOnce(&mut store::RecordingSettings)) {
        self.shell.update(cx, |shell, cx| {
            f(&mut shell.store.recording);
            shell.store.save();
            cx.notify();
        });
    }

    fn set_call(&self, cx: &mut Context<Self>, f: impl FnOnce(&mut store::CallSettings)) {
        self.shell.update(cx, |shell, cx| {
            f(&mut shell.store.call);
            shell.store.save();
            cx.notify();
        });
    }

    /// The Summaries tab (snapshot tests).
    #[cfg(feature = "snapshot")]
    pub fn show_summaries(&mut self, cx: &mut Context<Self>) {
        self.tab = Tab::Summaries;
        cx.notify();
    }

    /// Snapshot tests: Add model under the first provider connected.
    #[cfg(feature = "snapshot")]
    pub fn show_adding(&mut self, cx: &mut Context<Self>) {
        self.tab = Tab::Summaries;
        let first = self
            .shell
            .read(cx)
            .store
            .summaries
            .providers
            .first()
            .cloned();
        if let Some(provider) = first.and_then(|p| summarize::provider(&p.id)) {
            self.start_adding(provider, cx);
        }
    }

    /// Snapshot tests: List all models while adding, with `typed` in the
    /// field if given.
    #[cfg(feature = "snapshot")]
    pub fn show_listing(&mut self, typed: Option<&str>, cx: &mut Context<Self>) {
        let Some(provider) = self.fields.adding.and_then(summarize::provider) else {
            return;
        };
        self.list_models(provider, true, cx);
        if let Some(typed) = typed {
            self.fields
                .new_model
                .update(cx, |i, cx| i.set_text(typed, cx));
        }
        cx.notify();
    }

    /// The Call tab (snapshot tests).
    #[cfg(feature = "snapshot")]
    pub fn show_call(&mut self, cx: &mut Context<Self>) {
        self.tab = Tab::Call;
        cx.notify();
    }

    fn set(&self, cx: &mut Context<Self>, f: impl FnOnce(&mut store::TranscriptionSettings)) {
        self.shell.update(cx, |shell, cx| {
            f(&mut shell.store.transcription);
            shell.store.save();
            cx.notify();
        });
    }

    fn language_chip(
        &self,
        code: Option<&'static str>,
        label: &'static str,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let selected = self.shell.read(cx).store.transcription.language.as_deref() == code;
        div()
            .id(code.unwrap_or("auto"))
            .h(px(26.0))
            .px(px(10.0))
            .flex()
            .items_center()
            .rounded_full()
            .text_size(px(12.0))
            .cursor_pointer()
            .bg(if selected { rgb(TEXT) } else { rgb(RAISED) })
            .text_color(if selected { rgb(BG) } else { rgb(TEXT) })
            .hover(|s| s.opacity(0.88))
            .child(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.set(cx, |t| {
                    t.language = code.map(str::to_owned);
                    // A model that doesn't know the language gives way.
                    if let (Some(code), Some(model)) =
                        (code, t.model.as_deref().and_then(catalog::model))
                        && !model.languages.contains(&code)
                    {
                        t.model = None;
                    }
                });
            }))
    }

    fn model_row(&self, info: &'static ModelInfo, cx: &mut Context<Self>) -> Stateful<Div> {
        let settings = &self.shell.read(cx).store.transcription;
        let selected = settings.model().id == info.id;
        let speaks = settings
            .language
            .as_deref()
            .is_none_or(|l| info.languages.contains(&l));
        let state = self.models.read(cx).state(info);
        let models = self.models.clone();
        let action = match &state {
            State::Ready => button(
                gpui::ElementId::Name(format!("remove-{}", info.id).into()),
                "Remove",
                Some(Icon::Trash),
                Kind::Secondary,
                true,
            )
            .on_click(move |_, _, cx| models.update(cx, |m, cx| m.remove(info, cx)))
            .into_any_element(),
            State::Downloading { .. } => button(
                gpui::ElementId::Name(format!("cancel-{}", info.id).into()),
                "Cancel",
                None,
                Kind::Secondary,
                true,
            )
            .on_click(move |_, _, cx| models.update(cx, |m, cx| m.cancel(info, cx)))
            .into_any_element(),
            State::Missing | State::Failed(_) => button(
                gpui::ElementId::Name(format!("download-{}", info.id).into()),
                format!("Download · {}", store::file_size(info.bytes)),
                Some(Icon::Download),
                Kind::Secondary,
                true,
            )
            .on_click(move |_, _, cx| models.update(cx, |m, cx| m.fetch(info, cx)))
            .into_any_element(),
        };
        let detail = match &state {
            State::Ready => format!("On {}", crate::ui::THIS_COMPUTER),
            State::Downloading { done, total } => format!(
                "Downloading · {}%",
                if *total > 0 { done * 100 / total } else { 0 }
            ),
            State::Missing => "Not downloaded".to_owned(),
            State::Failed(e) => format!("Download failed: {e}"),
        };
        div()
            .id(info.id)
            .flex()
            .items_center()
            .gap(px(12.0))
            .p(px(12.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(if selected { rgb(ACCENT) } else { rgb(LINE) })
            .bg(if selected { rgb(RAISED) } else { rgb(BG) })
            .when(!speaks, |el| el.opacity(0.45))
            .when(speaks, |el| {
                el.cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set(cx, |t| t.model = Some(info.id.to_owned()));
                    }))
            })
            .child(
                div()
                    .size(px(16.0))
                    .flex_none()
                    .rounded_full()
                    .border_2()
                    .border_color(if selected {
                        rgb(ACCENT)
                    } else {
                        rgb(TEXT_FAINT)
                    })
                    .when(selected, |el| {
                        el.flex()
                            .items_center()
                            .justify_center()
                            .child(div().size(px(6.0)).rounded_full().bg(rgb(ACCENT)))
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .flex()
                            .gap(px(6.0))
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(info.name))
                            .child(
                                div()
                                    .text_color(rgb(TEXT_FAINT))
                                    .child(format!("by {}", info.by)),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(rgb(TEXT_DIM))
                            .child(info.about),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(match state {
                                State::Failed(_) => rgb(0xff8a80),
                                _ => rgb(TEXT_FAINT),
                            })
                            .child(detail),
                    ),
            )
            .child(action)
    }
}

fn heading(text: &'static str) -> Div {
    div()
        .mt(px(22.0))
        .mb(px(8.0))
        .text_size(px(12.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(TEXT_DIM))
        .child(text)
}

impl Render for Settings {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = |id: &'static str, this: Tab, label: &'static str, cx: &mut Context<Self>| {
            let on = self.tab == this;
            div()
                .id(id)
                .h(px(26.0))
                .px(px(12.0))
                .flex()
                .items_center()
                .rounded(px(7.0))
                .cursor_pointer()
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .bg(if on { rgb(RAISED_2) } else { white(0.0).into() })
                .text_color(if on { rgb(TEXT) } else { rgb(TEXT_DIM) })
                .hover(|s| s.text_color(rgb(TEXT)))
                .child(label)
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.tab = this;
                    cx.notify();
                }))
        };
        let tabs = div()
            .flex_none()
            .h(px(52.0))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(4.0))
            .border_b_1()
            .border_color(rgb(LINE))
            .child(tab(
                "tab-transcription",
                Tab::Transcription,
                "Transcription",
                cx,
            ))
            .when(crate::call::RECORDS_HERE, |el| {
                el.child(tab("tab-recording", Tab::Recording, "Recording", cx))
            })
            .child(tab("tab-call", Tab::Call, "Call", cx))
            .child(tab("tab-summaries", Tab::Summaries, "Summaries", cx));
        let body = match self.tab {
            Tab::Transcription => self.transcription_pane(cx),
            Tab::Recording => self.recording_pane(cx),
            Tab::Call => self.call_pane(cx),
            Tab::Summaries => self.summaries_pane(cx),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .text_size(px(13.0))
            .child(tabs)
            .child(
                div()
                    .id("settings-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(body),
            )
    }
}

impl Settings {
    fn transcription_pane(&mut self, cx: &mut Context<Self>) -> Div {
        let settings = self.shell.read(cx).store.transcription.clone();
        let mut languages = vec![self.language_chip(None, "Auto-detect", cx)];
        for (code, name) in catalog::LANGUAGES {
            languages.push(self.language_chip(Some(code), name, cx));
        }
        let rows: Vec<_> = catalog::MODELS
            .iter()
            .map(|m| self.model_row(m, cx))
            .collect();
        let open_by_itself = !settings.keep_window_closed;
        let accept_asks = settings.accept_asks;
        let credits = catalog::MODELS
            .iter()
            .copied()
            .chain([&catalog::VAD])
            .map(|m| format!("{} by {} ({})", m.name, m.by, m.license))
            .collect::<Vec<_>>()
            .join(" · ");
        let try_it = self.try_view(cx);
        div().child(
                div()
                    .pt(px(24.0))
                    .px(px(28.0))
                    .pb(px(28.0))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(rgb(TEXT_DIM))
                            .child(
                                "One Mac in a call transcribes everyone, each voice on its own, \
                                 with a model that runs on that Mac. Nothing leaves it but the text.",
                            ),
                    )
                    .child(heading("Language spoken"))
                    .child(div().flex().flex_wrap().gap(px(6.0)).children(languages))
                    .child(
                        div()
                            .mt(px(6.0))
                            .text_size(px(11.5))
                            .text_color(rgb(TEXT_FAINT))
                            .child(
                                "Auto-detect suits calls in several languages. Picking one \
                                 suggests the model that knows it best.",
                            ),
                    )
                    .child(heading("Model"))
                    .child(div().flex().flex_col().gap(px(8.0)).children(rows))
                    .child(heading("Try it with your voice"))
                    .child(try_it)
                    .child(heading("Transcript"))
                    .child(
                        div()
                            .id("open-by-itself")
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .cursor_pointer()
                            .child(toggle(open_by_itself))
                            .child("Open the transcript window when a transcript starts")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set(cx, |t| t.keep_window_closed = open_by_itself);
                            })),
                    )
                    .child(
                        div()
                            .id("accept-asks")
                            .mt(px(10.0))
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .cursor_pointer()
                            .child(toggle(accept_asks))
                            .child(format!(
                                "Start when someone in the call asks {} to transcribe",
                                crate::ui::THIS_COMPUTER
                            ))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set(cx, |t| t.accept_asks = !accept_asks);
                            })),
                    )
                    .child(
                        div()
                            .mt(px(28.0))
                            .pt(px(12.0))
                            .border_t_1()
                            .border_color(rgb(LINE))
                            .text_size(px(11.0))
                            .text_color(rgb(TEXT_FAINT))
                            .child(format!(
                                "{credits}. Run on {} with transcribe.cpp.",
                                crate::ui::THIS_COMPUTER
                            )),
                    ),
            )
    }
}

impl Settings {
    /// "Speak and see what the model makes of it": a button and what it
    /// heard, drafts in grey.
    fn try_view(&mut self, cx: &mut Context<Self>) -> Div {
        let model = self.shell.read(cx).store.transcription.model();
        let ready = self.models.read(cx).is_ready(model);
        let running = self.trial.is_some();
        let status = match &self.try_state {
            Try::Idle if self.tried.is_empty() => Some(format!(
                "Speak for up to 30 seconds and see what {} makes of it. Nothing is kept.",
                model.name
            )),
            Try::Idle => None,
            Try::Starting => Some(format!("Starting {}…", model.name)),
            Try::Listening if self.tried.is_empty() => Some("Listening. Speak now.".into()),
            Try::Listening => None,
            Try::Failed(e) => Some(e.clone()),
        };
        let failed = matches!(self.try_state, Try::Failed(_));
        let button = if running {
            button("try-stop", "Stop", None, Kind::Secondary, false)
                .on_click(cx.listener(|this, _, _, cx| this.stop_trial(cx)))
        } else if ready {
            button("try-it", "Try it", Some(Icon::Mic), Kind::Primary, false)
                .on_click(cx.listener(|this, _, _, cx| this.start_trial(cx)))
        } else {
            button(
                "try-it",
                format!("Download {} first", model.name),
                None,
                Kind::Secondary,
                false,
            )
            .opacity(0.6)
        };
        let lines: Vec<_> = self
            .tried
            .iter()
            .map(|(_, text, done)| {
                div()
                    .text_color(if *done { rgb(TEXT) } else { rgb(TEXT_DIM) })
                    .child(text.clone())
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(div().flex().child(button))
            .child(
                div()
                    .min_h(px(64.0))
                    .p(px(12.0))
                    .rounded(px(10.0))
                    .bg(rgb(RAISED))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .text_size(px(13.0))
                    .line_height(px(18.0))
                    .children(status.map(|s| {
                        div()
                            .text_size(px(12.0))
                            .text_color(if failed {
                                rgb(0xff8a80)
                            } else {
                                rgb(TEXT_FAINT)
                            })
                            .child(s)
                    }))
                    .children(lines),
            )
    }

    /// The call widget: what it does by itself, each with its switch.
    fn call_pane(&mut self, cx: &mut Context<Self>) -> Div {
        let settings = self.shell.read(cx).store.call.clone();
        let switch = |id: &'static str,
                      on: bool,
                      label: &'static str,
                      note: &'static str,
                      set: fn(&mut store::CallSettings, bool),
                      cx: &mut Context<Self>| {
            div()
                .id(id)
                .py(px(9.0))
                .flex()
                .items_start()
                .gap(px(10.0))
                .cursor_pointer()
                .child(div().pt(px(1.0)).child(toggle(on)))
                .child(
                    div().flex_1().min_w_0().child(label).child(
                        div()
                            .mt(px(2.0))
                            .text_size(px(12.0))
                            .text_color(rgb(TEXT_DIM))
                            .child(note),
                    ),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_call(cx, |c| set(c, !on));
                }))
        };
        let chip = |id: &'static str, label: &'static str, each: bool, cx: &mut Context<Self>| {
            let on = settings.bubble_each == each;
            div()
                .id(id)
                .h(px(26.0))
                .px(px(10.0))
                .flex()
                .items_center()
                .rounded_full()
                .text_size(px(12.0))
                .cursor_pointer()
                .bg(if on { rgb(TEXT) } else { rgb(RAISED) })
                .text_color(if on { rgb(BG) } else { rgb(TEXT) })
                .hover(|s| s.opacity(0.88))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_call(cx, |c| c.bubble_each = each);
                }))
        };
        div().child(
            div()
                .pt(px(16.0))
                .px(px(28.0))
                .pb(px(28.0))
                .flex()
                .flex_col()
                .child(switch(
                    "hold-to-talk",
                    settings.hold_to_talk,
                    "Hold to talk",
                    if cfg!(windows) {
                        "While muted, hold the right Ctrl key, or the mic button, to speak. \
                         Let go and you're muted again."
                    } else {
                        "While muted, hold the right Option key, or the mic button, to speak. \
                         Let go and you're muted again."
                    },
                    |c, on| c.hold_to_talk = on,
                    cx,
                ))
                .child(switch(
                    "muted-beep",
                    settings.muted_beep,
                    "Beep when I talk while muted",
                    "One soft beep with the reminder, at most every 5 minutes.",
                    |c, on| c.muted_beep = on,
                    cx,
                ))
                .child(switch(
                    "caption-line",
                    settings.caption_line,
                    "Caption line by the widget",
                    "The sentence being said, while the call is transcribed.",
                    |c, on| c.caption_line = on,
                    cx,
                ))
                .child(heading("Others' video, in calls of four or more"))
                .child(
                    div()
                        .flex()
                        .gap(px(6.0))
                        .child(chip("video-follow", "Follows the speaker", false, cx))
                        .child(chip("video-each", "A bubble each", true, cx)),
                )
                .child(
                    div()
                        .mt(px(8.0))
                        .text_size(px(12.0))
                        .text_color(rgb(TEXT_DIM))
                        .child(
                            "In a call of two or three, everyone with a camera on has a \
                             bubble. Click a face in the widget to hide or show theirs.",
                        ),
                ),
        )
    }

    fn recording_pane(&mut self, cx: &mut Context<Self>) -> Div {
        let settings = self.shell.read(cx).store.recording.clone();
        let chip = |id: &'static str, label: &'static str, screen: bool, cx: &mut Context<Self>| {
            let on = settings.screen_first == screen;
            div()
                .id(id)
                .h(px(26.0))
                .px(px(10.0))
                .flex()
                .items_center()
                .rounded_full()
                .text_size(px(12.0))
                .cursor_pointer()
                .bg(if on { rgb(TEXT) } else { rgb(RAISED) })
                .text_color(if on { rgb(BG) } else { rgb(TEXT) })
                .hover(|s| s.opacity(0.88))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_recording(cx, |r| r.screen_first = screen);
                }))
        };
        let folder = store::recordings_dir(settings.folder.as_deref());
        let shown = match std::env::var_os("HOME") {
            Some(home) => match folder.strip_prefix(&home) {
                Ok(rest) => format!("~/{}", rest.display()),
                Err(_) => folder.display().to_string(),
            },
            None => folder.display().to_string(),
        };
        let each_voice = settings.each_voice;
        let custom = settings.folder.is_some();
        let reveal = folder.clone();
        div().child(
            div()
                .pt(px(24.0))
                .px(px(28.0))
                .pb(px(28.0))
                .flex()
                .flex_col()
                .child(div().text_size(px(12.5)).text_color(rgb(TEXT_DIM)).child(
                    "Record saves the call on this Mac: everyone's voice, or the voices \
                             and your screen. Everyone in the call sees that it's recorded.",
                ))
                .child(heading("Record offers first"))
                .child(
                    div()
                        .flex()
                        .gap(px(6.0))
                        .child(chip("first-audio", "Audio", false, cx))
                        .child(chip("first-screen", "Audio and screen", true, cx)),
                )
                .child(heading("Each voice"))
                .child(
                    div()
                        .id("each-voice")
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .cursor_pointer()
                        .child(toggle(each_voice))
                        .child("Each voice in its own file too")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_recording(cx, |r| r.each_voice = !each_voice);
                        })),
                )
                .child(
                    div()
                        .mt(px(6.0))
                        .text_size(px(11.5))
                        .text_color(rgb(TEXT_FAINT))
                        .child(
                            "A folder next to the recording, one .m4a per person, each lined up \
                             with the mix: for editing, or a transcript made later.",
                        ),
                )
                .child(heading("Folder"))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(rgb(TEXT_DIM))
                                .child(shown),
                        )
                        .child(
                            button("folder-show", "Show in Finder", None, Kind::Secondary, true)
                                .on_click(move |_, _, _| {
                                    let _ = std::fs::create_dir_all(&reveal);
                                    crate::home::open_file(&reveal)
                                }),
                        )
                        .child(
                            button("folder-change", "Change…", None, Kind::Secondary, true)
                                .on_click(cx.listener(|this, _, _, cx| this.choose_folder(cx))),
                        )
                        .when(custom, |el| {
                            el.child(
                                button("folder-default", "Movies", None, Kind::Secondary, true)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.set_recording(cx, |r| r.folder = None)
                                    })),
                            )
                        }),
                ),
        )
    }

    /// macOS's folder picker; the recordings go there from now on.
    fn choose_folder(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Record here".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await
                && let Some(dir) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| {
                    this.set_recording(cx, |r| r.folder = Some(dir))
                });
            }
        })
        .detach();
    }
}

/// A one-line field, as on Home's dialogs.
fn field(input: &Entity<TextInput>) -> Div {
    div()
        .h(px(32.0))
        .flex_1()
        .min_w_0()
        .px(px(10.0))
        .flex()
        .items_center()
        .rounded(px(8.0))
        .bg(rgb(FIELD))
        .border_1()
        .border_color(rgb(LINE))
        .child(input.clone())
}

fn hint(text: impl Into<gpui::SharedString>) -> Div {
    div()
        .mt(px(6.0))
        .text_size(px(11.5))
        .text_color(rgb(TEXT_FAINT))
        .child(text.into())
}

/// A small choice: on, or not.
fn chip(
    id: impl Into<gpui::ElementId>,
    label: impl Into<gpui::SharedString>,
    on: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(22.0))
        .px(px(8.0))
        .flex()
        .items_center()
        .rounded(px(6.0))
        .text_size(px(11.5))
        .cursor_pointer()
        .bg(if on { rgb(TEXT) } else { rgb(RAISED) })
        .text_color(if on { rgb(BG) } else { rgb(TEXT_DIM) })
        .hover(|s| s.opacity(0.88))
        .child(label.into())
}

const ERROR: u32 = 0xff8a80;

impl Settings {
    fn edit_summaries(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut store::SummarySettings),
    ) {
        self.shell.update(cx, |shell, cx| {
            f(&mut shell.store.summaries);
            shell.save_soon(cx);
            cx.notify();
        });
    }

    /// Connect `provider` and start adding its first model, its usual one
    /// filled in.
    fn connect(&mut self, provider: &'static Provider, cx: &mut Context<Self>) {
        self.edit_summaries(cx, |s| {
            if s.connected(provider.id).is_none() {
                s.providers.push(store::ConnectedProvider {
                    id: provider.id.to_owned(),
                    ..Default::default()
                });
            }
        });
        self.start_adding(provider, cx);
    }

    fn start_adding(&mut self, provider: &'static Provider, cx: &mut Context<Self>) {
        let taken: Vec<String> = self
            .shell
            .read(cx)
            .store
            .summaries
            .connected(provider.id)
            .map(|p| p.models.iter().map(|m| m.model.clone()).collect())
            .unwrap_or_default();
        let first = self
            .suggestions(provider)
            .into_iter()
            .find(|m| !taken.iter().any(|t| t == m))
            .unwrap_or_default();
        self.fields.adding = Some(provider.id);
        self.fields
            .new_model
            .update(cx, |i, cx| i.set_text(first, cx));
        cx.notify();
    }

    fn add_model(&mut self, cx: &mut Context<Self>) {
        let Some(provider) = self.fields.adding else {
            return;
        };
        let model = self.fields.new_model.read(cx).text().trim().to_owned();
        if model.is_empty() {
            return;
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        self.edit_summaries(cx, |s| {
            let next = s
                .providers
                .iter()
                .flat_map(|p| p.models.iter())
                .map(|m| m.id + 1)
                .max()
                .unwrap_or(0)
                .max(now);
            if let Some(p) = s.connected_mut(provider) {
                p.models.push(store::ModelSetup {
                    id: next,
                    model,
                    effort: None,
                });
            }
        });
        self.fields.adding = None;
        cx.notify();
    }

    fn remove_model(&mut self, id: u64, cx: &mut Context<Self>) {
        self.edit_summaries(cx, |s| {
            for p in &mut s.providers {
                p.models.retain(|m| m.id != id);
            }
            if s.summarizer == Some(id) {
                s.summarizer = None;
            }
        });
        self.forget_checks([id]);
        cx.notify();
    }

    /// Forget the provider, its models and its key.
    fn disconnect(&mut self, provider: &'static Provider, cx: &mut Context<Self>) {
        self.forget_checks_of(provider, cx);
        self.edit_summaries(cx, |s| s.providers.retain(|p| p.id != provider.id));
        crate::keys::remove(provider.id);
        Summaries::global(cx).update(cx, |s, cx| s.key_changed(provider.id, None, cx));
        if self.fields.adding == Some(provider.id) {
            self.fields.adding = None;
        }
        self.forget_listed(provider);
        self.fields.show_all.remove(provider.id);
        // Connected again, it starts empty, as the store has it.
        if let Some(input) = self.fields.keys.get(provider.id) {
            input.update(cx, |i, cx| i.set_text("", cx));
        }
        if provider.id == "custom" {
            self.fields.url.update(cx, |i, cx| i.set_text("", cx));
        }
        self.fields.key_error = None;
        cx.notify();
    }

    /// The key field of `provider`, made the first time it's needed.
    fn key_input(
        &mut self,
        provider: &'static Provider,
        cx: &mut Context<Self>,
    ) -> Entity<TextInput> {
        if let Some(input) = self.fields.keys.get(provider.id) {
            return input.clone();
        }
        let input = cx.new(|cx| {
            TextInput::new("", "Paste the API key", cx)
                .with_max_len(400)
                .secret()
        });
        self.fields
            ._keys
            .push(cx.subscribe(&input, move |this, _, event, cx| match event {
                InputEvent::Submit => this.save_key(provider, cx),
                InputEvent::Changed => {
                    this.fields.key_error = None;
                    cx.notify();
                }
                InputEvent::Cancel => {}
            }));
        self.fields.keys.insert(provider.id, input.clone());
        input
    }

    fn save_key(&mut self, provider: &'static Provider, cx: &mut Context<Self>) {
        let Some(input) = self.fields.keys.get(provider.id).cloned() else {
            return;
        };
        let key = input.read(cx).text().trim().to_owned();
        if key.is_empty() {
            return;
        }
        // Other's key is for the address it's saved with, and only that.
        let origin = if provider.id == "custom" {
            self.commit_url(cx);
            let url = self
                .shell
                .read(cx)
                .store
                .summaries
                .connected(provider.id)
                .map(|p| p.base_url.clone())
                .unwrap_or_default();
            let Some(origin) = summarize::origin(&url) else {
                self.fields.key_error = Some((
                    provider.id,
                    "Put in the address first: the key goes only there.".into(),
                ));
                cx.notify();
                return;
            };
            Some(origin)
        } else {
            None
        };
        match crate::keys::save(provider.id, &key, origin.as_deref()) {
            Ok(()) => {
                input.update(cx, |i, cx| i.set_text("", cx));
                self.fields.key_error = None;
                Summaries::global(cx)
                    .update(cx, |s, cx| s.key_changed(provider.id, Some(origin), cx));
                self.forget_listed(provider);
                self.forget_checks_of(provider, cx);
            }
            Err(e) => {
                self.fields.key_error = Some((provider.id, format!("Couldn't save the key: {e}")))
            }
        }
        cx.notify();
    }

    fn remove_key(&mut self, provider: &'static Provider, cx: &mut Context<Self>) {
        crate::keys::remove(provider.id);
        self.forget_listed(provider);
        self.forget_checks_of(provider, cx);
        Summaries::global(cx).update(cx, |s, cx| s.key_changed(provider.id, None, cx));
        cx.notify();
    }

    /// Other's address as typed becomes the one used. What was listed or
    /// tested at the one before is forgotten.
    fn commit_url(&mut self, cx: &mut Context<Self>) {
        let Some(custom) = summarize::provider("custom") else {
            return;
        };
        let text = self.fields.url.read(cx).text().trim().to_owned();
        let s = &self.shell.read(cx).store.summaries;
        if s.connected(custom.id).is_none_or(|p| p.base_url == text) {
            return;
        }
        self.edit_summaries(cx, |s| {
            if let Some(p) = s.connected_mut(custom.id) {
                p.base_url = text;
            }
        });
        self.forget_listed(custom);
        self.forget_checks_of(custom, cx);
    }

    /// What `provider` listed, if it did.
    fn live(&self, provider: &'static Provider) -> Option<&[Listed]> {
        match self.fields.listed.get(provider.id) {
            Some(Ok(listed)) if !listed.is_empty() => Some(listed),
            _ => None,
        }
    }

    /// The provider's usual models, less those it no longer lists.
    fn suggestions(&self, provider: &'static Provider) -> Vec<String> {
        let live = self.live(provider);
        provider
            .models
            .iter()
            .filter(|m| live.is_none_or(|l| summarize::is_listed(l, m)))
            .map(|m| (*m).to_owned())
            .collect()
    }

    /// Ask again next time the tab shows: the key or address changed.
    fn forget_listed(&mut self, provider: &'static Provider) {
        self.fields.listed.remove(provider.id);
        self.fields.asked.remove(provider.id);
        // One on its way answers for the old key or address: drop it.
        self.fields._work.remove(&format!("list-{}", provider.id));
        self.fields.listing.remove(provider.id);
    }

    /// Test results no longer true: the model, its effort, the key or the
    /// address changed. Tests on their way are dropped too.
    fn forget_checks(&mut self, ids: impl IntoIterator<Item = u64>) {
        for id in ids {
            self.fields.checks.remove(&id);
            self.fields._work.remove(&format!("check-{id}"));
        }
    }

    fn forget_checks_of(&mut self, provider: &'static Provider, cx: &mut Context<Self>) {
        let ids: Vec<u64> = self
            .shell
            .read(cx)
            .store
            .summaries
            .connected(provider.id)
            .map(|p| p.models.iter().map(|m| m.id).collect())
            .unwrap_or_default();
        self.forget_checks(ids);
    }

    /// Ask each connected provider for its models, once, where it can be
    /// asked: it has a key (Other: an address).
    fn ask_providers(&mut self, settings: &store::SummarySettings, cx: &mut Context<Self>) {
        for connected in &settings.providers {
            let Some(provider) = summarize::provider(&connected.id) else {
                continue;
            };
            if self.fields.asked.contains(provider.id) {
                continue;
            }
            let ready = if provider.id == "custom" {
                !connected.base_url.trim().is_empty()
            } else {
                provider.local || Summaries::global(cx).update(cx, |s, _| s.has_key(provider.id))
            };
            if ready {
                self.list_models(provider, false, cx);
            }
        }
    }

    /// Ask `provider` for its models; `show` offers all of them for adding.
    /// Only `show` (List all models…) takes Other's address as typed:
    /// asked in the background, it's the one in use.
    fn list_models(&mut self, provider: &'static Provider, show: bool, cx: &mut Context<Self>) {
        if show {
            if provider.id == "custom" {
                self.commit_url(cx);
            }
            self.fields.show_all.insert(provider.id);
            if self.live(provider).is_some() {
                cx.notify();
                return;
            }
        }
        self.fields.asked.insert(provider.id);
        let s = &self.shell.read(cx).store.summaries;
        let base_url = s
            .connected(provider.id)
            .map(|p| p.base_url.trim().to_owned())
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| provider.base_url.to_owned());
        if base_url.is_empty() {
            return;
        }
        let base_url = base_url.trim_end_matches('/').to_owned();
        let endpoint = Endpoint {
            api: provider.api,
            key: crate::summaries::key_to(provider, &base_url),
            base_url,
            model: String::new(),
            effort: None,
        };
        self.fields.listing.insert(provider.id);
        let task = cx.spawn(async move |this, cx| {
            let listed = summarize::models(endpoint)
                .await
                .map_err(|e| format!("{e:#}"));
            let _ = this.update(cx, |this, cx| {
                this.fields.listing.remove(provider.id);
                if let Ok(listed) = &listed {
                    this.fit_efforts(provider, listed, cx);
                }
                this.fields.listed.insert(provider.id, listed);
                cx.notify();
            });
        });
        self.fields
            ._work
            .insert(format!("list-{}", provider.id), task);
        if show {
            cx.notify();
        }
    }

    /// An effort the provider says a model doesn't take goes back to its
    /// default, so summaries don't fail over it.
    fn fit_efforts(
        &mut self,
        provider: &'static Provider,
        listed: &[Listed],
        cx: &mut Context<Self>,
    ) {
        let s = &self.shell.read(cx).store.summaries;
        let wrong: Vec<u64> = s
            .connected(provider.id)
            .into_iter()
            .flat_map(|p| p.models.iter())
            .filter(|m| {
                let said =
                    summarize::find_listed(listed, &m.model).and_then(|l| l.efforts.as_ref());
                matches!((&m.effort, said), (Some(e), Some(takes)) if !takes.contains(e))
            })
            .map(|m| m.id)
            .collect();
        if wrong.is_empty() {
            return;
        }
        self.edit_summaries(cx, |s| {
            for id in &wrong {
                if let Some(m) = s.model_mut(*id) {
                    m.effort = None;
                }
            }
        });
        self.forget_checks(wrong);
    }

    /// Put `model` in place of the one `id` names, which its provider no
    /// longer lists; its effort stays if the new one takes it.
    fn replace_model(
        &mut self,
        provider: &'static Provider,
        id: u64,
        model: String,
        cx: &mut Context<Self>,
    ) {
        let takes = provider.efforts_for(&model, self.live(provider));
        self.edit_summaries(cx, |s| {
            if let Some(m) = s.model_mut(id) {
                m.model = model;
                if m.effort.as_ref().is_some_and(|e| !takes.contains(e)) {
                    m.effort = None;
                }
            }
        });
        self.forget_checks([id]);
        cx.notify();
    }

    fn check(&mut self, id: u64, cx: &mut Context<Self>) {
        let custom =
            |s: &store::SummarySettings| s.chosen(id).is_some_and(|c| c.provider.id == "custom");
        if custom(&self.shell.read(cx).store.summaries) {
            self.commit_url(cx);
        }
        let Some(chosen) = self.shell.read(cx).store.summaries.chosen(id) else {
            return;
        };
        let endpoint = crate::summaries::endpoint_of(&chosen);
        self.fields.checks.insert(id, Check::Checking);
        let task = cx.spawn(async move |this, cx| {
            let result = summarize::check(endpoint).await;
            let _ = this.update(cx, |this, cx| {
                this.fields.checks.insert(
                    id,
                    match result {
                        Ok(()) => Check::Works,
                        Err(e) => Check::Failed(format!("{e:#}")),
                    },
                );
                cx.notify();
            });
        });
        self.fields._work.insert(format!("check-{id}"), task);
        cx.notify();
    }

    fn summaries_pane(&mut self, cx: &mut Context<Self>) -> Div {
        let settings = self.shell.read(cx).store.summaries.clone();
        let summarizer = settings.summarizer_id();
        self.ask_providers(&settings, cx);
        let mut pane = div()
            .pt(px(24.0))
            .px(px(28.0))
            .pb(px(28.0))
            .flex()
            .flex_col()
            .child(div().text_size(px(12.5)).text_color(rgb(TEXT_DIM)).child(
                "After a call, Summary on Home has a language model write up what was said: \
                 decisions, action items, who said what. The transcript goes from this \
                 computer straight to the provider, with your own key.",
            ))
            .child(heading("Models"));
        if settings.providers.is_empty() {
            pane = pane.child(hint("Connect a provider below, then pick its models."));
        } else {
            pane = pane.child(
                div()
                    .mb(px(8.0))
                    .text_size(px(11.5))
                    .text_color(rgb(TEXT_FAINT))
                    .child("The model marked ● writes the summaries."),
            );
        }
        for connected in &settings.providers {
            let Some(provider) = summarize::provider(&connected.id) else {
                continue;
            };
            let card = self.provider_card(provider, connected, summarizer, cx);
            pane = pane.child(card);
        }
        let more: Vec<_> = PROVIDERS
            .iter()
            .filter(|p| settings.connected(p.id).is_none())
            .map(|p| {
                div()
                    .id(gpui::ElementId::Name(format!("connect-{}", p.id).into()))
                    .h(px(26.0))
                    .px(px(10.0))
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .rounded_full()
                    .text_size(px(12.0))
                    .cursor_pointer()
                    .bg(rgb(RAISED))
                    .text_color(rgb(TEXT))
                    .hover(|s| s.opacity(0.88))
                    .child(crate::ui::icon(Icon::Plus, 12.0, rgb(TEXT_DIM)))
                    .child(p.name)
                    .on_click(cx.listener(move |this, _, _, cx| this.connect(p, cx)))
            })
            .collect();
        if !more.is_empty() {
            pane = pane
                .child(heading("Connect a provider"))
                .child(div().flex().flex_wrap().gap(px(6.0)).children(more));
        }
        pane = pane
            .child(heading("Your instructions"))
            .child(div().flex().child(field(&self.fields.instructions)))
            .child(hint("Added to what the model is asked for every summary."));
        div().child(pane)
    }

    /// A connected provider: its key (or address) and its models.
    fn provider_card(
        &mut self,
        provider: &'static Provider,
        connected: &store::ConnectedProvider,
        summarizer: Option<u64>,
        cx: &mut Context<Self>,
    ) -> Div {
        let saved = Summaries::global(cx).update(cx, |s, _| s.key_saved(provider.id));
        let has_key = saved.is_some();
        // Other's key, saved for another address than the one now set.
        let elsewhere = saved
            .filter(|_| provider.id == "custom")
            .map(Option::unwrap_or_default)
            .filter(|o| summarize::origin(&connected.base_url).as_deref() != Some(o.as_str()));
        // Other's address as typed, not yet used: Enter (or Test) uses it.
        let draft = provider.id == "custom"
            && self.fields.url.read(cx).text().trim() != connected.base_url.trim();
        let mut card = div()
            .mb(px(10.0))
            .p(px(12.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(rgb(LINE))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(provider.name),
                    )
                    .when(has_key, |el| {
                        el.child(div().text_size(px(11.5)).text_color(rgb(TEXT_FAINT)).child(
                            if cfg!(windows) {
                                "Key in Credential Manager"
                            } else {
                                "Key in the Keychain"
                            },
                        ))
                        .child(
                            button(
                                gpui::ElementId::Name(format!("key-remove-{}", provider.id).into()),
                                "Remove key",
                                None,
                                Kind::Secondary,
                                true,
                            )
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.remove_key(provider, cx)),
                            ),
                        )
                    })
                    .child(
                        button(
                            gpui::ElementId::Name(format!("disconnect-{}", provider.id).into()),
                            "Disconnect",
                            None,
                            Kind::Secondary,
                            true,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.disconnect(provider, cx))),
                    ),
            );

        if provider.id == "custom" {
            card = card
                .child(div().flex().child(field(&self.fields.url)))
                .child(hint(if draft {
                    "Press Enter to use this address: until then summaries go to the one before."
                } else {
                    "Any OpenAI-compatible API, up to its version: OpenRouter's is shown."
                }));
        }
        if let Some(origin) = &elsewhere {
            card = card.child(
                hint(if origin.is_empty() {
                    "Save the key again to use it at this address.".to_owned()
                } else {
                    format!("The key is for {origin}: save it again to use it at this address.")
                })
                .mt_0(),
            );
        }
        if !provider.local && (!has_key || elsewhere.is_some()) {
            let input = self.key_input(provider, cx);
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(field(&input))
                    .child(
                        button(
                            gpui::ElementId::Name(format!("key-save-{}", provider.id).into()),
                            "Save key",
                            None,
                            Kind::Primary,
                            false,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.save_key(provider, cx))),
                    ),
            );
            match &self.fields.key_error {
                Some((id, e)) if *id == provider.id => {
                    card = card.child(hint(e.clone()).mt_0().text_color(rgb(ERROR)))
                }
                _ if !provider.keys_at.is_empty() => {
                    let at = provider.keys_at;
                    card = card.child(
                        div()
                            .id(gpui::ElementId::Name(
                                format!("keys-at-{}", provider.id).into(),
                            ))
                            .text_size(px(11.5))
                            .text_color(rgb(ACCENT))
                            .cursor_pointer()
                            .child("Get an API key ↗")
                            .on_click(move |_, _, cx| cx.open_url(at)),
                    )
                }
                _ => {}
            }
        }

        let taken: Vec<String> = connected.models.iter().map(|m| m.model.clone()).collect();
        for m in &connected.models {
            // Gone from the provider's list, and what could take its place.
            let gone = self
                .live(provider)
                .filter(|l| !summarize::is_listed(l, &m.model))
                .map(|l| provider.successor(&m.model, l, &taken));
            card = card.child(self.llm_row(provider, m, summarizer == Some(m.id), gone, cx));
        }

        if self.fields.adding == Some(provider.id) {
            card = card.child(self.adding_row(provider, connected, cx));
        } else {
            card = card.child(
                div().flex().child(
                    button(
                        gpui::ElementId::Name(format!("add-model-{}", provider.id).into()),
                        "Add model",
                        Some(Icon::Plus),
                        Kind::Secondary,
                        true,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.start_adding(provider, cx))),
                ),
            );
        }
        card
    }

    /// One model: whether it writes summaries, its effort, Test, remove.
    fn llm_row(
        &mut self,
        provider: &'static Provider,
        m: &store::ModelSetup,
        summarizes: bool,
        gone: Option<Option<String>>,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = m.id;
        let radio = div()
            .size(px(16.0))
            .flex_none()
            .rounded_full()
            .border_2()
            .border_color(if summarizes {
                rgb(ACCENT)
            } else {
                rgb(TEXT_FAINT)
            })
            .when(summarizes, |el| {
                el.flex()
                    .items_center()
                    .justify_center()
                    .child(div().size(px(6.0)).rounded_full().bg(rgb(ACCENT)))
            });
        let checking = matches!(self.fields.checks.get(&id), Some(Check::Checking));
        let top = div()
            .flex()
            .items_center()
            .gap(px(10.0))
            .child(
                div()
                    .id(("summarizer", id as usize))
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .cursor_pointer()
                    .child(radio)
                    .child(div().min_w_0().truncate().child(m.model.clone()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.edit_summaries(cx, |s| s.summarizer = Some(id));
                    })),
            )
            .child(if checking {
                crate::ui::dimmed_button(
                    ("test", id as usize),
                    "Testing…",
                    None,
                    Kind::Secondary,
                    true,
                )
            } else {
                button(("test", id as usize), "Test", None, Kind::Secondary, true)
                    .on_click(cx.listener(move |this, _, _, cx| this.check(id, cx)))
            })
            .child(
                crate::ui::icon_button(("remove-model", id as usize), Icon::Trash, 24.0)
                    .on_click(cx.listener(move |this, _, _, cx| this.remove_model(id, cx))),
            );
        let mut row = div()
            .p(px(8.0))
            .rounded(px(8.0))
            .bg(if summarizes { rgb(RAISED) } else { rgb(BG) })
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(top);
        if let Some(successor) = gone {
            let mut note = div()
                .pl(px(26.0))
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(rgb(ERROR))
                        .child(format!("{} no longer offers this model.", provider.name)),
                );
            if let Some(next) = successor {
                note = note.child(
                    button(
                        ("replace-model", id as usize),
                        format!("Use {next}"),
                        None,
                        Kind::Secondary,
                        true,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.replace_model(provider, id, next.clone(), cx)
                    })),
                );
            }
            row = row.child(note);
        }
        let takes = provider.efforts_for(&m.model, self.live(provider));
        if !takes.is_empty() {
            let mut efforts = vec![
                chip(
                    ("effort-default", id as usize),
                    "Default",
                    m.effort.is_none(),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.forget_checks([id]);
                    this.edit_summaries(cx, |s| {
                        if let Some(m) = s.model_mut(id) {
                            m.effort = None;
                        }
                    });
                })),
            ];
            for (ix, effort) in takes.into_iter().enumerate() {
                let on = m.effort.as_ref() == Some(&effort);
                let label = crate::summaries::effort_label(&effort).to_owned();
                efforts.push(
                    chip(
                        gpui::ElementId::Name(format!("effort-{id}-{ix}").into()),
                        label,
                        on,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let effort = effort.clone();
                        this.forget_checks([id]);
                        this.edit_summaries(cx, |s| {
                            if let Some(m) = s.model_mut(id) {
                                m.effort = Some(effort);
                            }
                        });
                    })),
                );
            }
            row = row.child(
                div()
                    .pl(px(26.0))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        div()
                            .mr(px(4.0))
                            .text_size(px(11.5))
                            .text_color(rgb(TEXT_FAINT))
                            .child("Effort"),
                    )
                    .children(efforts),
            );
        }
        let status = match self.fields.checks.get(&id) {
            Some(Check::Works) => Some((format!("{} answered.", m.model), false)),
            Some(Check::Failed(e)) => Some((e.clone(), true)),
            _ => None,
        };
        row.children(status.map(|(text, failed)| {
            div()
                .pl(px(26.0))
                .text_size(px(11.5))
                .text_color(if failed { rgb(ERROR) } else { rgb(TEXT_DIM) })
                .child(text)
        }))
    }

    /// Adding a model: its name, typed or picked.
    fn adding_row(
        &mut self,
        provider: &'static Provider,
        connected: &store::ConnectedProvider,
        cx: &mut Context<Self>,
    ) -> Div {
        let typed = self.fields.new_model.read(cx).text().trim().to_owned();
        let show_all = self.fields.show_all.contains(provider.id);
        let mut offered = self.suggestions(provider);
        let mut narrowed = false;
        if let Some(listed) = self.live(provider).filter(|_| show_all) {
            // OpenRouter's `:batch` copies answer later, in bulk: no use here.
            for m in listed.iter().filter(|m| !m.id.ends_with(":batch")) {
                if !offered.contains(&m.id) {
                    offered.push(m.id.clone());
                }
            }
            // Part of a name narrows a long list (OpenRouter's has hundreds);
            // a whole one, as when a chip was picked, doesn't.
            let part = typed.to_lowercase();
            if !part.is_empty() && !offered.contains(&typed) {
                offered.retain(|o| o.to_lowercase().contains(&part));
                narrowed = true;
            }
        }
        offered.retain(|o| !connected.models.iter().any(|m| m.model == *o));
        const SHOWN: usize = 40;
        let hidden = offered.len().saturating_sub(SHOWN);
        let chips: Vec<_> = offered
            .into_iter()
            .take(SHOWN)
            .map(|id| {
                let on = id == typed;
                let picked = id.clone();
                chip(gpui::ElementId::Name(format!("offer-{id}").into()), id, on).on_click(
                    cx.listener(move |this, _, _, cx| {
                        let id = picked.clone();
                        this.fields.new_model.update(cx, |i, cx| i.set_text(id, cx));
                        cx.notify();
                    }),
                )
            })
            .collect();
        let chips_empty = chips.is_empty();
        let listing = show_all && self.fields.listing.contains(provider.id);
        // Until the whole list is on show (not asked, failed, or the address
        // changed), it can be asked for again.
        let on_show = show_all && self.live(provider).is_some();
        let mut adding = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(field(&self.fields.new_model))
                    .child(
                        button("add-model", "Add", None, Kind::Primary, false)
                            .on_click(cx.listener(|this, _, _, cx| this.add_model(cx))),
                    )
                    .child(
                        button("add-cancel", "Cancel", None, Kind::Secondary, false).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.fields.adding = None;
                                cx.notify();
                            }),
                        ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(4.0))
                    .children(chips)
                    .when(!on_show, |el| {
                        el.child(if listing {
                            chip("list-models", "Listing…", false)
                        } else {
                            chip("list-models", "List all models…", false).on_click(cx.listener(
                                move |this, _, _, cx| this.list_models(provider, true, cx),
                            ))
                        })
                    }),
            );
        if hidden > 0 {
            adding = adding.child(
                hint(format!(
                    "{hidden} more: type part of a name to narrow the list."
                ))
                .mt_0(),
            );
        } else if narrowed && chips_empty {
            adding =
                adding.child(hint(format!("{} lists no model like that.", provider.name)).mt_0());
        }
        if let Some(Err(e)) = self.fields.listed.get(provider.id).filter(|_| show_all) {
            adding = adding.child(
                hint(format!("Couldn't list the models: {e}"))
                    .mt_0()
                    .text_color(rgb(ERROR)),
            );
        }
        adding
    }
}

fn toggle(on: bool) -> Div {
    div()
        .w(px(30.0))
        .h(px(18.0))
        .flex_none()
        .p(px(2.0))
        .rounded_full()
        .bg(if on { rgb(ACCENT) } else { rgb(RAISED_2) })
        .flex()
        .when(on, |el| el.justify_end())
        .child(div().size(px(14.0)).rounded_full().bg(white(0.95)))
}
