//! Call links: what people send to bring someone into a call. The apps read
//! them from a pasted link, and from the `cubie://` link the site hands over
//! when someone opens one in a browser.

use serde::Deserialize;

use crate::is_valid_room_id;

/// The production site and its aliases: a link on any of them leads to the
/// same room.
pub const SITES: &[&str] = &["cubiecall.com", "cubycall.com", "quipcall.com"];

/// What a call link leads to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallLink {
    /// `https://<site>/?room=<id>`, or `cubie://join/<id>`.
    Room(String),
    /// A private room's invitation, for one person:
    /// `https://<site>/#roomInvite=<token>`, or `cubie://invite/<token>`.
    Invite(String),
}

impl CallLink {
    /// The first call link in `text`: a link pasted alone, or inside the
    /// message it came in. `origins` are the app's own server and site, whose
    /// links it takes besides `cubie://` ones.
    pub fn find(text: &str, origins: &[&str]) -> Option<Self> {
        text.split_whitespace().find_map(|word| {
            let word = word
                .trim_matches(|c: char| "<>\"'()[]«»“”‘’".contains(c))
                .trim_end_matches(['.', ',', ';', ':', '!', '?']);
            Self::parse(word, origins)
        })
    }

    /// One link: `cubie://…`, or a page of the site, with or without
    /// `https://` in front.
    pub fn parse(url: &str, origins: &[&str]) -> Option<Self> {
        let (scheme, rest) = match url.split_once("://") {
            Some((scheme, rest)) => (scheme.to_ascii_lowercase(), rest),
            None => ("https".to_owned(), url),
        };
        match scheme.as_str() {
            "cubie" | "quipcall" => Self::app(rest),
            "https" | "http" => Self::site(rest, origins),
            _ => None,
        }
    }

    /// The same link for the app, as the site hands it over.
    pub fn app_url(&self) -> String {
        match self {
            Self::Room(id) => format!("cubie://join/{id}"),
            Self::Invite(token) => format!("cubie://invite/{token}"),
        }
    }

    fn app(rest: &str) -> Option<Self> {
        let (kind, rest) = rest.split_once('/')?;
        let value = rest.split(['/', '?', '#']).next()?;
        match kind.to_ascii_lowercase().as_str() {
            "join" | "open" => is_valid_room_id(value).then(|| Self::Room(value.to_owned())),
            "invite" => is_valid_token(value).then(|| Self::Invite(value.to_owned())),
            _ => None,
        }
    }

    fn site(rest: &str, origins: &[&str]) -> Option<Self> {
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, tail) = rest.split_at(end);
        if !is_ours(authority, origins) {
            return None;
        }
        let (tail, fragment) = tail.split_once('#').unwrap_or((tail, ""));
        let (path, query) = tail.split_once('?').unwrap_or((tail, ""));
        // The site's other pages (docs, downloads) aren't calls.
        if !matches!(path, "" | "/") {
            return None;
        }
        if let Some(token) = param(fragment, "roomInvite") {
            return is_valid_token(token).then(|| Self::Invite(token.to_owned()));
        }
        param(query, "room")
            .filter(|id| is_valid_room_id(id))
            .map(|id| Self::Room(id.to_owned()))
    }
}

/// The server's invitation tokens are 64 hex digits; this takes any
/// URL-safe one of a sensible length.
fn is_valid_token(token: &str) -> bool {
    (16..=128).contains(&token.len())
        && token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

fn param<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value)
}

/// `host[:port]`, lowercased and without `www.`. None with a user part, which
/// only ever makes a link look like it goes somewhere it doesn't.
fn host(authority: &str) -> Option<String> {
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let authority = authority.to_ascii_lowercase();
    Some(
        authority
            .strip_prefix("www.")
            .map_or(authority.clone(), str::to_owned),
    )
}

/// Whether `authority` is one of `origins`, or, when the app talks to the
/// production site, one of its aliases.
fn is_ours(authority: &str, origins: &[&str]) -> bool {
    let Some(theirs) = host(authority) else {
        return false;
    };
    let ours: Vec<String> = origins
        .iter()
        .filter_map(|origin| {
            let rest = origin.split_once("://").map_or(*origin, |(_, rest)| rest);
            host(rest.split(['/', '?', '#']).next()?)
        })
        .collect();
    ours.contains(&theirs)
        || (ours.iter().any(|h| SITES.contains(&h.as_str())) && SITES.contains(&theirs.as_str()))
}

