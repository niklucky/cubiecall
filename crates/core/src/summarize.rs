//! Call summaries, written by a language model the user picks, with their
//! own key: Claude through Anthropic's Messages API, and everything else
//! through the OpenAI-compatible chat completions API that OpenAI, DeepSeek,
//! GLM (Z.ai) and local servers (Ollama, LM Studio, llama.cpp) all speak.
//!
//! The transcript goes from this computer straight to the provider; the
//! Cubie server never sees it. Model names change often, so each provider
//! has a default and [`models`] asks the provider for the rest.

use std::sync::OnceLock;
use std::time::Duration;

use anyhow::Context as _;
use serde_json::{Value, json};

/// How a provider is spoken to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Api {
    /// `POST /v1/messages`.
    Anthropic,
    /// `POST /chat/completions` under the base URL.
    OpenAi,
}

/// A provider offered in Settings.
#[derive(Debug, PartialEq, Eq)]
pub struct Provider {
    /// Stable: stored in settings and names the key in the Keychain.
    pub id: &'static str,
    pub name: &'static str,
    pub api: Api,
    /// Empty: the user gives one.
    pub base_url: &'static str,
    /// Models to offer, the usual choice first. Others can be typed in, or
    /// picked from what [`models`] lists.
    pub models: &'static [&'static str],
    /// The efforts the API takes, least first; empty if it takes none.
    /// Unset, the model's own default applies and nothing is sent.
    pub efforts: &'static [&'static str],
    /// Runs on this computer (or the user's own network): no key needed.
    pub local: bool,
    /// Where to get an API key.
    pub keys_at: &'static str,
}

pub const PROVIDERS: &[Provider] = &[
    Provider {
        id: "anthropic",
        name: "Claude",
        api: Api::Anthropic,
        base_url: "https://api.anthropic.com",
        // Sonnet is plenty for notes; Opus for those who want it.
        models: &["claude-sonnet-5-5", "claude-opus-5-5", "claude-haiku-5-5"],
        // `output_config.effort`.
        efforts: &["low", "medium", "high", "xhigh", "max"],
        local: false,
        keys_at: "https://platform.claude.com/settings/keys",
    },
    Provider {
        id: "openai",
        name: "OpenAI",
        api: Api::OpenAi,
        base_url: "https://api.openai.com/v1",
        models: &["gpt-5.5"],
        // `reasoning_effort`, as reasoning models take it.
        efforts: &["low", "medium", "high"],
        local: false,
        keys_at: "https://platform.openai.com/api-keys",
    },
    Provider {
        id: "deepseek",
        name: "DeepSeek",
        api: Api::OpenAi,
        base_url: "https://api.deepseek.com",
        models: &["deepseek-v4-flash", "deepseek-v4-pro"],
        efforts: &[],
        local: false,
        keys_at: "https://platform.deepseek.com/api_keys",
    },
    Provider {
        id: "glm",
        name: "GLM",
        api: Api::OpenAi,
        base_url: "https://api.z.ai/api/paas/v4",
        models: &["glm-5.3"],
        efforts: &[],
        local: false,
        keys_at: "https://z.ai/manage-apikey/apikey-list",
    },
    // Not offered yet: to be tuned and tested (context size, speed).
    // Provider {
    //     id: "local",
    //     name: "Local model",
    //     api: Api::OpenAi,
    //     base_url: "http://localhost:11434/v1",
    //     models: &[],
    //     efforts: &[],
    //     local: true,
    //     keys_at: "",
    // },
    Provider {
        id: "custom",
        name: "Other",
        api: Api::OpenAi,
        base_url: "",
        models: &[],
        efforts: &[],
        local: false,
        keys_at: "",
    },
];

pub fn provider(id: &str) -> Option<&'static Provider> {
    PROVIDERS.iter().find(|p| p.id == id)
}

/// Where a request goes, as set up in Settings.
#[derive(Clone, Debug)]
pub struct Endpoint {
    pub api: Api,
    /// Without a trailing slash.
    pub base_url: String,
    pub key: Option<String>,
    pub model: String,
    /// One of the provider's [`Provider::efforts`]; `None` for the model's
    /// default.
    pub effort: Option<String>,
}

/// The call being summarized.
#[derive(Clone, Debug, Default)]
pub struct CallInfo {
    /// The room's name.
    pub room: String,
    /// When, in words: "Wednesday, 10:02".
    pub when: String,
    /// "34 min".
    pub length: String,
    pub people: Vec<String>,
    /// One line per utterance: `[10:02] Anna: …`.
    pub transcript: String,
    /// The user's own additions to the instructions.
    pub instructions: String,
}

