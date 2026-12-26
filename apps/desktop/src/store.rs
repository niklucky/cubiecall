//! Cached server rooms and local call history.
//!
//! `~/Library/Application Support/Cubie/local.json` (`%APPDATA%\Cubie\local.json`
//! on Windows), or `$CUBIE_DATA_DIR/local.json` (tests and parallel dev copies).

use std::collections::HashMap;
#[cfg(not(windows))]
use std::path::Path;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::call::Ended;

const HISTORY_LIMIT: usize = 200;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomKind {
    Direct,
    Public,
    #[default]
    Private,
}
impl RoomKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Direct => "1-to-1 call",
            Self::Public => "Public room",
            Self::Private => "Private room",
        }
    }
    pub fn description(self) -> &'static str {
        match self {
            Self::Direct => "You and the first person to join. The same guest can return.",
            Self::Public => "Anyone with the room link can join.",
            Self::Private => "Only invited members and guests can join.",
        }
    }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SavedRoom {
    #[serde(default)]
    pub icon: Option<String>,
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub kind: RoomKind,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub expires: Option<i64>,
    /// Everyone who can join, you included, as the server last said.
    #[serde(default)]
    pub people: Option<u32>,
    /// Invitations nobody has used yet (the owner's to see).
    #[serde(default)]
    pub invited: Option<u32>,
    /// Who is in its call, as the server last said; `None` until it says.
    /// Never saved: a call that was going on isn't one now.
    #[serde(skip)]
    pub live: Option<Live>,
}

/// Who is in a room's call (`GET /rooms/live`).
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Live {
    pub count: usize,
    /// Their names, if you may see them (not in someone else's public room).
    #[serde(default)]
    pub names: Option<Vec<String>>,
    /// When the call began, unix seconds.
    #[serde(default)]
    pub since: Option<i64>,
    /// When the server said so, unix seconds.
    #[serde(skip)]
    pub checked: u64,
    /// Which ask it answered: an older answer for this room, arriving
    /// later, isn't used.
    #[serde(skip)]
    pub ask: u64,
}

/// How long what the server last said of a call holds when it can't say
/// again: a few missed polls.
const LIVE_HOLDS_SECS: u64 = 90;

impl SavedRoom {
    /// How many people can join it; not counted for a public room, which
    /// anyone with its link can join.
    pub fn people(&self) -> Option<u32> {
        self.people.filter(|_| self.kind != RoomKind::Public)
    }
    /// Its call, if one is going on as far as anyone knows.
    pub fn live_now(&self, now: u64) -> Option<&Live> {
        self.live
            .as_ref()
            .filter(|l| l.count > 0 && now.saturating_sub(l.checked) < LIVE_HOLDS_SECS)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HistoryItem {
    pub room_id: String,
    pub room_name: String,
    pub one_time: bool,
    /// Unix seconds; 0 if the call never connected.
    pub started: u64,
    /// When it was put in history, unix ms: tells calls apart, those that
    /// never connected too. 0 for calls from before this existed.
    #[serde(default)]
    pub ended_ms: u64,
    pub duration_secs: u64,
    pub people: Vec<String>,
    /// Account that was in the call on this device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traffic_principal: Option<String>,
    /// This device's WebRTC traffic, one record per connection.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub traffic: Vec<Traffic>,
    /// Who joined, left, shared and recorded, in order. Empty for calls
    /// recorded before this existed.
    #[serde(default)]
    pub events: Vec<CallEvent>,
    /// What you recorded in the call, on this Mac.
    #[serde(default)]
    pub recordings: Vec<RecordingFile>,
    /// What was said, if the call was transcribed (or its recording was,
    /// afterwards).
    #[serde(default)]
    pub transcript: Vec<SaidLine>,
    /// What a language model made of the transcript.
    #[serde(default)]
    pub summary: Option<Summary>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Traffic {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_sid: Option<String>,
    pub sent_bytes: u64,
    pub received_bytes: u64,
}

impl HistoryItem {
    /// What tells this call apart from the others in history; 0 if nothing
    /// does (a call from before `ended_ms` that never connected).
    pub fn key(&self) -> u64 {
        if self.ended_ms > 0 {
            self.ended_ms
        } else {
            self.started
        }
    }
}

impl From<cubie_core::Traffic> for Traffic {
    fn from(record: cubie_core::Traffic) -> Self {
        Self {
            room_sid: record.room_sid,
            sent_bytes: record.sent_bytes,
            received_bytes: record.received_bytes,
        }
    }
}

fn traffic_total<'a>(records: impl Iterator<Item = &'a Traffic>) -> Option<String> {
    records
        .map(|record| record.sent_bytes.saturating_add(record.received_bytes))
        .reduce(u64::saturating_add)
        .map(file_size)
}

/// A call's summary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    /// Headings start with `## `, list items with `• `.
    pub text: String,
    /// The provider's name, as Settings shows it.
    pub by: String,
    pub model: String,
    #[serde(default)]
    pub effort: Option<String>,
    /// Unix seconds.
    pub made: u64,
}

/// Language models, as set in Settings: a tree of the providers connected
/// (their API keys are in the Keychain) and the models set up under each,
/// one of which writes summaries.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummarySettings {
    /// By provider id (`cubie_core::summarize::PROVIDERS`), in the order
    /// they were connected.
    #[serde(default)]
    pub providers: Vec<ConnectedProvider>,
    /// The [`ModelSetup::id`] that writes summaries; `None` for the first.
    #[serde(default)]
    pub summarizer: Option<u64>,
    /// Added to the instructions the model gets.
    #[serde(default)]
    pub instructions: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectedProvider {
    pub id: String,
    /// Empty for the provider's own.
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub models: Vec<ModelSetup>,
}

/// A model under its provider.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSetup {
    /// Stable while models come and go: when it was added, in ms.
    pub id: u64,
    pub model: String,
    /// One of the provider's efforts; `None` for the model's own default.
    #[serde(default)]
    pub effort: Option<String>,
}