/// What a link leads to, as `POST /api/entry` says without claiming
/// anything: the room, if you may see it, and whether you can get in.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Entry {
    /// `ready`, `invite` (an invitation you can take), `signin` (one for an
    /// account, or for another email), `private`, `used`, `expired`,
    /// `removed`, `full` (a call for two, taken) or `unavailable`.
    pub state: String,
    #[serde(default)]
    pub room: Option<EntryRoom>,
    /// The email a member's invitation is for, when it isn't yours.
    #[serde(default, rename = "inviteEmail")]
    pub invite_email: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct EntryRoom {
    pub id: String,
    pub name: String,
    /// `direct`, `public` or `private`.
    #[serde(default)]
    pub kind: String,
    /// Whose room it is.
    #[serde(default)]
    pub host: Option<String>,
    /// Yours.
    #[serde(default)]
    pub mine: bool,
}

impl Entry {
    /// What to call the call in a question: "Anna’s call", "Design sync".
    pub fn call_name(&self) -> String {
        let Some(room) = &self.room else {
            return "this call".into();
        };
        let host = room
            .host
            .as_deref()
            .and_then(|h| h.split_whitespace().next())
            .filter(|h| !h.is_empty());
        match (room.kind.as_str(), room.mine, host) {
            ("direct", true, _) => "your call".into(),
            ("direct", false, Some(host)) => format!("{host}’s call"),
            ("direct", false, None) => "this call".into(),
            _ => format!("“{}”", room.name),
        }
    }

