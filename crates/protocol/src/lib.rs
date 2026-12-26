//! Wire types shared by the server, desktop app and (via generated TS) the web client.

use serde::{Deserialize, Serialize};

mod link;
pub use link::{CallLink, Entry, EntryRoom, SITES};

/// Everything a client needs to join a LiveKit room.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinInfo {
    /// Display name supplied by the authorizing server (absent on older servers).
    #[serde(default)]
    pub room_name: Option<String>,
    /// Server-assigned participant identity.
    pub identity: String,
    /// LiveKit WebSocket URL as reachable from the client.
    pub url: String,
    pub token: String,
    /// What the server's pokes to you carry ([`PokeMessage`]): yours alone.
    /// Absent on older servers, which don't poke.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poke_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiError {
    pub error: String,
}

/// Room IDs are 1–64 ASCII letters, digits, `-`, `_` or `.`: safe in URLs,
/// file names and logs.
pub fn is_valid_room_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// The deployed LiveKit transcript topic, shared with earlier client releases.
pub const TRANSCRIPT_TOPIC: &str = "quipcall.transcript";
/// How long after a Mac stops transcribing (its `quipcall.transcribing`
/// claim goes) apps still take its lines: the last words, transcribed after
/// the claim goes. The web app mirrors it.
pub const LAST_WORDS_MS: u64 = 15_000;

/// The LiveKit topic the server pokes people on. Apps take a message on it
/// only when it carries the key the server gave them as they joined
/// ([`JoinInfo::poke_key`]), which nobody else in the call has. That it has
/// no sender isn't proof: LiveKit names the participant on everything a
/// participant sends, but the SDKs show one who has just left as nobody.
pub const POKE_TOPIC: &str = "cubie.poke";
/// The participant attribute that says someone stepped away from the call
/// (into another one) without leaving it: "1". Everyone's app shows it.
pub const AWAY: &str = "cubie.away";
/// How long a poke stays on show if nothing takes it back: the server tells
/// when the call it's for is over, and this is for when it can't.
pub const POKE_LIFETIME_MS: u64 = 600_000;

/// A message on [`POKE_TOPIC`], from the server to someone in a call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PokeMessage {
    /// `from` (a name) wants you in `room`, where a call is on.
    Poke {
        room: String,
        room_name: String,
        from: String,
        /// When, by the server's clock (unix ms).
        #[serde(default)]
        at: u64,
        /// Your [`JoinInfo::poke_key`].
        #[serde(default)]
        key: String,
    },
    /// The call in `room` is over: nobody is left to join. Takes back the
    /// pokes into it up to `at`; one sent since is for a call that's on again.
    Over {
        room: String,
        #[serde(default)]
        at: u64,
        #[serde(default)]
        key: String,
    },
}

/// A message on [`TRANSCRIPT_TOPIC`]. The Mac that transcribes a call sends
/// each line to everyone as it comes (drafts too), and the lines so far to
/// whoever joins late. Anyone can ask it to stop, or ask another Mac to
/// transcribe.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TranscriptMessage {
    Lines {
        lines: Vec<TranscriptLine>,
    },
    /// Stop transcribing this call, for everyone.
    Stop,
    /// Transcribe this call on your Mac. `handover`: the asker transcribes
    /// now, and stops once you've started.
    Ask {
        handover: bool,
        /// With `handover`: the asker's claim when they asked (the "when" in
        /// its `quipcall.transcribing`). The other Mac takes over only while
        /// that claim stands, so an ask outlives neither a Stop nor a
        /// restart. Older apps leave it out.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        claim: Option<u64>,
    },
    /// The answer to an [`TranscriptMessage::Ask`].
    Answer {
        accepted: bool,
    },
}

/// What someone said in a call, or a draft of it while they talk.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptLine {
    /// The utterance, per transcriber (see `by`). A later line with the same
    /// id replaces this one; a final one with no text takes a draft back.
    pub id: u64,
    /// The speaker's identity.
    pub speaker: String,
    /// When they began, unix milliseconds.
    pub at_ms: u64,
    pub text: String,
    /// Final; a draft until then.
    pub done: bool,
    /// The Mac that transcribed it (an identity): with `id`, what a line is
    /// known by, whoever relays it (history after a handover). Older apps
    /// leave it out; then it's the sender's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poke_messages_on_the_wire() {
        let poke = PokeMessage::Poke {
            room: "family".into(),
            room_name: "Family".into(),
            from: "Anna".into(),
            at: 1_762_700_000_000,
            key: "k".into(),
        };
        assert_eq!(
            serde_json::to_string(&poke).unwrap(),
            r#"{"type":"poke","room":"family","room_name":"Family","from":"Anna","at":1762700000000,"key":"k"}"#
        );
        // Without a key it reads, as one nobody may believe.
        assert_eq!(
            serde_json::from_str::<PokeMessage>(r#"{"type":"over","room":"family"}"#).unwrap(),
            PokeMessage::Over {
                room: "family".into(),
                at: 0,
                key: String::new(),
            }
        );
    }

    #[test]
    fn transcript_messages_on_the_wire() {
        let message = TranscriptMessage::Lines {
            lines: vec![TranscriptLine {
                id: 7,
                speaker: "anna-1f2e".into(),
                at_ms: 1_762_700_000_000,
                text: "Привет".into(),
                done: true,
                by: Some("boris-9a0b".into()),
            }],
        };
        let json = serde_json::to_string(&message).unwrap();
        assert!(
            json.starts_with(r#"{"type":"lines","lines":[{"id":7,"#),
            "{json}"
        );
        assert_eq!(
            serde_json::from_str::<TranscriptMessage>(&json).unwrap(),
            message
        );
        // From an app that doesn't say who transcribed it.
        let older = r#"{"type":"lines","lines":[{"id":7,"speaker":"anna","at_ms":1,"text":"Hi","done":true}]}"#;
        let TranscriptMessage::Lines { lines } = serde_json::from_str(older).unwrap() else {
            panic!("lines");
        };
        assert_eq!(lines[0].by, None);
        assert_eq!(
            serde_json::from_str::<TranscriptMessage>(r#"{"type":"stop"}"#).unwrap(),
            TranscriptMessage::Stop
        );
        assert_eq!(
            serde_json::to_string(&TranscriptMessage::Ask {
                handover: true,
                claim: Some(1700)
            })
            .unwrap(),
            r#"{"type":"ask","handover":true,"claim":1700}"#
        );
        assert_eq!(
            serde_json::from_str::<TranscriptMessage>(r#"{"type":"ask","handover":false}"#)
                .unwrap(),
            TranscriptMessage::Ask {
                handover: false,
                claim: None
            }
        );
    }
}
