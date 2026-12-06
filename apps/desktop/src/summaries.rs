//! Summarizing past calls: one place for the jobs, so a summary being
//! written goes on when Home moves to another call or closes, and shows
//! again when it comes back.
//!
//! A call with a transcript is summarized straight away. A call that was
//! only recorded is transcribed first, on this Mac, with the speech model
//! chosen in Settings; the transcript is kept with the call, then summarized.

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use cubie_core::recorded::{self, RecordedEvent};
use cubie_core::summarize::{self, CallInfo, Endpoint, Provider};
use gpui::{App, AppContext as _, Context, Entity, Global, Task};

use crate::Shell;
use crate::store::{self, HistoryItem, SaidLine, Summary};

/// A call: its room and when it started.
pub type CallKey = (String, u64);

pub fn key_of(item: &HistoryItem) -> CallKey {
    (item.room_id.clone(), item.started)
}

#[derive(Clone, Debug, PartialEq)]
pub enum Stage {
    /// Its recording, this far through.
    Transcribing(f32),
    /// Waiting for the model.
    Summarizing { model: String },
}

struct Job {
    stage: Stage,
    _task: Task<()>,
}

pub struct Summaries {
    jobs: HashMap<CallKey, Job>,
    failed: HashMap<CallKey, String>,
    /// Providers with a key saved, and the origin each is for (Other's):
    /// read from the Keychain once.
    keyed: HashMap<&'static str, Option<Option<String>>>,
}

struct GlobalSummaries(Entity<Summaries>);
impl Global for GlobalSummaries {}

/// Why a call can't be summarized yet, if it can't.
pub enum Blocked {
    /// Nothing was transcribed or recorded.
    Nothing,
    /// No model set up for summaries (or no key for its provider).
    NoProvider,
    /// The recording needs this speech model on this computer.
    NoSpeechModel(&'static cubie_core::ModelInfo),
}

impl Summaries {
    pub fn global(cx: &mut App) -> Entity<Summaries> {
        if let Some(g) = cx.try_global::<GlobalSummaries>() {
            return g.0.clone();
        }
        let summaries = cx.new(|_| Summaries {
            jobs: HashMap::new(),
            failed: HashMap::new(),
            keyed: HashMap::new(),
        });
        cx.set_global(GlobalSummaries(summaries.clone()));
        summaries
    }

    pub fn stage(&self, key: &CallKey) -> Option<&Stage> {
        self.jobs.get(key).map(|j| &j.stage)
    }

    pub fn failure(&self, key: &CallKey) -> Option<&str> {
        self.failed.get(key).map(String::as_str)
    }

    /// `provider` has an API key saved.
    pub fn has_key(&mut self, provider: &'static str) -> bool {
        self.key_saved(provider).is_some()
    }

    /// `Some` if `provider` has a key saved, with the origin it's for, if
    /// it's bound to one (Other's).
    pub fn key_saved(&mut self, provider: &'static str) -> Option<Option<String>> {
        self.keyed
            .entry(provider)
            .or_insert_with(|| crate::keys::load(provider).map(|k| k.origin))
            .clone()
    }

    /// Settings saved a key (for `origin`, if bound to one) or removed it.
    pub fn key_changed(
        &mut self,
        provider: &'static str,
        saved: Option<Option<String>>,
        cx: &mut Context<Self>,
    ) {
        self.keyed.insert(provider, saved);
        cx.notify();
    }

    /// What stands in the way of summarizing `item`, if anything.
    pub fn blocked(&mut self, item: &HistoryItem, cx: &App) -> Option<Blocked> {
        let store = &Shell::global(cx).read(cx).store;
        let settings = &store.summaries;
        match settings.summarizer() {
            Some(c)
                if !c.setup.model.trim().is_empty()
                    && !c.base_url.is_empty()
                    && (c.provider.local
                        || c.provider.id == "custom"
                        || self.has_key(c.provider.id)) => {}
            _ => return Some(Blocked::NoProvider),
        }
        if !item.transcript.is_empty() {
            return None;
        }
        if item.recordings.is_empty() {
            return Some(Blocked::Nothing);
        }
        let model = store.transcription.model();
        let ready =
            crate::models::Models::global_ref(cx).is_some_and(|m| m.read(cx).is_ready(model));
        (!ready).then_some(Blocked::NoSpeechModel(model))
    }