    /// Why this link can't get you in, as a title and a sentence; None when
    /// it can. `email`: the account you're signed in with.
    pub fn refusal(&self, email: Option<&str>) -> Option<(String, String)> {
        let you = email.unwrap_or("your account");
        let (title, detail) = match self.state.as_str() {
            "ready" | "invite" => return None,
            "signin" => match &self.invite_email {
                Some(invited) => (
                    "This invitation is for another email".into(),
                    format!(
                        "It’s for {invited}, and you’re signed in as {you}. Sign in with {invited} to use it."
                    ),
                ),
                None => (
                    "Sign in to join".into(),
                    "This call is private. Sign in with your account to use the invitation.".into(),
                ),
            },
            "private" => (
                "You need an invitation".into(),
                format!("This call is private. Ask the person who sent the link to invite {you}."),
            ),
            "used" => (
                "This invitation was already used".into(),
                "Each one works for one person. Ask for a new one.".into(),
            ),
            "expired" => (
                "This invitation has expired".into(),
                "Ask the person who invited you for a new link.".into(),
            ),
            "removed" => (
                "You no longer have access".into(),
                "The room’s owner removed you. Ask them if you need to come back.".into(),
            ),
            "full" => (
                "This call is for two".into(),
                "Someone else already joined it.".into(),
            ),
            _ => (
                "This call has ended".into(),
                "Or the link is incomplete. Ask the person who invited you for a new one.".into(),
            ),
        };
        Some((title, detail))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGINS: &[&str] = &["https://cubiecall.com"];
    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn room(id: &str) -> Option<CallLink> {
        Some(CallLink::Room(id.into()))
    }

    #[test]
    fn app_links() {
        let parse = |url: &str| CallLink::parse(url, &[]);
        assert_eq!(parse("cubie://join/quick-1a2b3c4d"), room("quick-1a2b3c4d"));
        assert_eq!(parse("cubie://join/room-1-ab12/"), room("room-1-ab12"));
        assert_eq!(parse("cubie://join/spike?x=1"), room("spike"));
        assert_eq!(parse("cubie://open/spike"), room("spike"));
        assert_eq!(parse("quipcall://join/spike"), room("spike"));
        assert_eq!(
            parse(&format!("cubie://invite/{TOKEN}")),
            Some(CallLink::Invite(TOKEN.into()))
        );
        assert_eq!(parse("cubie://open/"), None);
        assert_eq!(parse("cubie://join/"), None);
        assert_eq!(parse("cubie://join/a%20b"), None);
        assert_eq!(parse("cubie://invite/short"), None);
        assert_eq!(parse("cubie://signed-in"), None);
        assert_eq!(parse("ftp://join/spike"), None);
    }

    #[test]
    fn site_links() {
        let parse = |url: &str| CallLink::parse(url, ORIGINS);
        assert_eq!(parse("https://cubiecall.com/?room=spike"), room("spike"));
        assert_eq!(parse("https://cubiecall.com?room=spike"), room("spike"));
        assert_eq!(
            parse("https://www.CubieCall.com/?x=1&room=spike"),
            room("spike")
        );
        assert_eq!(parse("cubiecall.com/?room=spike"), room("spike"));
        // The aliases are the same site.
        assert_eq!(parse("https://quipcall.com/?room=spike"), room("spike"));
        assert_eq!(parse("https://cubycall.com/?room=spike"), room("spike"));
        assert_eq!(
            parse(&format!(
                "https://cubiecall.com/#roomInvite={TOKEN}&emailProof=abc"
            )),
            Some(CallLink::Invite(TOKEN.into()))
        );
        // Not a call, or not ours.
        assert_eq!(parse("https://cubiecall.com/"), None);
        assert_eq!(parse("https://cubiecall.com/docs/?room=spike"), None);
        assert_eq!(parse("https://cubiecall.com/#accountInvite=abc"), None);
        assert_eq!(parse("https://example.com/?room=spike"), None);
        assert_eq!(parse("https://cubiecall.com.example.com/?room=spike"), None);
        assert_eq!(parse("https://cubiecall.com@example.com/?room=spike"), None);
        assert_eq!(parse("https://cubiecall.com/?room=a%20b"), None);
    }

    #[test]
    fn a_self_hosted_app_takes_its_own_site_only() {
        let origins = &["https://calls.example.org", "http://127.0.0.1:5273/"];
        let parse = |url: &str| CallLink::parse(url, origins);
        assert_eq!(parse("https://calls.example.org/?room=a1"), room("a1"));
        assert_eq!(parse("http://127.0.0.1:5273/?room=a1"), room("a1"));
        assert_eq!(parse("http://127.0.0.1:5173/?room=a1"), None);
        assert_eq!(parse("https://cubiecall.com/?room=a1"), None);
    }

    #[test]
    fn a_link_inside_a_message() {
        let find = |text: &str| CallLink::find(text, ORIGINS);
        assert_eq!(
            find("Join my call: https://cubiecall.com/?room=spike."),
            room("spike")
        );
        assert_eq!(
            find("  <https://cubiecall.com/?room=spike>\n"),
            room("spike")
        );
        assert_eq!(find("(cubie://join/spike)"), room("spike"));
        assert_eq!(find("spike"), None);
        assert_eq!(find(""), None);
    }

    #[test]
    fn the_handover_reads_back() {
        for link in [
            CallLink::Room("spike".into()),
            CallLink::Invite(TOKEN.into()),
        ] {
            assert_eq!(CallLink::parse(&link.app_url(), &[]), Some(link));
        }
    }

    #[test]
    fn entries_as_the_server_sends_them() {
        let entry: Entry = serde_json::from_str(
            r#"{"state":"ready","room":{"id":"a1","name":"Anna & Max","kind":"direct","icon":null,"host":"Anna Bell","mine":false}}"#,
        )
        .unwrap();
        assert_eq!(entry.call_name(), "Anna’s call");
        assert_eq!(entry.refusal(None), None);
        let entry: Entry = serde_json::from_str(
            r#"{"state":"ready","room":{"id":"a1","name":"Design","kind":"public","host":"Anna","mine":false}}"#,
        )
        .unwrap();
        assert_eq!(entry.call_name(), "“Design”");
        let entry: Entry = serde_json::from_str(
            r#"{"state":"signin","room":{"id":"a1","name":"Design","kind":"private"},"inviteEmail":"max@example.com"}"#,
        )
        .unwrap();
        let (title, detail) = entry.refusal(Some("me@example.com")).unwrap();
        assert_eq!(title, "This invitation is for another email");
        assert!(detail.contains("max@example.com") && detail.contains("me@example.com"));
        let entry: Entry = serde_json::from_str(r#"{"state":"expired"}"#).unwrap();
        assert_eq!(entry.call_name(), "this call");
        assert_eq!(
            entry.refusal(None).unwrap().0,
            "This invitation has expired"
        );
    }
}