/// How the summary is laid out, which Home relies on: headings start with
/// `## `, list items with `• `.
const SYSTEM: &str = "\
You summarize calls from their transcripts. The transcript comes from \
speech recognition, so it has mistakes: read misheard words for what was \
meant when that's clear, and leave out what you can't make sense of. \
Never add anything that wasn't said.

Write in the language most of the call was spoken in. Plain text, no \
Markdown: each heading on its own line starting with \"## \", each list \
item on its own line starting with \"• \". No preamble, no closing remarks.

Sections, with headings in the call's language, each left out when the \
call had nothing for it:
## Summary: two to four sentences on what the call was about and where \
it ended up.
## Decisions: what was agreed.
## Action items: \"Who: what\", with the deadline if one was said.
## Open questions: what was left unanswered.
## Highlights by person: one item per speaker who said something of \
substance, starting with their name.

Keep it short: someone who missed the call should get it in a minute.";

fn client() -> anyhow::Result<&'static reqwest::Client> {
    static CLIENT: OnceLock<Result<reqwest::Client, reqwest::Error>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            // A local model on a laptop can take minutes over an hour's call.
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(600))
                .build()
        })
        .as_ref()
        .map_err(|e| anyhow::anyhow!("{e}"))
}

/// Summarize a call. Plain text, laid out as [`SYSTEM`] asks.
pub fn summarize(
    endpoint: Endpoint,
    call: CallInfo,
) -> impl Future<Output = anyhow::Result<String>> + Send + 'static {
    let mut system = SYSTEM.to_owned();
    let extra = call.instructions.trim();
    if !extra.is_empty() {
        system.push_str("\n\nThe reader also asks: ");
        system.push_str(extra);
    }
    let user = format!(
        "Call: {}\nWhen: {} ({})\nPeople: {}\n\n<transcript>\n{}\n</transcript>",
        call.room,
        call.when,
        call.length,
        call.people.join(", "),
        call.transcript.trim()
    );
    on_runtime(async move {
        let text = complete(&endpoint, &system, &user, 16_000).await?;
        let text = tidy(&text);
        anyhow::ensure!(!text.is_empty(), "{} answered with nothing", endpoint.model);
        Ok(text)
    })
}

/// A tiny request, to see that the key, address and model work.
pub fn check(endpoint: Endpoint) -> impl Future<Output = anyhow::Result<()>> + Send + 'static {
    on_runtime(async move {
        complete(
            &endpoint,
            "Answer with the single word OK.",
            "Are you there?",
            // Room for a model that thinks before it answers.
            2_000,
        )
        .await
        .map(drop)
    })
}

/// The models the provider offers, sorted.
pub fn models(
    endpoint: Endpoint,
) -> impl Future<Output = anyhow::Result<Vec<String>>> + Send + 'static {
    on_runtime(async move {
        let url = match endpoint.api {
            Api::Anthropic => format!("{}/v1/models?limit=100", endpoint.base_url),
            Api::OpenAi => format!("{}/models", endpoint.base_url),
        };
        let request = authorized(client()?.get(url), &endpoint).timeout(Duration::from_secs(20));
        let body = send(request).await?;
        let mut ids: Vec<String> = body["data"]
            .as_array()
            // Ollama's own API, for a base URL without /v1.
            .or_else(|| body["models"].as_array())
            .context("no list of models in the answer")?
            .iter()
            .filter_map(|m| m["id"].as_str().or_else(|| m["name"].as_str()))
            .map(str::to_owned)
            .collect();
        ids.sort();
        Ok(ids)
    })
}

/// Runs `f` on the app's tokio runtime, so any executor can await it.
async fn on_runtime<T: Send + 'static>(
    f: impl Future<Output = anyhow::Result<T>> + Send + 'static,
) -> anyhow::Result<T> {
    crate::runtime()?.spawn(f).await?
}

fn authorized(request: reqwest::RequestBuilder, endpoint: &Endpoint) -> reqwest::RequestBuilder {
    let key = endpoint.key.as_deref().filter(|k| !k.is_empty());
    match (endpoint.api, key) {
        (Api::Anthropic, Some(key)) => request
            .header("x-api-key", key)
            .header("anthropic-version", "2026-10-21"),
        (Api::Anthropic, None) => request.header("anthropic-version", "2026-10-21"),
        (Api::OpenAi, Some(key)) => request.bearer_auth(key),
        (Api::OpenAi, None) => request,
    }
}