    pub fn cancel(&mut self, key: &CallKey, cx: &mut Context<Self>) {
        if self.jobs.remove(key).is_some() {
            cx.notify();
        }
    }

    /// Summarize the call `key`, transcribing its recording first if it
    /// has no transcript. A summary it had is replaced when the new one comes.
    pub fn start(&mut self, key: CallKey, cx: &mut Context<Self>) {
        if self.jobs.contains_key(&key) {
            return;
        }
        self.failed.remove(&key);
        let shell = Shell::global(cx);
        let (item, settings, transcription, me) = {
            let s = shell.read(cx);
            let Some(item) = s.store.history.iter().find(|h| key_of(h) == key).cloned() else {
                return;
            };
            (
                item,
                s.store.summaries.clone(),
                s.store.transcription.clone(),
                s.args.name.clone(),
            )
        };
        let Some(chosen) = settings.summarizer() else {
            self.fail(
                key,
                "Set up a model for summaries in Settings first.".into(),
                cx,
            );
            return;
        };
        let endpoint = endpoint_of(&chosen);
        let by = chosen.provider.name;
        let instructions = settings.instructions.clone();
        let needs_transcript = item.transcript.is_empty();
        let stage = if needs_transcript {
            Stage::Transcribing(0.0)
        } else {
            Stage::Summarizing {
                model: endpoint.model.clone(),
            }
        };
        let job_key = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let mut transcript = item.transcript.clone();
            if needs_transcript {
                let voices = voices_of(&item);
                let job = recorded::transcribe(
                    transcription.model(),
                    store::models_dir(),
                    transcription.language.clone(),
                    voices,
                );
                let heard = loop {
                    match job.events.recv().await {
                        Ok(RecordedEvent::Progress(p)) => {
                            let alive = this.update(cx, |this, cx| {
                                if let Some(j) = this.jobs.get_mut(&job_key) {
                                    j.stage = Stage::Transcribing(p);
                                    cx.notify();
                                }
                            });
                            if alive.is_err() {
                                return;
                            }
                        }
                        Ok(RecordedEvent::Done(said)) => break Ok(said),
                        Ok(RecordedEvent::Failed(e)) => break Err(e),
                        Err(_) => break Err("stopped".into()),
                    }
                };
                let said = match heard {
                    Ok(said) if said.is_empty() => {
                        let _ = this.update(cx, |this, cx| {
                            this.fail(
                                job_key.clone(),
                                "Nobody could be heard in the recording.".into(),
                                cx,
                            )
                        });
                        return;
                    }
                    Ok(said) => said,
                    Err(e) => {
                        let _ = this.update(cx, |this, cx| {
                            this.fail(
                                job_key.clone(),
                                format!("Couldn't transcribe the recording: {e}"),
                                cx,
                            )
                        });
                        return;
                    }
                };
                transcript = said
                    .into_iter()
                    .map(|s| SaidLine {
                        mine: !s.who.is_empty() && s.who == me,
                        who: if s.who.is_empty() {
                            "Recording".into()
                        } else {
                            s.who
                        },
                        at_ms: s.at_ms,
                        text: s.text,
                    })
                    .collect();
                // The transcript is the call's from now on, summary or not.
                let kept = transcript.clone();
                let key = job_key.clone();
                let alive = this.update(cx, |this, cx| {
                    Shell::global(cx).update(cx, |shell, cx| {
                        if let Some(call) = shell.store.call_mut(&key.0, key.1)
                            && call.transcript.is_empty()
                        {
                            call.transcript = kept;
                            shell.store.save();
                            cx.notify();
                        }
                    });
                    if let Some(j) = this.jobs.get_mut(&key) {
                        j.stage = Stage::Summarizing {
                            model: endpoint.model.clone(),
                        };
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
            let effort = endpoint.effort.clone();
            let call = call_info(&item, &transcript, &me, instructions);
            let result = summarize::summarize(endpoint, call).await;
            let _ = this.update(cx, |this, cx| {
                // Cancelled meanwhile: drop what came.
                if this.jobs.remove(&job_key).is_none() {
                    return;
                }
                match result {
                    // The model that wrote it: Claude's fallback when it declined.
                    Ok(summarize::Summarized { text, model }) => {
                        let made = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map_or(0, |d| d.as_secs());
                        Shell::global(cx).update(cx, |shell, cx| {
                            if let Some(call) = shell.store.call_mut(&job_key.0, job_key.1) {
                                call.summary = Some(Summary {
                                    text,
                                    by: by.into(),
                                    model,
                                    effort,
                                    made,
                                });
                                shell.store.save();
                                cx.notify();
                            }
                        });
                    }
                    Err(e) => {
                        tracing::warn!("summary: {e:#}");
                        this.failed.insert(job_key.clone(), format!("{e:#}"));
                    }
                }
                cx.notify();
            });
        });
        self.jobs.insert(key, Job { stage, _task: task });
        cx.notify();
    }

    fn fail(&mut self, key: CallKey, why: String, cx: &mut Context<Self>) {
        self.jobs.remove(&key);
        self.failed.insert(key, why);
        cx.notify();
    }
}

/// An effort as people read it.
pub fn effort_label(effort: &str) -> &str {
    match effort {
        "none" => "No thinking",
        "minimal" => "Minimal",
        "low" => "Low",
        "medium" => "Medium",
        "high" => "High",
        "xhigh" => "Extra high",
        "max" => "Max",
        other => other,
    }
}

/// The provider's key, where it may go to `base_url`: Other's only to the
/// address it was saved for.
pub fn key_to(provider: &Provider, base_url: &str) -> Option<String> {
    let saved = crate::keys::load(provider.id)?;
    if provider.id == "custom"
        && saved
            .origin
            .is_none_or(|o| summarize::origin(base_url) != Some(o))
    {
        return None;
    }
    Some(saved.key)
}

/// A request to `chosen`, with its provider's key.
pub fn endpoint_of(chosen: &store::Chosen) -> Endpoint {
    Endpoint {
        api: chosen.provider.api,
        base_url: chosen.base_url.clone(),
        key: key_to(chosen.provider, &chosen.base_url),
        model: chosen.setup.model.trim().to_owned(),
        effort: chosen.setup.effort.clone(),
    }
}

/// What to transcribe of a call: each voice's file where the recording
/// kept them all whole, else the mix.
fn voices_of(item: &HistoryItem) -> Vec<recorded::Voice> {
    let mut voices = Vec::new();
    for r in &item.recordings {
        let at_ms = r.start_ms();
        // Two recordings with one folder (from before their names were kept
        // apart): whose voice is whose isn't known.
        let shared = |dir: &std::path::PathBuf| {
            item.recordings
                .iter()
                .filter(|o| o.voices.as_ref() == Some(dir))
                .count()
                > 1
        };
        let each: Vec<_> = r
            .voices
            .as_ref()
            .filter(|dir| !dir.join(cubie_core::record::VOICES_INCOMPLETE).exists())
            .filter(|dir| !shared(dir))
            .and_then(|dir| std::fs::read_dir(dir).ok())
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "m4a"))
            .collect();
        if each.is_empty() {
            voices.push(recorded::Voice {
                who: String::new(),
                path: r.path.clone(),
                at_ms,
            });
        }
        for path in each {
            let who = path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            voices.push(recorded::Voice { who, path, at_ms });
        }
    }
    voices
}

/// The call as the model reads it.
fn call_info(
    item: &HistoryItem,
    transcript: &[SaidLine],
    me: &str,
    instructions: String,
) -> CallInfo {
    let mut people: Vec<String> = vec![me.to_owned()];
    people.extend(item.people.iter().cloned());
    let lines: Vec<String> = transcript
        .iter()
        .map(|s| {
            let who = if s.mine { me } else { s.who.as_str() };
            format!(
                "[{}] {who}: {}",
                crate::transcript::clock_at(item.started, s.at_ms),
                s.text
            )
        })
        .collect();
    CallInfo {
        room: item.room_name.clone(),
        when: format!(
            "{}, {}",
            store::day(item.started),
            store::clock(item.started)
        ),
        length: store::duration(item.duration_secs),
        people,
        transcript: lines.join("\n"),
        instructions,
    }
}