/// A model ready to be asked: what it takes to make a request.
pub struct Chosen {
    pub provider: &'static cubie_core::summarize::Provider,
    pub setup: ModelSetup,
    pub base_url: String,
}

impl SummarySettings {
    pub fn connected(&self, id: &str) -> Option<&ConnectedProvider> {
        self.providers.iter().find(|p| p.id == id)
    }

    pub fn connected_mut(&mut self, id: &str) -> Option<&mut ConnectedProvider> {
        self.providers.iter_mut().find(|p| p.id == id)
    }

    /// The model `id`, wherever it is in the tree.
    pub fn model_mut(&mut self, id: u64) -> Option<&mut ModelSetup> {
        self.providers
            .iter_mut()
            .flat_map(|p| p.models.iter_mut())
            .find(|m| m.id == id)
    }

    /// The model `id`, ready to be asked; `None` if it's gone or its
    /// provider isn't offered any more.
    pub fn chosen(&self, id: u64) -> Option<Chosen> {
        self.providers.iter().find_map(|p| {
            let provider = cubie_core::summarize::provider(&p.id)?;
            let setup = p.models.iter().find(|m| m.id == id)?.clone();
            let url = if p.base_url.trim().is_empty() {
                provider.base_url
            } else {
                p.base_url.trim()
            };
            Some(Chosen {
                provider,
                setup,
                base_url: url.trim_end_matches('/').to_owned(),
            })
        })
    }

    /// The model that writes summaries: the one picked, else the first.
    pub fn summarizer_id(&self) -> Option<u64> {
        let all = || self.providers.iter().flat_map(|p| p.models.iter());
        self.summarizer
            .filter(|id| all().any(|m| m.id == *id))
            .or_else(|| all().next().map(|m| m.id))
    }

    pub fn summarizer(&self) -> Option<Chosen> {
        self.chosen(self.summarizer_id()?)
    }
}

/// A line of a call's transcript.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaidLine {
    /// When they began, in milliseconds since the call connected (before
    /// it, if you joined while it was being transcribed).
    pub at_ms: i64,
    pub who: String,
    /// You said it.
    #[serde(default)]
    pub mine: bool,
    pub text: String,
}

/// Recording, as set in Settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingSettings {
    /// Record offers "Audio and screen" first.
    #[serde(default)]
    pub screen_first: bool,
    /// Each voice in a file of its own too, next to the mix.
    #[serde(default)]
    pub each_voice: bool,
    /// Where recordings go; `None` for Movies › Cubie.
    #[serde(default)]
    pub folder: Option<PathBuf>,
}

/// Transcription, as set in Settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptionSettings {
    /// ISO 639-1 of the language spoken; `None` to let the model tell.
    #[serde(default)]
    pub language: Option<String>,
    /// A catalog id; `None` for the one that fits the language.
    #[serde(default)]
    pub model: Option<String>,
    /// Don't open the transcript window when a transcript starts.
    #[serde(default)]
    pub keep_window_closed: bool,
    /// Start transcribing when someone in the call asks, without a prompt.
    #[serde(default)]
    pub accept_asks: bool,
}

/// The microphone, speaker and camera chosen; `None` is the system's
/// default. Asked before the first call, and again when what's connected
/// is no longer what it was then.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceSettings {
    #[serde(default)]
    pub microphone: Option<String>,
    #[serde(default)]
    pub speaker: Option<String>,
    #[serde(default)]
    pub camera: Option<String>,
    /// What was connected when you last chose
    /// (`cubie_core::devices::Devices::fingerprint`); `None`: never asked.
    #[serde(default)]
    pub seen: Option<Vec<String>>,
}

impl DeviceSettings {
    pub fn choice(&self) -> cubie_core::devices::Choice {
        cubie_core::devices::Choice {
            microphone: self.microphone.clone(),
            speaker: self.speaker.clone(),
            camera: self.camera.clone(),
        }
    }
}

/// The call widget, as set in Settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallSettings {
    /// Hold a key, or the mic button, to talk while muted.
    #[serde(default = "yes")]
    pub hold_to_talk: bool,
    /// One soft beep when you talk while muted.
    #[serde(default = "yes")]
    pub muted_beep: bool,
    /// The sentence being said, by the widget, while the call is transcribed.
    #[serde(default = "yes")]
    pub caption_line: bool,
    /// In calls of four or more: a bubble for every camera, instead of one
    /// that follows the speaker.
    #[serde(default)]
    pub bubble_each: bool,
}

fn yes() -> bool {
    true
}

impl Default for CallSettings {
    fn default() -> Self {
        Self {
            hold_to_talk: true,
            muted_beep: true,
            caption_line: true,
            bubble_each: false,
        }
    }
}

impl TranscriptionSettings {
    /// The speech model to use.
    pub fn model(&self) -> &'static cubie_core::ModelInfo {
        self.model
            .as_deref()
            .and_then(cubie_core::catalog::model)
            .unwrap_or_else(|| cubie_core::catalog::for_language(self.language.as_deref()))
    }
}

/// A recording on this Mac.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingFile {
    pub path: PathBuf,
    /// When it started, in seconds since the call connected.
    pub at: u64,
    pub duration_secs: u64,
    /// Your screen is in it too (an .mp4), not only the sound.
    #[serde(default)]
    pub screen: bool,
    /// When it started, in milliseconds since the call connected: what
    /// lines its player plays from. Recordings from before this have `at`.
    #[serde(default)]
    pub at_ms: Option<i64>,
    /// Each voice on its own, in this folder.
    #[serde(default)]
    pub voices: Option<PathBuf>,
}

