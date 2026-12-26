//! Call links: one that opened the app (`cubie://`, or the site's own
//! through a universal link), or one pasted into it. Read and checked as the
//! Mac does (`cubie_protocol::CallLink`, `/api/entry`), so both say the same.

use cubie_protocol::{CallLink, Entry};
use serde_json::json;

use crate::{AppError, Client};

/// Where a call link leads.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum Link {
    /// A room's link: anyone it lets in joins.
    Room { id: String },
    /// A private room's invitation, for one person: taken when joining.
    Invite { token: String },
}

impl From<CallLink> for Link {
    fn from(link: CallLink) -> Self {
        match link {
            CallLink::Room(id) => Self::Room { id },
            CallLink::Invite(token) => Self::Invite { token },
        }
    }
}

/// What a link leads to, before anything is claimed.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct LinkCheck {
    /// The question to ask before joining: "Join “Design sync”?"
    pub question: String,
    /// Why it can't get you in, as a title and a sentence. With these there's
    /// nothing to join.
    pub refusal_title: Option<String>,
    pub refusal_detail: Option<String>,
}

#[uniffi::export]
impl Client {
    /// The call link in `text`: a link that opened the app, or what was
    /// pasted (the link alone, or the message it came in).
    pub fn find_link(&self, text: String) -> Option<Link> {
        CallLink::find(&text, &[self.server.as_str(), self.web.as_str()]).map(Link::from)
    }

    /// Ask the server where `link` leads, claiming nothing.
    pub async fn check_link(&self, link: Link) -> Result<LinkCheck, AppError> {
        let body = match &link {
            Link::Room { id } => json!({"room": id}),
            Link::Invite { token } => json!({"invite": token}),
        };
        let value = self.authorized("/entry", Some(body), "POST").await?;
        let entry: Entry = serde_json::from_value(value).map_err(anyhow::Error::from)?;
        let email = self.account().and_then(|a| a.email);
        let refusal = entry.refusal(email.as_deref());
        Ok(LinkCheck {
            question: format!("Join {}?", entry.call_name()),
            refusal_title: refusal.as_ref().map(|(title, _)| title.clone()),
            refusal_detail: refusal.map(|(_, detail)| detail),
        })
    }

    /// Ready to join: the room's id. An invitation is taken first, which
    /// makes you one of the room's people.
    pub async fn accept_link(&self, link: Link) -> Result<String, AppError> {
        let token = match link {
            Link::Room { id } => return Ok(id),
            Link::Invite { token } => token,
        };
        let value = self
            .authorized("/invites/redeem", Some(json!({"token": token})), "POST")
            .await?;
        match value["id"].as_str() {
            Some(id) if cubie_protocol::is_valid_room_id(id) => Ok(id.to_owned()),
            _ => Err(anyhow::anyhow!("The server’s answer makes no sense").into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_this_app_takes() {
        let client = Client::new(
            "http://127.0.0.1:8180".into(),
            "http://127.0.0.1:5273".into(),
            std::env::temp_dir()
                .join("cubie-mobile-links-test")
                .display()
                .to_string(),
        );
        assert_eq!(
            client.find_link("Join me: http://127.0.0.1:5273/?room=a1".into()),
            Some(Link::Room { id: "a1".into() })
        );
        assert_eq!(
            client.find_link("cubie://join/a1".into()),
            Some(Link::Room { id: "a1".into() })
        );
        assert_eq!(
            client.find_link("https://example.com/?room=a1".into()),
            None
        );
    }
}