async fn complete(
    endpoint: &Endpoint,
    system: &str,
    user: &str,
    max_tokens: u32,
) -> anyhow::Result<String> {
    anyhow::ensure!(!endpoint.base_url.is_empty(), "no address set");
    anyhow::ensure!(!endpoint.model.is_empty(), "no model chosen");
    let http = client()?;
    match endpoint.api {
        Api::Anthropic => {
            let mut body = json!({
                "model": endpoint.model,
                "max_tokens": max_tokens,
                "system": system,
                "messages": [{"role": "user", "content": user}],
            });
            if let Some(effort) = &endpoint.effort {
                body["output_config"] = json!({ "effort": effort });
            }
            let mut request = http.post(format!("{}/v1/messages", endpoint.base_url));
            // A declined request is retried on another model by the API.
            if FALLBACKS.contains(&endpoint.model.as_str()) {
                body["fallbacks"] = json!("default");
                request = request.header("anthropic-beta", "server-side-fallback-2026-07-01");
            }
            let answer = send(authorized(request, endpoint).json(&body)).await?;
            if answer["stop_reason"] == "refusal" {
                let why = answer["stop_details"]["explanation"].as_str().unwrap_or("");
                anyhow::bail!("{} declined to summarize this call. {why}", endpoint.model);
            }
            let text: String = answer["content"]
                .as_array()
                .context("no content in the answer")?
                .iter()
                .filter(|b| b["type"] == "text")
                .filter_map(|b| b["text"].as_str())
                .collect();
            Ok(text)
        }
        Api::OpenAi => {
            let mut body = json!({
                "model": endpoint.model,
                "messages": [
                    {"role": "system", "content": system},
                    {"role": "user", "content": user},
                ],
            });
            if let Some(effort) = &endpoint.effort {
                body["reasoning_effort"] = json!(effort);
            }
            let request = http.post(format!("{}/chat/completions", endpoint.base_url));
            let answer = send(authorized(request, endpoint).json(&body)).await?;
            let choice = &answer["choices"][0];
            let text = choice["message"]["content"]
                .as_str()
                .context("no message in the answer")?;
            Ok(text.to_owned())
        }
    }
}

/// Models that take the API's server-side fallback on a refusal.
const FALLBACKS: &[&str] = &[
    "claude-opus-5-5",
    "claude-opus-5",
    "claude-sonnet-5-5",
    "claude-fable-5-2",
    "claude-fable-5-1",
];

async fn send(request: reqwest::RequestBuilder) -> anyhow::Result<Value> {
    let response = request.send().await.map_err(|e| {
        if e.is_connect() {
            anyhow::anyhow!("can't connect: is the address right, and the server running?")
        } else if e.is_timeout() {
            anyhow::anyhow!("no answer in time")
        } else {
            anyhow::anyhow!("{e}")
        }
    })?;
    let status = response.status();
    let body: Value = response.json().await.unwrap_or(Value::Null);
    if status.is_success() {
        return Ok(body);
    }
    // Anthropic: {"error": {"message"}}; OpenAI and most others the same;
    // some local servers a bare {"error": "…"}.
    let said = body["error"]["message"]
        .as_str()
        .or_else(|| body["error"].as_str())
        .or_else(|| body["message"].as_str());
    Err(match (status.as_u16(), said) {
        (401 | 403, _) => anyhow::anyhow!("the API key was refused"),
        (404, Some(said)) => anyhow::anyhow!("not found: {said}"),
        (404, None) => anyhow::anyhow!("not found: check the address and the model"),
        (429, _) => anyhow::anyhow!("too many requests, or the account is out of credit"),
        (_, Some(said)) => anyhow::anyhow!("{said}"),
        (code, None) => anyhow::anyhow!("the provider answered {code}"),
    })
}