impl RecordingFile {
    pub fn start_ms(&self) -> i64 {
        self.at_ms.unwrap_or(self.at as i64 * 1000)
    }

    /// It holds the moment `at_ms` of its call.
    pub fn covers(&self, at_ms: i64) -> bool {
        let start = self.start_ms();
        (start..start + self.duration_secs as i64 * 1000 + 1000).contains(&at_ms)
    }
}

/// Something that happened in a call, `at` seconds after it connected.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallEvent {
    pub at: u64,
    pub who: String,
    pub what: Happened,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Happened {
    Joined,
    Left,
    StartedSharing,
    StoppedSharing,
    StartedRecording,
    StoppedRecording,
    StartedTranscribing,
    StoppedTranscribing,
    /// Into another call, without leaving this one.
    SteppedAway,
    CameBack,
}

#[derive(Default, Serialize, Deserialize)]
pub struct Store {
    /// The name others see. Unset until the first launch asks for it.
    #[serde(default)]
    pub name: Option<String>,
    pub rooms: Vec<SavedRoom>,
    /// Counts changes made to `rooms` here (not a room list from the
    /// server): a list asked for before the last one is out of date when
    /// it comes back.
    #[serde(skip)]
    pub rooms_changed: u64,
    /// Identity whose server room list is cached here; local history is separate.
    #[serde(default)]
    pub rooms_principal: Option<String>,
    /// Local saved links and aliases, partitioned by account independently of
    /// the server cache. Keeping a link never grants access or renames it remotely.
    #[serde(default)]
    pub bookmarks: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    /// Hidden locally without revoking access or closing the room for others.
    #[serde(default)]
    pub hidden_rooms: std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    /// Newest first.
    pub history: Vec<HistoryItem>,
    #[serde(default)]
    pub transcription: TranscriptionSettings,
    #[serde(default)]
    pub recording: RecordingSettings,
    #[serde(default)]
    pub call: CallSettings,
    #[serde(default)]
    pub devices: DeviceSettings,
    #[serde(default)]
    pub summaries: SummarySettings,
}

/// Retain the state and Keychain isolation of older development launches.
pub(crate) fn data_override() -> Option<PathBuf> {
    std::env::var_os("CUBIE_DATA_DIR")
        .or_else(|| std::env::var_os("QUIPCALL_DATA_DIR"))
        .map(PathBuf::from)
}

/// Move only app-managed state. Recordings and custom folders have absolute
/// paths in the history and stay where the user put them.
#[cfg(not(windows))]
fn support_item(home: &Path, name: &str) -> PathBuf {
    let support = home.join("Library/Application Support");
    let current = support.join("Cubie").join(name);
    let previous = support.join("Quipcall").join(name);
    if !current.exists() && previous.exists() {
        let moved = std::fs::create_dir_all(support.join("Cubie"))
            .and_then(|()| std::fs::rename(&previous, &current));
        if let Err(e) = moved
            && !current.exists()
        {
            tracing::warn!("migrating {}: {e}", previous.display());
            return previous;
        }
    }
    current
}

/// Where the app keeps `name`: Application Support › Cubie on the Mac,
/// `%APPDATA%\Cubie` on Windows, or `%LOCALAPPDATA%\Cubie` for what's
/// big and shouldn't follow a roaming profile (`local`).
fn app_item(name: &str, local: bool) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let base = std::env::var_os(if local { "LOCALAPPDATA" } else { "APPDATA" })?;
        Some(PathBuf::from(base).join("Cubie").join(name))
    }
    #[cfg(not(windows))]
    {
        let _ = local;
        let home = std::env::var_os("HOME")?;
        Some(support_item(Path::new(&home), name))
    }
}

impl Store {
    fn path() -> Option<PathBuf> {
        if let Some(dir) = data_override() {
            return Some(dir.join("local.json"));
        }
        app_item("local.json", false)
    }

    pub fn load() -> Self {
        Self::path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(path) = Self::path() else { return };
        let result = (|| {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = path.with_extension("json.tmp");
            std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
            std::fs::rename(tmp, &path)?;
            anyhow::Ok(())
        })();
        if let Err(e) = result {
            tracing::warn!("saving {}: {e:#}", path.display());
        }
    }

    /// Drop the old identity's room metadata before fetching the new account.
    /// An offline/failed refresh must never leave the previous account's cache.
    pub fn bind_rooms(&mut self, principal: Option<&str>) {
        if self.rooms_principal.as_deref() != principal {
            self.rooms_changed += 1;
            self.rooms.clear();
            self.rooms_principal = principal.map(str::to_owned);
        }
    }

    pub fn is_bookmarked(&self, id: &str) -> bool {
        !self.is_hidden(id)
            && self
                .rooms_principal
                .as_ref()
                .and_then(|p| self.bookmarks.get(p))
                .is_some_and(|b| b.contains_key(id))
    }
    fn alias(&self, id: &str) -> Option<&String> {
        self.rooms_principal
            .as_ref()
            .and_then(|p| self.bookmarks.get(p))
            .and_then(|b| b.get(id))
    }
    pub fn refresh_rooms(&mut self, rooms: Vec<SavedRoom>) {
        let changed = self.rooms_changed;
        // The list says nothing of calls: what presence said holds.
        let mut live: HashMap<String, Live> = self
            .rooms
            .drain(..)
            .filter_map(|r| Some((r.id, r.live?)))
            .collect();
        for room in rooms.into_iter().rev() {
            self.cache_room(room);
        }
        for room in &mut self.rooms {
            if room.live.is_none() {
                room.live = live.remove(&room.id);
            }
        }
        // An unavailable saved link can still be kept locally; admission is
        // checked by the server when it is opened, never inferred from this list.
        let bookmarks = self
            .rooms_principal
            .as_ref()
            .and_then(|p| self.bookmarks.get(p))
            .cloned()
            .unwrap_or_default();
        for (id, name) in bookmarks {
            if !self.is_hidden(&id) && !self.rooms.iter().any(|r| r.id == id) {
                self.rooms.push(SavedRoom {
                    id,
                    name,
                    ..Default::default()
                });
            }
        }
        self.rooms_changed = changed;
    }
    /// Who's in the calls of the rooms in the list. A room the server left
    /// out keeps what it said before, until that's too old to show; one not
    /// in the list isn't added.
    pub fn set_live(&mut self, live: HashMap<String, Live>, now: u64, ask: u64) {
        for room in &mut self.rooms {
            if let Some(l) = live.get(&room.id)
                && room.live.as_ref().is_none_or(|old| old.ask < ask)
            {
                room.live = Some(Live {
                    checked: now,
                    ask,
                    ..l.clone()
                });
            }
        }
    }
    pub fn owns_room(&self, id: &str) -> bool {
        self.rooms.iter().any(|r| {
            r.id == id && !r.owner.is_empty() && self.rooms_principal.as_deref() == Some(&r.owner)
        })
    }
    fn is_hidden(&self, id: &str) -> bool {
        self.rooms_principal
            .as_ref()
            .and_then(|p| self.hidden_rooms.get(p))
            .is_some_and(|h| h.contains(id))
    }
    pub fn has_hidden_rooms(&self) -> bool {
        self.rooms_principal
            .as_ref()
            .and_then(|p| self.hidden_rooms.get(p))
            .is_some_and(|h| !h.is_empty())
    }
    pub fn restore_hidden_rooms(&mut self) {
        if let Some(p) = &self.rooms_principal {
            self.hidden_rooms.remove(p);
        }
        let rooms = std::mem::take(&mut self.rooms);
        self.refresh_rooms(rooms);
        self.rooms_changed += 1;
    }
    pub fn cache_room(&mut self, mut room: SavedRoom) {
        self.rooms_changed += 1;
        if self.is_hidden(&room.id) {
            return;
        }
        if room.kind == RoomKind::Direct && room.expires.is_some() && !self.is_bookmarked(&room.id)
        {
            return;
        }
        if !room.owner.is_empty() && self.rooms_principal.as_deref() == Some(&room.owner) {
            // Owner names are shared; aliases are only for someone else's room.
            self.rename_bookmark(&room.id, &room.name);
        } else if let Some(name) = self.alias(&room.id) {
            room.name.clone_from(name);
        }
        if let Some(existing) = self.rooms.iter_mut().find(|r| r.id == room.id) {
            // A room's own page (Room access) says nothing of its people
            // or its call: what the list said holds.
            if room.people.is_none() {
                room.people = existing.people;
                room.invited = existing.invited;
            }
            if room.live.is_none() {
                room.live = existing.live.take();
            }
            *existing = room;
        } else {
            self.rooms.insert(0, room);
        }
    }
    pub fn rename_bookmark(&mut self, id: &str, name: &str) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        if let Some(alias) = self
            .rooms_principal
            .as_ref()
            .and_then(|p| self.bookmarks.get_mut(p))
            .and_then(|b| b.get_mut(id))
        {
            *alias = name.to_owned();
            self.rename_room(id, name);
            for item in self.history.iter_mut().filter(|h| h.room_id == id) {
                item.room_name = name.to_owned();
            }
        }
    }

    /// Closing is permanent; it must never create a restorable local bookmark.
    pub fn close_room(&mut self, id: &str) {
        self.rooms_changed += 1;
        self.rooms.retain(|r| r.id != id);
        for bookmarks in self.bookmarks.values_mut() {
            bookmarks.remove(id);
        }
        for hidden in self.hidden_rooms.values_mut() {
            hidden.remove(id);
        }
    }

    pub fn remove_room(&mut self, id: &str) {
        self.rooms_changed += 1;
        if let Some(p) = &self.rooms_principal {
            self.hidden_rooms
                .entry(p.clone())
                .or_default()
                .insert(id.to_owned());
        }
        self.rooms.retain(|r| r.id != id);
    }

    pub fn rename_room(&mut self, id: &str, name: &str) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        self.rooms_changed += 1;
        if self.owns_room(id)
            && let Some(alias) = self
                .rooms_principal
                .as_ref()
                .and_then(|p| self.bookmarks.get_mut(p))
                .and_then(|b| b.get_mut(id))
        {
            *alias = name.to_owned();
        }
        if let Some(room) = self.rooms.iter_mut().find(|r| r.id == id) {
            room.name = name.to_owned();
        }
    }

    /// Keep a one-time room: it joins the rooms list under `name`.
    pub fn keep_room(&mut self, id: &str, name: &str) -> bool {
        self.rooms_changed += 1;
        let Some(principal) = &self.rooms_principal else {
            return false;
        };
        if let Some(hidden) = self.hidden_rooms.get_mut(principal) {
            hidden.remove(id);
        }
        self.bookmarks
            .entry(principal.clone())
            .or_default()
            .insert(id.to_owned(), name.to_owned());
        if !self.rooms.iter().any(|r| r.id == id) {
            self.rooms.push(SavedRoom {
                id: id.to_owned(),
                name: name.to_owned(),
                ..Default::default()
            });
        }
        for item in self.history.iter_mut().filter(|h| h.room_id == id) {
            item.one_time = false;
            item.room_name = name.to_owned();
        }
        true
    }

    /// The calls in a room, newest first.
    pub fn calls_in<'a>(&'a self, room_id: &'a str) -> impl Iterator<Item = &'a HistoryItem> {
        self.history.iter().filter(move |h| h.room_id == room_id)
    }

    /// Everyone you've talked to in a room, most frequent first.
    pub fn people_in(&self, room_id: &str) -> Vec<String> {
        let mut counts: Vec<(String, usize)> = Vec::new();
        for item in self.calls_in(room_id) {
            for name in &item.people {
                match counts.iter_mut().find(|(n, _)| n == name) {
                    Some((_, count)) => *count += 1,
                    None => counts.push((name.clone(), 1)),
                }
            }
        }
        // Stable: ties keep the order of the most recent call.
        counts.sort_by_key(|c| std::cmp::Reverse(c.1));
        counts.into_iter().map(|(name, _)| name).collect()
    }

    /// A name for a new room that isn't taken yet: "Room 1", "Room 2", …
    pub fn next_room_name(&self) -> String {
        (1..)
            .map(|n| format!("Room {n}"))
            .find(|name| !self.rooms.iter().any(|r| &r.name == name))
            .expect("unbounded range")
    }

    /// A call, by its room and when it started: what stays the same while
    /// newer calls push it down the history.
    pub fn call_mut(&mut self, room_id: &str, started: u64) -> Option<&mut HistoryItem> {
        self.history
            .iter_mut()
            .find(|h| h.room_id == room_id && h.started == started)
    }

    pub fn live_data_used(
        &self,
        room_id: &str,
        principal: Option<&str>,
        traffic: &[Traffic],
    ) -> Option<String> {
        traffic_total(
            traffic
                .iter()
                .chain(self.traffic_in_history(room_id, principal, traffic)),
        )
    }

    pub fn history_data_used(&self, item: &HistoryItem) -> Option<String> {
        let principal = item.traffic_principal.as_deref();
        // Matching records already include this visit. Older records without
        // a room instance ID only contribute to the visit that recorded them.
        let local = item
            .traffic
            .iter()
            .filter(|r| principal.is_none() || r.room_sid.is_none());
        traffic_total(local.chain(self.traffic_in_history(&item.room_id, principal, &item.traffic)))
    }

    fn traffic_in_history<'a>(
        &'a self,
        room_id: &'a str,
        principal: Option<&'a str>,
        traffic: &'a [Traffic],
    ) -> impl Iterator<Item = &'a Traffic> {
        self.calls_in(room_id)
            .filter(move |item| {
                principal.is_some() && item.traffic_principal.as_deref() == principal
            })
            .flat_map(|item| &item.traffic)
            .filter(move |record| {
                record.room_sid.is_some() && traffic.iter().any(|r| r.room_sid == record.room_sid)
            })
    }

    pub fn record(&mut self, ended: &Ended) {
        let started = ended
            .started
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        self.history.insert(
            0,
            HistoryItem {
                room_id: ended.room.id.clone(),
                room_name: ended.room.name.clone(),
                one_time: ended.room.one_time,
                started,
                ended_ms: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis() as u64),
                duration_secs: ended.duration.as_secs(),
                people: ended.people.clone(),
                traffic_principal: ended.traffic_principal.clone(),
                traffic: ended.traffic.clone(),
                events: ended.events.clone(),
                recordings: ended.recordings.clone(),
                transcript: ended.transcript.clone(),
                summary: None,
            },
        );
        self.history.truncate(HISTORY_LIMIT);
    }
}