/// The answer without a reasoning model's `<think>` part, stray Markdown
/// emphasis, or blank lines at either end.
fn tidy(text: &str) -> String {
    let mut text = text.to_owned();
    while let (Some(start), Some(end)) = (text.find("<think>"), text.find("</think>")) {
        if end < start {
            break;
        }
        text.replace_range(start..end + "</think>".len(), "");
    }
    text.lines()
        .map(|line| {
            let line = line.trim_end().replace("**", "");
            match line
                .trim_start()
                .strip_prefix("- ")
                .or_else(|| line.trim_start().strip_prefix("* "))
            {
                Some(item) => format!("• {item}"),
                None => line,
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};

    /// Answers one request with `status` and `body`; hands back the
    /// request's head and body.
    fn serve(
        status: u16,
        body: &'static str,
    ) -> (String, std::thread::JoinHandle<(String, String)>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut head = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                    length = n.trim().parse().unwrap();
                }
                if line == "\r\n" {
                    break;
                }
                head.push_str(&line);
            }
            let mut sent = vec![0; length];
            reader.read_exact(&mut sent).unwrap();
            let mut stream = stream;
            write!(
                stream,
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            (head, String::from_utf8(sent).unwrap())
        });
        (url, handle)
    }

    fn call() -> CallInfo {
        CallInfo {
            room: "Design".into(),
            when: "Today, 10:02".into(),
            length: "12 min".into(),
            people: vec!["Anna".into(), "Max".into()],
            transcript: "[10:02] Anna: Ship on Friday.".into(),
            instructions: "Keep it short.".into(),
        }
    }

    fn block<T>(f: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(f)
    }

    #[test]
    fn openai_compatible() {
        let (url, server) = serve(
            200,
            r###"{"choices":[{"message":{"content":"<think>hm</think>## Summary\n- Ship Friday."}}]}"###,
        );
        let text = block(summarize(
            Endpoint {
                api: Api::OpenAi,
                base_url: format!("{url}/v1"),
                key: Some("sk-test".into()),
                model: "deepseek-v4-flash".into(),
                effort: None,
            },
            call(),
        ))
        .unwrap();
        assert_eq!(text, "## Summary\n• Ship Friday.");
        let (head, body) = server.join().unwrap();
        assert!(head.starts_with("POST /v1/chat/completions "), "{head}");
        assert!(
            head.to_lowercase()
                .contains("authorization: bearer sk-test")
        );
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["model"], "deepseek-v4-flash");
        assert!(body.get("reasoning_effort").is_none());
        assert!(
            body["messages"][0]["content"]
                .as_str()
                .unwrap()
                .contains("Keep it short.")
        );
        assert!(
            body["messages"][1]["content"]
                .as_str()
                .unwrap()
                .contains("Anna: Ship on Friday.")
        );
    }

    #[test]
    fn anthropic() {
        let (url, server) = serve(
            200,
            r###"{"stop_reason":"end_turn","content":[{"type":"thinking","thinking":""},{"type":"text","text":"## Summary\nShip Friday."}]}"###,
        );
        let text = block(summarize(
            Endpoint {
                api: Api::Anthropic,
                base_url: url,
                key: Some("sk-ant".into()),
                model: "claude-sonnet-5-5".into(),
                effort: Some("low".into()),
            },
            call(),
        ))
        .unwrap();
        assert_eq!(text, "## Summary\nShip Friday.");
        let (head, body) = server.join().unwrap();
        let head = head.to_lowercase();
        assert!(head.starts_with("post /v1/messages "), "{head}");
        assert!(head.contains("x-api-key: sk-ant"));
        assert!(head.contains("anthropic-version: 2026-10-21"));
        assert!(head.contains("anthropic-beta: server-side-fallback-2026-07-01"));
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["fallbacks"], "default");
        assert_eq!(body["model"], "claude-sonnet-5-5");
        assert_eq!(body["output_config"]["effort"], "low");
        assert!(body.get("temperature").is_none());
    }

    #[test]
    fn errors_in_words() {
        let (url, _server) = serve(401, r#"{"error":{"message":"invalid x-api-key"}}"#);
        let endpoint = Endpoint {
            api: Api::Anthropic,
            base_url: url,
            key: Some("wrong".into()),
            model: "claude-haiku-5-5".into(),
            effort: None,
        };
        let e = block(check(endpoint)).unwrap_err();
        assert_eq!(e.to_string(), "the API key was refused");
        let (url, server) = serve(400, r#"{"error":"model 'nope' not found"}"#);
        let endpoint = Endpoint {
            api: Api::OpenAi,
            base_url: url,
            key: None,
            model: "nope".into(),
            effort: Some("high".into()),
        };
        let e = block(check(endpoint)).unwrap_err();
        assert_eq!(e.to_string(), "model 'nope' not found");
        let (_, body) = server.join().unwrap();
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["reasoning_effort"], "high");
    }

    #[test]
    fn lists_models() {
        let (url, server) = serve(200, r#"{"data":[{"id":"qwen3:8b"},{"id":"llama3.2"}]}"#);
        let ids = block(models(Endpoint {
            api: Api::OpenAi,
            base_url: format!("{url}/v1"),
            key: None,
            model: String::new(),
            effort: None,
        }))
        .unwrap();
        assert_eq!(ids, ["llama3.2", "qwen3:8b"]);
        let (head, _) = server.join().unwrap();
        assert!(head.starts_with("GET /v1/models "), "{head}");
    }

    #[test]
    fn tidies_what_models_add() {
        assert_eq!(
            tidy("<think>hmm</think>\n## Summary\n- **Ship** it\n* Later\n\n"),
            "## Summary\n• Ship it\n• Later"
        );
    }
}