/// Where recordings go: the folder chosen in Settings, else Movies ›
/// Cubie (macOS doesn't ask for access to Movies), or
/// `$CUBIE_DATA_DIR/Recordings` for tests.
pub fn recordings_dir(chosen: Option<&std::path::Path>) -> PathBuf {
    if let Some(dir) = data_override() {
        return dir.join("Recordings");
    }
    if let Some(dir) = chosen {
        return dir.to_owned();
    }
    #[cfg(windows)]
    {
        let home = std::env::var_os("USERPROFILE").unwrap_or_else(|| ".".into());
        PathBuf::from(home).join("Videos").join("Cubie")
    }
    #[cfg(not(windows))]
    {
        let home = std::env::var_os("HOME").unwrap_or_else(|| "/tmp".into());
        PathBuf::from(home).join("Movies/Cubie")
    }
}

/// Where speech models are downloaded to: Application Support › Cubie ›
/// Models, `$CUBIE_DATA_DIR/Models`, or `$CUBIE_MODELS_DIR` (tests
/// that share one download).
pub fn models_dir() -> PathBuf {
    if let Some(dir) =
        std::env::var_os("CUBIE_MODELS_DIR").or_else(|| std::env::var_os("QUIPCALL_MODELS_DIR"))
    {
        return PathBuf::from(dir);
    }
    if let Some(dir) = data_override() {
        return dir.join("Models");
    }
    #[cfg(windows)]
    {
        app_item("Models", true).unwrap_or_else(|| std::env::temp_dir().join("Cubie Models"))
    }
    // Without HOME, as before: under /tmp, where earlier downloads went.
    #[cfg(not(windows))]
    {
        let home = std::env::var_os("HOME").unwrap_or_else(|| "/tmp".into());
        support_item(Path::new(&home), "Models")
    }
}

/// "2026-11-09 11.14" for unix seconds, local time: part of a file name.
pub fn file_stamp(unix_secs: u64) -> String {
    let (days, hour, minute) = local_parts(unix_secs);
    let (year, month, day) = civil_from_days(days);
    format!("{year}-{month:02}-{day:02} {hour:02}.{minute:02}")
}

/// "840 KB", "11 MB", "1.2 GB".
pub fn file_size(bytes: u64) -> String {
    match bytes {
        0..1_000_000 => format!("{} KB", bytes.div_ceil(1000)),
        1_000_000..1_000_000_000 => format!("{} MB", bytes / 1_000_000),
        _ => format!("{:.1} GB", bytes as f64 / 1e9),
    }
}

pub fn duration(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs} s"),
        60..3600 => format!("{} min", secs / 60),
        _ => format!("{} h {} min", secs / 3600, secs % 3600 / 60),
    }
}

/// Local wall-clock time of day, "10:02", for unix seconds.
pub fn clock(unix_secs: u64) -> String {
    let (_, hour, minute) = local_parts(unix_secs);
    format!("{hour:02}:{minute:02}")
}

/// The day heading for unix seconds: "Today", "Yesterday", "Wednesday"
/// within a week, then "Nov 2".
pub fn day(unix_secs: u64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (days_then, ..) = local_parts(unix_secs);
    let (days_now, ..) = local_parts(now);
    match days_now - days_then {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        2..7 => WEEKDAYS[(days_then + 4).rem_euclid(7) as usize].into(),
        _ => {
            let (_, month, day) = civil_from_days(days_then);
            format!("{} {day}", MONTHS[month as usize - 1])
        }
    }
}

/// "Wed" for a weekday name, shorter forms of [`day`] for tight rows.
pub fn day_short(unix_secs: u64) -> String {
    let long = day(unix_secs);
    match long.as_str() {
        "Today" | "Yesterday" => long,
        _ if WEEKDAYS.contains(&long.as_str()) => long[..3].to_owned(),
        _ => long,
    }
}

const WEEKDAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Days since 1970-01-01 in local time, hour, minute.
fn local_parts(unix_secs: u64) -> (i64, u32, u32) {
    let local = unix_secs as i64 + utc_offset_secs();
    let days = local.div_euclid(86_400);
    let secs = local.rem_euclid(86_400);
    (days, (secs / 3600) as u32, (secs % 3600 / 60) as u32)
}

/// This computer's current offset from UTC, in seconds.
fn utc_offset_secs() -> i64 {
    #[cfg(target_os = "macos")]
    {
        objc2_foundation::NSTimeZone::localTimeZone().secondsFromGMT() as i64
    }
    #[cfg(windows)]
    {
        use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
        let mut zone = TIME_ZONE_INFORMATION::default();
        // SAFETY: writes into `zone`. Biases are minutes to add to local time
        // to get UTC; the standard or daylight one counts only when the
        // answer says which applies (1 standard, 2 daylight, 0 neither).
        let id = unsafe { GetTimeZoneInformation(&mut zone) };
        let bias = match id {
            0 => zone.Bias,
            1 => zone.Bias + zone.StandardBias,
            2 => zone.Bias + zone.DaylightBias,
            _ => return 0,
        };
        -(bias as i64) * 60
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        0
    }
}

/// (year, month 1–12, day 1–31) for days since 1970-01-01 (Howard Hinnant).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

#[cfg(test)]
mod tests {
    use super::{
        HistoryItem, LIVE_HOLDS_SECS, Live, SavedRoom, Store, Traffic, civil_from_days, file_size,
    };

    #[test]
    #[cfg(not(windows))]
    fn existing_history_and_models_survive_the_rename() {
        let home = std::env::temp_dir().join(format!("cubie-upgrade-{}", std::process::id()));
        let old = home.join("Library/Application Support/Quipcall");
        let new = home.join("Library/Application Support/Cubie");
        std::fs::create_dir_all(old.join("Models")).unwrap();
        std::fs::write(old.join("Models/weights"), b"model").unwrap();
        std::fs::write(old.join("local.json"), b"history").unwrap();
        assert_eq!(
            super::support_item(&home, "local.json"),
            new.join("local.json")
        );
        assert_eq!(std::fs::read(new.join("local.json")).unwrap(), b"history");
        assert_eq!(super::support_item(&home, "Models"), new.join("Models"));
        assert_eq!(std::fs::read(new.join("Models/weights")).unwrap(), b"model");
        std::fs::write(old.join("local.json"), b"older history").unwrap();
        assert_eq!(
            std::fs::read(super::support_item(&home, "local.json")).unwrap(),
            b"history"
        );
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn blank_owner_rename_preserves_bookmark_during_offline_refresh() {
        let mut store = Store::default();
        store.bind_rooms(Some("owner"));
        store.keep_room("room", "Project");
        store.cache_room(SavedRoom {
            id: "room".into(),
            name: "Project".into(),
            owner: "owner".into(),
            ..Default::default()
        });
        store.rename_room("room", "   ");
        store.refresh_rooms(vec![]);
        assert_eq!(store.rooms[0].name, "Project");
    }

    #[test]
    fn closed_bookmarks_never_return_when_restoring_hidden_rooms() {
        let mut store = Store::default();
        store.bind_rooms(Some("owner"));
        store.keep_room("closed", "Closed");
        store.keep_room("hidden", "Hidden");
        store.remove_room("hidden");
        store.close_room("closed");
        store.restore_hidden_rooms();
        store.refresh_rooms(vec![]);
        assert!(store.rooms.iter().any(|r| r.id == "hidden"));
        assert!(!store.rooms.iter().any(|r| r.id == "closed"));
        assert!(!store.has_hidden_rooms());
        store.remove_room("hidden");
        store.close_room("hidden");
        assert!(!store.has_hidden_rooms());
    }

    #[test]
    fn owned_bookmarks_follow_shared_names_but_other_rooms_keep_local_aliases() {
        let mut store = Store::default();
        store.bind_rooms(Some("me"));
        store.keep_room("owned", "Old alias");
        let mut room = SavedRoom {
            id: "owned".into(),
            name: "Shared name".into(),
            owner: "me".into(),
            ..Default::default()
        };
        store.cache_room(room.clone());
        assert!(store.owns_room("owned"));
        assert_eq!(store.rooms[0].name, "Shared name");
        store.rename_room("owned", "Home rename");
        assert_eq!(store.alias("owned").unwrap(), "Home rename");
        room.name = "Access rename".into();
        store.refresh_rooms(vec![room]);
        assert_eq!(store.rooms[0].name, "Access rename");
        store.refresh_rooms(vec![]);
        assert_eq!(store.rooms[0].name, "Access rename");
    }
    #[test]
    fn hidden_rooms_without_history_and_local_links_can_be_restored() {
        let mut store = Store::default();
        store.bind_rooms(Some("me"));
        let room = SavedRoom {
            id: "never-called".into(),
            owner: "me".into(),
            ..Default::default()
        };
        store.cache_room(room.clone());
        store.remove_room(&room.id);
        store.keep_room("local-link", "Local alias");
        store.remove_room("local-link");
        let mut store: Store =
            serde_json::from_slice(&serde_json::to_vec(&store).unwrap()).unwrap();
        store.refresh_rooms(vec![room.clone()]);
        assert!(store.rooms.is_empty());
        assert!(store.has_hidden_rooms());
        store.restore_hidden_rooms();
        store.refresh_rooms(vec![room]);
        assert_eq!(store.rooms.len(), 2);
        assert_eq!(store.alias("local-link").unwrap(), "Local alias");
        assert!(store.history.is_empty());
        assert!(!store.has_hidden_rooms());
    }

    #[test]
    fn kept_link_and_local_alias_survive_refresh_and_account_switches() {
        let mut store = Store::default();
        store.bind_rooms(Some("me"));
        assert!(store.keep_room("friend-room", "Friends"));
        store.rename_bookmark("friend-room", "Friday catch-up");
        store.refresh_rooms(vec![SavedRoom {
            id: "friend-room".into(),
            name: "Their shared name".into(),
            owner: "friend".into(),
            ..Default::default()
        }]);
        assert_eq!(store.rooms[0].name, "Friday catch-up");
        assert_eq!(store.rooms[0].owner, "friend");
        let saved = serde_json::to_vec(&store).unwrap();
        let mut restored: Store = serde_json::from_slice(&saved).unwrap();
        restored.refresh_rooms(vec![]);
        assert_eq!(restored.rooms[0].name, "Friday catch-up");
        restored.bind_rooms(Some("other-account"));
        restored.refresh_rooms(vec![]);
        assert!(restored.rooms.is_empty());
        restored.bind_rooms(Some("me"));
        restored.refresh_rooms(vec![]);
        assert_eq!(restored.rooms[0].name, "Friday catch-up");
    }

    #[test]
    fn removing_saved_links_survives_refresh_and_does_not_affect_other_accounts() {
        let mut store = Store::default();
        store.bind_rooms(Some("me"));
        let room = SavedRoom {
            id: "friend".into(),
            owner: "someone-else".into(),
            ..Default::default()
        };
        store.keep_room(&room.id, "Friend");
        store.remove_room(&room.id);
        let mut store: Store =
            serde_json::from_slice(&serde_json::to_vec(&store).unwrap()).unwrap();
        store.refresh_rooms(vec![room.clone()]);
        assert!(store.rooms.is_empty());
        assert!(!store.is_bookmarked(&room.id));
        store.bind_rooms(Some("other"));
        store.refresh_rooms(vec![room.clone()]);
        assert_eq!(store.rooms.len(), 1);
        store.bind_rooms(Some("me"));
        store.refresh_rooms(vec![room.clone()]);
        assert!(store.rooms.is_empty());
        assert!(store.keep_room(&room.id, "Saved again"));
        store.refresh_rooms(vec![room]);
        assert_eq!(store.rooms[0].name, "Saved again");
        store.remove_room("friend");
        store.refresh_rooms(vec![]);
        assert!(store.rooms.is_empty());
    }

    #[test]
    fn quick_calls_are_not_saved_until_kept_even_after_refresh() {
        let mut store = Store::default();
        store.bind_rooms(Some("owner"));
        let mut direct = SavedRoom {
            icon: None,
            id: "quick".into(),
            name: "Quick call".into(),
            kind: super::RoomKind::Direct,
            expires: Some(i64::MAX),
            owner: "owner".into(),
            ..Default::default()
        };
        store.cache_room(direct.clone());
        assert!(store.rooms.is_empty());
        store.refresh_rooms(vec![direct.clone()]);
        assert!(store.rooms.is_empty());
        assert!(store.keep_room("quick", "Catch-up"));
        // Keeping and renaming an owned room now changes its server metadata.
        direct.expires = None;
        direct.name = "Catch-up".into();
        store.refresh_rooms(vec![direct]);
        assert_eq!(store.rooms.len(), 1);
        assert_eq!(store.rooms[0].name, "Catch-up");
        assert_eq!(store.rooms[0].kind, super::RoomKind::Direct);
    }

    #[test]
    fn switching_accounts_clears_and_persists_the_room_cache_before_refresh() {
        let mut store = Store::default();
        store.bind_rooms(Some("account-a"));
        store.cache_room(SavedRoom {
            id: "private-a".into(),
            name: "Private project A".into(),
            owner: "account-a".into(),
            ..Default::default()
        });
        store.bind_rooms(Some("account-a"));
        assert_eq!(store.rooms.len(), 1, "same-account refresh keeps its cache");
        store.bind_rooms(Some("account-b"));
        // No replacement list is installed, as when /rooms fails or is offline.
        assert!(store.rooms.is_empty());
        let saved = serde_json::to_vec(&store).unwrap();
        let reloaded: Store = serde_json::from_slice(&saved).unwrap();
        assert_eq!(reloaded.rooms_principal.as_deref(), Some("account-b"));
        assert!(reloaded.rooms.is_empty());
        assert!(
            !String::from_utf8(saved)
                .unwrap()
                .contains("Private project A")
        );
    }

    #[test]
    fn legacy_unscoped_room_cache_is_not_reused_for_a_new_identity() {
        let mut store = Store::default();
        store.cache_room(SavedRoom {
            id: "old-room".into(),
            name: "Old project".into(),
            ..Default::default()
        });
        store.bind_rooms(Some("account-b"));
        assert!(store.rooms.is_empty());
    }

    #[test]
    fn sizes() {
        assert_eq!(file_size(840_000), "840 KB");
        assert_eq!(file_size(11_400_000), "11 MB");
        assert_eq!(file_size(1_240_000_000), "1.2 GB");
    }

    #[test]
    fn call_history_sums_visits_to_the_same_running_call() {
        let older: HistoryItem = serde_json::from_value(serde_json::json!({
            "room_id": "test-room",
            "room_name": "Test room",
            "one_time": false,
            "started": 1,
            "duration_secs": 30,
            "people": [],
        }))
        .unwrap();
        let mut store = Store::default();
        store.history.push(older);
        assert_eq!(store.history_data_used(&store.history[0]), None);

        let mut visit = crate::call::Ended {
            room: crate::call::RoomRef {
                id: "test-room".into(),
                name: "Test room".into(),
                one_time: false,
            },
            started: Some(super::UNIX_EPOCH + std::time::Duration::from_secs(60)),
            duration: std::time::Duration::from_secs(30),
            people: vec![],
            traffic_principal: Some("first-account".into()),
            traffic: vec![
                Traffic {
                    room_sid: Some("RM_active".into()),
                    sent_bytes: 3_000_000,
                    received_bytes: 7_000_000,
                },
                Traffic {
                    room_sid: Some("RM_active".into()),
                    sent_bytes: 4_000_000,
                    received_bytes: 6_000_000,
                },
            ],
            events: vec![],
            recordings: vec![],
            transcript: vec![],
        };
        store.record(&visit);

        visit.traffic.truncate(1);
        assert_eq!(
            store
                .live_data_used(
                    &visit.room.id,
                    visit.traffic_principal.as_deref(),
                    &visit.traffic
                )
                .as_deref(),
            Some("30 MB")
        );
        store.record(&visit);

        // A later call can have the same room link and a different instance.
        visit.traffic[0].room_sid = Some("RM_new".into());
        store.record(&visit);

        // Traffic from another account or a visit saved before IDs stays separate.
        visit.traffic[0].room_sid = Some("RM_active".into());
        visit.traffic_principal = Some("other-account".into());
        store.record(&visit);
        visit.traffic[0].room_sid = None;
        visit.traffic_principal = Some("first-account".into());
        store.record(&visit);

        let loaded: Store = serde_json::from_slice(&serde_json::to_vec(&store).unwrap()).unwrap();
        assert_eq!(loaded.history[4].traffic.len(), 2);
        let totals: Vec<_> = loaded
            .history
            .iter()
            .map(|item| loaded.history_data_used(item))
            .collect();
        assert_eq!(
            totals.iter().map(Option::as_deref).collect::<Vec<_>>(),
            [
                Some("10 MB"),
                Some("10 MB"),
                Some("10 MB"),
                Some("30 MB"),
                Some("30 MB"),
                None,
            ]
        );
    }

    #[test]
    fn dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        // 2026-11-07
        assert_eq!(civil_from_days(20_764), (2026, 11, 7));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
    }

    #[test]
    fn a_rooms_own_page_keeps_what_the_list_said_of_its_people_and_call() {
        let mut store = Store::default();
        store.bind_rooms(Some("owner"));
        store.refresh_rooms(vec![SavedRoom {
            id: "r".into(),
            name: "Family".into(),
            owner: "owner".into(),
            people: Some(3),
            invited: Some(2),
            ..Default::default()
        }]);
        let anna = Live {
            count: 1,
            names: Some(vec!["Anna".into()]),
            since: Some(10),
            ..Default::default()
        };
        store.set_live([("r".to_owned(), anna.clone())].into(), 1000, 1);
        // Room access answers with the room alone.
        store.cache_room(SavedRoom {
            id: "r".into(),
            name: "Family and friends".into(),
            owner: "owner".into(),
            ..Default::default()
        });
        let room = &store.rooms[0];
        assert_eq!(room.name, "Family and friends");
        assert_eq!((room.people, room.invited), (Some(3), Some(2)));
        assert_eq!(
            room.live_now(1000).and_then(|l| l.names.clone()),
            anna.names
        );
        // Who's in a call is never saved.
        let saved = serde_json::to_value(room).unwrap();
        assert!(saved.get("live").is_none());
        assert_eq!(saved["people"], 3);
        // The list again, and presence that couldn't look into the room:
        // what it said holds for a while.
        let listed = store.rooms.clone();
        store.refresh_rooms(listed);
        store.set_live(Default::default(), 1030, 2);
        assert!(store.rooms[0].live_now(1030).is_some());
        assert!(store.rooms[0].live_now(1000 + LIVE_HOLDS_SECS).is_none());
        // An empty call is over at once.
        store.set_live([("r".to_owned(), Live::default())].into(), 1040, 3);
        assert!(store.rooms[0].live_now(1040).is_none());
        // An older answer for the room, arriving after, doesn't bring it back.
        store.set_live([("r".to_owned(), anna.clone())].into(), 1041, 2);
        assert!(store.rooms[0].live_now(1041).is_none());
        // A poll that comes back after the room left the list doesn't
        // bring it back.
        store.refresh_rooms(vec![]);
        store.set_live([("r".to_owned(), anna)].into(), 1050, 4);
        assert!(store.rooms.iter().all(|r| r.id != "r"));
    }
}
