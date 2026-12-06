//! Call summaries, written by a language model the user picks, with their
//! own key: Claude through Anthropic's Messages API, and everything else
//! through the OpenAI-compatible chat completions API that OpenAI, Gemini,
//! OpenRouter, DeepSeek, GLM (Z.ai) and local servers (Ollama, LM Studio,
//! llama.cpp) all speak.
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
    /// What each family of models takes as effort (Anthropic's
    /// `output_config.effort`, everyone else's `reasoning_effort`), for when
    /// the provider doesn't say itself. A model in none takes none: nothing
    /// is sent, and the model's own default applies.
    pub families: &'static [Family],
    /// Runs on this computer (or the user's own network): no key needed.
    pub local: bool,
    /// Where to get an API key.
    pub keys_at: &'static str,
}

/// Models whose id is `prefix`, or starts with it and a dash, and the
/// efforts they take, least first.
#[derive(Debug, PartialEq, Eq)]
pub struct Family {
    pub prefix: &'static str,
    pub efforts: &'static [&'static str],
}

const fn family(prefix: &'static str, efforts: &'static [&'static str]) -> Family {
    Family { prefix, efforts }
}

/// Every effort any provider takes, least first: the order chips are shown in.
pub const EFFORTS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max"];

const CLAUDE: &[&str] = &["low", "medium", "high", "xhigh", "max"];
/// GPT-6 and 5.6: thinking can be turned off.
const GPT_6: &[&str] = &["none", "low", "medium", "high", "xhigh", "max"];
/// GPT-6.2, 6.1 Sol and 6 Astra always think.
const GPT_THINKS: &[&str] = &["low", "medium", "high", "xhigh", "max"];
const GPT_5: &[&str] = &["none", "low", "medium", "high", "xhigh"];
const GPT_PRO: &[&str] = &["medium", "high", "xhigh"];

pub const PROVIDERS: &[Provider] = &[
    Provider {
        id: "anthropic",
        name: "Claude",
        api: Api::Anthropic,
        base_url: "https://api.anthropic.com",
        // Sonnet is plenty for notes; Opus for those who want it.
        models: &["claude-sonnet-5-5", "claude-opus-5-5", "claude-haiku-5-5"],
        // Anthropic lists each model's efforts too, and that wins.
        families: &[
            family("claude-haiku-4", &[]),
            family("claude-opus-4-5", &["low", "medium", "high"]),
            family("claude-opus-4-6", &["low", "medium", "high", "max"]),
            family("claude-sonnet-4-6", &["low", "medium", "high", "max"]),
            family("claude-opus-4-7", CLAUDE),
            family("claude-opus-4-8", CLAUDE),
            family("claude-opus-5", CLAUDE),
            family("claude-sonnet-5", CLAUDE),
            family("claude-haiku-5", CLAUDE),
            family("claude-fable-5", CLAUDE),
            family("claude-mythos-5", CLAUDE),
        ],
        local: false,
        keys_at: "https://platform.claude.com/settings/keys",
    },
    Provider {
        id: "openai",
        name: "OpenAI",
        api: Api::OpenAi,
        base_url: "https://api.openai.com/v1",
        // Sol is plenty for notes; Astra the flagship, Terra and Luna cheaper.
        models: &[
            "gpt-6.2-sol",
            "gpt-6.2-astra",
            "gpt-6.1-terra",
            "gpt-6-luna",
        ],
        // Longer prefixes first: `gpt-5.5` would take `gpt-5.5-pro` too.
        families: &[
            family("gpt-6.2-astra", GPT_THINKS),
            family("gpt-6.2-sol", GPT_THINKS),
            family("gpt-6.1-terra", GPT_6),
            family("gpt-6.1-sol", GPT_THINKS),
            family("gpt-6-astra", GPT_THINKS),
            family("gpt-6-sol", GPT_6),
            family("gpt-6-luna", GPT_6),
            family("gpt-5.6-sol", GPT_6),
            family("gpt-5.6-terra", GPT_6),
            family("gpt-5.6-luna", GPT_6),
            family("gpt-5.5-pro", GPT_PRO),
            family("gpt-5.5", GPT_5),
            family("gpt-5.4-pro", GPT_PRO),
            family("gpt-5.4", GPT_5),
            family("gpt-5.2-pro", GPT_PRO),
            family("gpt-5.2-codex", &["low", "medium", "high", "xhigh"]),
            family("gpt-5.2", GPT_5),
            family("gpt-5.1-codex-max", &["low", "medium", "high", "xhigh"]),
            family("gpt-5.1-codex", &["low", "medium", "high"]),
            family("gpt-5.1", &["none", "low", "medium", "high"]),
            family("gpt-5-pro", &["high"]),
            family("gpt-5", &["minimal", "low", "medium", "high"]),
        ],
        local: false,
        keys_at: "https://platform.openai.com/api-keys",
    },
    Provider {
        id: "deepseek",
        name: "DeepSeek",
        api: Api::OpenAi,
        base_url: "https://api.deepseek.com",
        models: &["deepseek-flash", "deepseek-v4-pro"],
        // Pro takes `low` as `high`.
        families: &[
            family("deepseek-flash", &["none", "low", "high", "max"]),
            family("deepseek-v4-flash", &["none", "low", "high", "max"]),
            family("deepseek-v4-pro", &["none", "high", "max"]),
        ],
        local: false,
        keys_at: "https://platform.deepseek.com/api_keys",
    },
    Provider {
        id: "glm",
        name: "GLM",
        api: Api::OpenAi,
        base_url: "https://api.z.ai/api/paas/v4",
        models: &["glm-5.4", "glm-5.3-flash"],
        // Older ones only turn thinking on and off.
        families: &[
            family("glm-5.4", &["low", "high", "max"]),
            family("glm-5.3", &["low", "high", "max"]),
            family("glm-5.2", &["none", "high", "max"]),
        ],
        local: false,
        keys_at: "https://z.ai/manage-apikey/apikey-list",
    },
    Provider {
        id: "gemini",
        name: "Gemini",
        api: Api::OpenAi,
        // Google's OpenAI-compatible API.
        base_url: "https://generativelanguage.googleapis.com/v1beta/openai",
        models: &[
            "gemini-4-hydrogen",
            "gemini-4-carbon",
            "gemini-3.5-flash-lite",
        ],
        // Gemini 3 and later can't turn thinking off; 2.5 Flash-Lite can.
        families: &[
            family("gemini-4-hydrogen", &["low", "medium", "high", "xhigh"]),
            family("gemini-4-neon", &["low", "medium", "high", "xhigh"]),
            family("gemini-4-carbon", &["low", "medium", "high"]),
            family("gemini-4-argon", &["low", "medium", "high"]),
            family("gemini-3.8-flash", &["low", "medium", "high"]),
            family("gemini-3.7-flash", &["low", "medium", "high"]),
            family("gemini-3.6-flash", &["minimal", "low", "medium", "high"]),
            family("gemini-3.5-flash", &["minimal", "low", "medium", "high"]),
            family(
                "gemini-3.1-flash-lite",
                &["minimal", "low", "medium", "high"],
            ),
            family("gemini-3.1-pro", &["low", "medium", "high"]),
            family("gemini-2.5-flash-lite", &["none", "low", "medium", "high"]),
        ],
        local: false,
        keys_at: "https://aistudio.google.com/apikey",
    },
    Provider {
        id: "openrouter",
        name: "OpenRouter",
        api: Api::OpenAi,
        base_url: "https://openrouter.ai/api/v1",
        // Most providers' models under one key, named `<maker>/<model>`.
        models: &[
            "anthropic/claude-sonnet-5.5",
            "google/gemini-4-hydrogen",
            "openai/gpt-6.2-sol",
            "deepseek/deepseek-v4.1-flash",
        ],
        // OpenRouter lists what each model takes.
        families: &[],
        local: false,
        keys_at: "https://openrouter.ai/settings/keys",
    },
    // Not offered yet: to be tuned and tested (context size, speed).
    // Provider {
    //     id: "local",
    //     name: "Local model",
    //     api: Api::OpenAi,
    //     base_url: "http://localhost:11434/v1",
    //     models: &[],
    //     families: &[],
    //     local: true,
    //     keys_at: "",
    // },
    Provider {
        id: "custom",
        name: "Other",
        api: Api::OpenAi,
        base_url: "",
        models: &[],
        families: &[],
        local: false,
        keys_at: "",
    },
];

pub fn provider(id: &str) -> Option<&'static Provider> {
    PROVIDERS.iter().find(|p| p.id == id)
}

impl Provider {
    /// What `model` takes as effort, by its family; empty if none or unknown.
    pub fn efforts_of(&self, model: &str) -> &'static [&'static str] {
        self.families
            .iter()
            .find(|f| {
                model == f.prefix
                    || model
                        .strip_prefix(f.prefix)
                        .is_some_and(|rest| rest.starts_with('-'))
            })
            .map_or(&[], |f| f.efforts)
    }

    /// What `model` takes as effort: as the provider lists it if it says,
    /// else by its family.
    pub fn efforts_for(&self, model: &str, listed: Option<&[Listed]>) -> Vec<String> {
        let live = listed
            .and_then(|l| find_listed(l, model))
            .and_then(|m| m.efforts.clone());
        live.unwrap_or_else(|| {
            self.efforts_of(model)
                .iter()
                .map(|e| (*e).to_owned())
                .collect()
        })
    }

    /// A model to take the place of `gone`, which the provider no longer
    /// lists: one of the same kind (Opus, Flash, mini…) if there is one,
    /// else the usual one. Never one in `taken`.
    pub fn successor(&self, gone: &str, listed: &[Listed], taken: &[String]) -> Option<String> {
        const KINDS: &[&str] = &[
            "opus", "sonnet", "haiku", "fable", "flash", "pro", "mini", "nano",
        ];
        let words = |id: &str| -> Vec<String> {
            id.split(['-', '.', ':', '/', '_'])
                .map(str::to_lowercase)
                .collect()
        };
        let kind = words(gone)
            .into_iter()
            .find(|w| KINDS.contains(&w.as_str()));
        // OpenRouter's `<maker>/<model>`: one from the same maker.
        let maker = gone.split_once('/').map(|(m, _)| m);
        // Newest first: by when the provider says it came out, else as far
        // as names tell (`…-5-10` before `…-5-9`).
        let mut newest: Vec<&Listed> = listed.iter().collect();
        newest.sort_by(|a, b| {
            b.created
                .cmp(&a.created)
                .then_with(|| natural(&b.id, &a.id))
        });
        let candidates: Vec<&str> = self
            .models
            .iter()
            .copied()
            .chain(newest.iter().map(|m| m.id.as_str()))
            .filter(|c| *c != gone && is_listed(listed, c) && !taken.iter().any(|t| t == c))
            // OpenRouter's `:batch` copies answer later, in bulk: no use here.
            .filter(|c| !c.ends_with(":batch"))
            .filter(|c| maker.is_none_or(|m| c.split_once('/').is_some_and(|(cm, _)| cm == m)))
            .collect();
        kind.and_then(|k| candidates.iter().find(|c| words(c).contains(&k)))
            .or_else(|| candidates.iter().find(|c| self.models.contains(c)))
            .map(|c| (*c).to_owned())
    }
}

/// A model as its provider lists it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listed {
    pub id: String,
    /// The efforts it takes, least first, when the provider says (Anthropic
    /// does); `None` when it doesn't.
    pub efforts: Option<Vec<String>>,
    /// When it came out, in seconds since 1970, where the provider says.
    pub created: Option<i64>,
}

/// `a` and `b` compared with their numbers as numbers: `gpt-5.10` after
/// `gpt-5.9`.
fn natural(a: &str, b: &str) -> std::cmp::Ordering {
    let chunks = |s: &str| -> Vec<(bool, String)> {
        let mut out: Vec<(bool, String)> = Vec::new();
        for c in s.chars() {
            let digit = c.is_ascii_digit();
            match out.last_mut() {
                Some((d, chunk)) if *d == digit => chunk.push(c),
                _ => out.push((digit, c.to_string())),
            }
        }
        out
    };
    let (a, b) = (chunks(a), chunks(b));
    for (x, y) in a.iter().zip(&b) {
        let order = match (x, y) {
            ((true, x), (true, y)) => {
                let (x, y) = (x.trim_start_matches('0'), y.trim_start_matches('0'));
                x.len().cmp(&y.len()).then_with(|| x.cmp(y))
            }
            ((_, x), (_, y)) => x.cmp(y),
        };
        if order.is_ne() {
            return order;
        }
    }
    a.len().cmp(&b.len())
}

/// When a listed model came out: OpenAI's and OpenRouter's `created`
/// (seconds), Anthropic's `created_at` (`2026-02-17T00:00:00Z`, to the day).
fn created(model: &Value) -> Option<i64> {
    if let Some(secs) = model["created"].as_i64() {
        return Some(secs);
    }
    let date = model["created_at"].as_str()?.get(..10)?;
    let mut parts = date.split('-').map(|p| p.parse::<i64>().ok());
    let (y, m, d) = (parts.next()??, parts.next()??, parts.next()??);
    // Days since 1970 of a civil date (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146_097 + doe - 719_468) * 86_400)
}

/// `model` is among what the provider lists.
pub fn is_listed(listed: &[Listed], model: &str) -> bool {
    find_listed(listed, model).is_some()
}

/// `model` as the provider lists it: by its id, or as the alias of a dated
/// one (`claude-haiku-4-5` for `claude-haiku-4-5-20251001`).
pub fn find_listed<'a>(listed: &'a [Listed], model: &str) -> Option<&'a Listed> {
    // `20251001`, or OpenAI's `2025-10-01`.
    let date = |d: &str| {
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        match d.len() {
            8 => digits(d),
            10 => d.split('-').map(str::len).eq([4, 2, 2]) && d.split('-').all(digits),
            _ => false,
        }
    };
    let dated = |m: &&Listed| {
        m.id.strip_prefix(model)
            .and_then(|rest| rest.strip_prefix('-'))
            .is_some_and(date)
    };
    listed
        .iter()
        .find(|m| m.id == model)
        .or_else(|| listed.iter().find(dated))
}

/// Where a request goes, as set up in Settings.
#[derive(Clone)]
pub struct Endpoint {
    pub api: Api,
    /// Without a trailing slash.
    pub base_url: String,
    pub key: Option<String>,
    pub model: String,
    /// One of the efforts the model takes; `None` for its default.
    pub effort: Option<String>,
}

/// Without the key: an endpoint in a log mustn't put it there.
impl std::fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Endpoint")
            .field("api", &self.api)
            .field("base_url", &self.base_url)
            .field("key", &self.key.as_ref().map(|_| "…"))
            .field("model", &self.model)
            .field("effort", &self.effort)
            .finish()
    }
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
                // A redirect elsewhere would take the key (Anthropic's
                // header isn't one reqwest drops) and the transcript with it.
                .redirect(reqwest::redirect::Policy::custom(|attempt| {
                    let from = attempt.previous().last().map(|u| u.origin());
                    if attempt.previous().len() > 5 {
                        attempt.error("too many redirects")
                    } else if from.is_some_and(|o| o != attempt.url().origin()) {
                        attempt.stop()
                    } else {
                        attempt.follow()
                    }
                }))
                .build()
        })
        .as_ref()
        .map_err(|e| anyhow::anyhow!("{e}"))
}

/// A summary, and the model that wrote it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summarized {
    pub text: String,
    /// The one asked, or the one Anthropic fell back to when it declined.
    pub model: String,
}

/// Summarize a call. Plain text, laid out as [`SYSTEM`] asks.
pub fn summarize(
    endpoint: Endpoint,
    call: CallInfo,
) -> impl Future<Output = anyhow::Result<Summarized>> + Send + 'static {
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
        let answer = complete(&endpoint, &system, &user, 16_000).await?;
        let text = tidy(&answer.text);
        anyhow::ensure!(!text.is_empty(), "{} answered with nothing", endpoint.model);
        Ok(Summarized {
            text,
            model: answer.model.unwrap_or(endpoint.model),
        })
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
            4_000,
        )
        .await
        .and_then(|answer| {
            anyhow::ensure!(
                !answer.text.trim().is_empty(),
                "{} answered with nothing",
                endpoint.model
            );
            Ok(())
        })
    })
}

/// The models the provider offers, sorted by id.
pub fn models(
    endpoint: Endpoint,
) -> impl Future<Output = anyhow::Result<Vec<Listed>>> + Send + 'static {
    on_runtime(async move {
        let mut listed = Vec::new();
        let mut after: Option<String> = None;
        // Anthropic's comes in pages; a few are plenty.
        for _ in 0..5 {
            let url = match (endpoint.api, &after) {
                (Api::Anthropic, None) => format!("{}/v1/models?limit=100", endpoint.base_url),
                (Api::Anthropic, Some(id)) => {
                    format!("{}/v1/models?limit=100&after_id={id}", endpoint.base_url)
                }
                (Api::OpenAi, _) => format!("{}/models", endpoint.base_url),
            };
            let request =
                authorized(client()?.get(url), &endpoint).timeout(Duration::from_secs(20));
            let body = send(request, &endpoint).await?;
            let page = body["data"]
                .as_array()
                // Ollama's own API, for a base URL without /v1.
                .or_else(|| body["models"].as_array())
                .context("no list of models in the answer")?;
            listed.extend(page.iter().filter_map(|m| {
                let id = m["id"].as_str().or_else(|| m["name"].as_str())?;
                Some(Listed {
                    // Gemini's say `models/gemini-…`; requests take them bare.
                    id: id.strip_prefix("models/").unwrap_or(id).to_owned(),
                    efforts: efforts_listed(m),
                    created: created(m),
                })
            }));
            match body["last_id"].as_str() {
                Some(last) if endpoint.api == Api::Anthropic && body["has_more"] == true => {
                    after = Some(last.to_owned())
                }
                _ => break,
            }
        }
        listed.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(listed)
    })
}

/// The efforts a listed model takes, where the provider says: Anthropic
/// in `capabilities` (`{"effort": {"supported": true, "low": {"supported":
/// true}, …}}`), OpenRouter in `reasoning` (`{"supported_efforts": ["high",
/// "low"]}`; null for all, missing for none).
fn efforts_listed(model: &Value) -> Option<Vec<String>> {
    if let Some(reasoning) = model.get("reasoning").filter(|r| r.is_object()) {
        let takes = |e: &str| match reasoning.get("supported_efforts") {
            Some(Value::Array(all)) => all.iter().any(|a| a == e),
            Some(Value::Null) => e != "none" || reasoning["mandatory"] != true,
            _ => false,
        };
        return Some(
            EFFORTS
                .iter()
                .filter(|e| takes(e))
                .map(|e| (*e).to_owned())
                .collect(),
        );
    }
    let effort = model.get("capabilities")?.get("effort")?;
    if effort["supported"] != true {
        return Some(Vec::new());
    }
    Some(
        EFFORTS
            .iter()
            .filter(|e| effort[**e]["supported"] == true)
            .map(|e| (*e).to_owned())
            .collect(),
    )
}

/// Runs `f` on the app's tokio runtime, so any executor can await it.
/// Dropping the future (Cancel, or the window that asked closing) stops
/// the request too: a dropped tokio handle would leave it running.
async fn on_runtime<T: Send + 'static>(
    f: impl Future<Output = anyhow::Result<T>> + Send + 'static,
) -> anyhow::Result<T> {
    struct Abort(tokio::task::AbortHandle);
    impl Drop for Abort {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let task = crate::runtime()?.spawn(f);
    let _abort = Abort(task.abort_handle());
    task.await?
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

/// What a model answered, all of it.
struct Answer {
    text: String,
    /// The model that answered, where it isn't the one asked.
    model: Option<String>,
}

/// Why an answer stopped short, in words, or `None` if it didn't.
fn stopped_short(model: &str, reason: &Value) -> Option<String> {
    match reason.as_str()? {
        "max_tokens" | "length" => Some(format!(
            "{model} ran out of room before it finished: try a lower effort"
        )),
        "model_context_window_exceeded" => Some(format!(
            "the call is too long for {model} to read: try a model that reads more"
        )),
        // Azure's filter can stop an answer part way.
        "content_filter" => Some(format!(
            "{model}'s provider filtered the answer before it finished"
        )),
        _ => None,
    }
}

async fn complete(
    endpoint: &Endpoint,
    system: &str,
    user: &str,
    max_tokens: u32,
) -> anyhow::Result<Answer> {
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
            let answer = send(authorized(request, endpoint).json(&body), endpoint).await?;
            if answer["stop_reason"] == "refusal" {
                let why = answer["stop_details"]["explanation"].as_str().unwrap_or("");
                let why = scrub(why, endpoint);
                anyhow::bail!("{} declined to summarize this call. {why}", endpoint.model);
            }
            if let Some(short) = stopped_short(&endpoint.model, &answer["stop_reason"]) {
                anyhow::bail!(short);
            }
            let text: String = answer["content"]
                .as_array()
                .context("no content in the answer")?
                .iter()
                .filter(|b| b["type"] == "text")
                .filter_map(|b| b["text"].as_str())
                .collect();
            let model = answer["model"]
                .as_str()
                .filter(|m| *m != endpoint.model)
                .map(str::to_owned);
            Ok(Answer { text, model })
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
            // OpenAI's reasoning models (on Azure too) refuse `max_tokens`;
            // everyone else (DeepSeek, Gemini, OpenRouter, local servers)
            // takes it. A server that refuses it says so: asked again.
            let openai = origin(&endpoint.base_url).is_some_and(|o| {
                o == "https://api.openai.com"
                    || [
                        ".openai.azure.com",
                        ".cognitiveservices.azure.com",
                        ".ai.azure.com",
                    ]
                    .iter()
                    .any(|host| o.ends_with(host))
            });
            let mut limit = if openai {
                "max_completion_tokens"
            } else {
                "max_tokens"
            };
            let url = format!("{}/chat/completions", endpoint.base_url);
            let answer = loop {
                body[limit] = json!(max_tokens);
                let request = authorized(http.post(&url), endpoint).json(&body);
                match send(request, endpoint).await {
                    Err(e)
                        if limit == "max_tokens"
                            && e.downcast_ref::<Refused>().is_some_and(Refused::max_tokens) =>
                    {
                        body.as_object_mut().map(|b| b.remove(limit));
                        limit = "max_completion_tokens";
                    }
                    answer => break answer?,
                }
            };
            let choice = &answer["choices"][0];
            if let Some(why) = choice["message"]["refusal"]
                .as_str()
                .filter(|r| !r.is_empty())
            {
                let why = scrub(why, endpoint);
                anyhow::bail!("{} declined to summarize this call. {why}", endpoint.model);
            }
            if let Some(short) = stopped_short(&endpoint.model, &choice["finish_reason"]) {
                anyhow::bail!(short);
            }
            let text = choice["message"]["content"].as_str().unwrap_or_default();
            anyhow::ensure!(!text.is_empty(), "no message in the answer");
            Ok(Answer {
                text: text.to_owned(),
                model: None,
            })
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

/// `scheme://host[:port]` of `url`, as requests are kept to.
pub fn origin(url: &str) -> Option<String> {
    let url = reqwest::Url::parse(url.trim()).ok()?;
    url.has_host().then(|| url.origin().ascii_serialization())
}

/// Sends `request`; a failure comes back in words, with the provider's own
/// message cut short and the key taken out (some echo what they were sent).
async fn send(request: reqwest::RequestBuilder, endpoint: &Endpoint) -> anyhow::Result<Value> {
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
    // Gemini sometimes in a list; some local servers a bare {"error": "…"}.
    let said = body["error"]["message"]
        .as_str()
        .or_else(|| body[0]["error"]["message"].as_str())
        .or_else(|| body["error"].as_str())
        .or_else(|| body["message"].as_str())
        .map(|said| scrub(said, endpoint));
    let names_limit = said
        .as_deref()
        .is_some_and(|s| s.contains("max_completion_tokens"));
    let said = said.as_deref();
    let words = match (status.as_u16(), said) {
        (401, _) => "the API key was refused".into(),
        // Also a region, an account not verified, a model not enabled.
        (403, Some(said)) => format!("not allowed: {said}"),
        (403, None) => "the API key was refused, or isn't allowed this".into(),
        (404, Some(said)) => format!("not found: {said}"),
        (404, None) => "not found: check the address and the model".into(),
        (402, _) => "the account is out of credit".into(),
        (429, _) => "too many requests, or the account is out of credit".into(),
        (_, Some(said)) => said.to_owned(),
        (code, None) => format!("the provider answered {code}"),
    };
    Err(Refused {
        words,
        status: status.as_u16(),
        param: body["error"]["param"].as_str().map(str::to_owned),
        names_limit,
    }
    .into())
}

/// A request the provider turned down: in words, and what's needed to
/// decide whether to ask again.
#[derive(Debug)]
struct Refused {
    words: String,
    status: u16,
    /// OpenAI's `error.param`: the field it took issue with.
    param: Option<String>,
    /// The message points to `max_completion_tokens` instead.
    names_limit: bool,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.words)
    }
}

impl std::error::Error for Refused {}

impl Refused {
    /// The request was invalid for its `max_tokens`, and nothing else: it
    /// was never run, so asking again costs nothing twice.
    fn max_tokens(&self) -> bool {
        // A `max_tokens` too large is a 400 for it too, but asking again
        // without it wouldn't help: only one that points to the other field.
        self.status == 400
            && self.names_limit
            && self.param.as_deref().is_none_or(|p| p == "max_tokens")
    }
}

/// What a provider said, fit to show: the key taken out (some echo what
/// they were sent), then cut short. A key of a few letters (a local
/// server's placeholder) would take out pieces of words, and hides nothing.
fn scrub(said: &str, endpoint: &Endpoint) -> String {
    let said = match endpoint.key.as_deref().filter(|k| k.len() >= 4) {
        Some(key) => said.replace(key, "…"),
        None => said.to_owned(),
    };
    said.chars().take(300).collect()
}

/// The answer without a reasoning model's `<think>` part, stray Markdown
/// emphasis, or blank lines at either end.
fn tidy(text: &str) -> String {
    let mut text = text.to_owned();
    while let Some(start) = text.find("<think>") {
        let Some(end) = text[start..].find("</think>") else {
            break;
        };
        text.replace_range(start..start + end + "</think>".len(), "");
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
        let (url, all) = serve_all(&[(status, body)]);
        let one = std::thread::spawn(move || all.join().unwrap().remove(0));
        (url, one)
    }

    /// Answers requests in turn, one each; gives back what each sent.
    fn serve_all(
        answers: &[(u16, &'static str)],
    ) -> (String, std::thread::JoinHandle<Vec<(String, String)>>) {
        let answers = answers.to_vec();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            answers
                .into_iter()
                .map(|(status, body)| answer_one(&listener, status, body))
                .collect()
        });
        (url, handle)
    }

    fn answer_one(listener: &std::net::TcpListener, status: u16, body: &str) -> (String, String) {
        {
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
        }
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
        assert_eq!(text.text, "## Summary\n• Ship Friday.");
        assert_eq!(text.model, "deepseek-v4-flash");
        let (head, body) = server.join().unwrap();
        assert!(head.starts_with("POST /v1/chat/completions "), "{head}");
        assert!(
            head.to_lowercase()
                .contains("authorization: bearer sk-test")
        );
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["model"], "deepseek-v4-flash");
        assert!(body.get("reasoning_effort").is_none());
        assert_eq!(body["max_tokens"], 16_000);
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
            r###"{"model":"claude-sonnet-5","stop_reason":"end_turn","content":[{"type":"thinking","thinking":""},{"type":"text","text":"## Summary\nShip Friday."}]}"###,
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
        assert_eq!(text.text, "## Summary\nShip Friday.");
        // Declined and answered by the fallback: it's the one credited.
        assert_eq!(text.model, "claude-sonnet-5");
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
        let ids: Vec<_> = ids.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["llama3.2", "qwen3:8b"]);
        let (head, _) = server.join().unwrap();
        assert!(head.starts_with("GET /v1/models "), "{head}");
    }

    #[test]
    fn lists_claude_with_what_each_takes() {
        let (url, server) = serve(
            200,
            r#"{"data":[
                {"id":"claude-sonnet-5-5","capabilities":{"effort":{"supported":true,
                  "low":{"supported":true},"medium":{"supported":true},"high":{"supported":true},
                  "xhigh":{"supported":true},"max":{"supported":true}}}},
                {"id":"claude-haiku-4-5-20251001","capabilities":{"effort":{"supported":false}}},
                {"id":"claude-opus-4-5-20251101","capabilities":{"effort":{"supported":true,
                  "low":{"supported":true},"medium":{"supported":true},"high":{"supported":true},
                  "xhigh":{"supported":false},"max":{"supported":false}}}}
            ],"has_more":false,"last_id":"claude-opus-4-5-20251101"}"#,
        );
        let listed = block(models(Endpoint {
            api: Api::Anthropic,
            base_url: url,
            key: Some("k".into()),
            model: String::new(),
            effort: None,
        }))
        .unwrap();
        let (head, _) = server.join().unwrap();
        assert!(head.starts_with("GET /v1/models?limit=100 "), "{head}");
        let claude = provider("anthropic").unwrap();
        assert_eq!(
            claude.efforts_for("claude-sonnet-5-5", Some(&listed)),
            ["low", "medium", "high", "xhigh", "max"]
        );
        // By its alias; the provider says it takes none.
        assert!(is_listed(&listed, "claude-haiku-4-5"));
        assert!(
            claude
                .efforts_for("claude-haiku-4-5", Some(&listed))
                .is_empty()
        );
        assert_eq!(
            claude.efforts_for("claude-opus-4-5", Some(&listed)),
            ["low", "medium", "high"]
        );
        assert!(!is_listed(&listed, "claude-opus-4"));
    }

    #[test]
    fn lists_openrouter_and_gemini_with_what_each_takes() {
        let (url, server) = serve(
            200,
            r#"{"data":[
                {"id":"anthropic/claude-sonnet-5.5","reasoning":{"mandatory":true,
                  "supported_efforts":["max","xhigh","high","medium","low"]}},
                {"id":"openai/gpt-5.5","reasoning":{"mandatory":false,
                  "supported_efforts":["xhigh","high","medium","low","none"]}},
                {"id":"anthropic/claude-opus-4.5","reasoning":{"mandatory":false}},
                {"id":"deepseek/deepseek-chat"},
                {"id":"models/gemini-4-hydrogen"}
            ]}"#,
        );
        let listed = block(models(Endpoint {
            api: Api::OpenAi,
            base_url: url,
            key: Some("k".into()),
            model: String::new(),
            effort: None,
        }))
        .unwrap();
        server.join().unwrap();
        let or = provider("openrouter").unwrap();
        let takes = |m| or.efforts_for(m, Some(&listed));
        assert_eq!(
            takes("anthropic/claude-sonnet-5.5"),
            ["low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(
            takes("openai/gpt-5.5"),
            ["none", "low", "medium", "high", "xhigh"]
        );
        assert!(takes("anthropic/claude-opus-4.5").is_empty());
        assert!(takes("deepseek/deepseek-chat").is_empty());
        // Gemini's `models/` is dropped, so saved names match.
        assert!(is_listed(&listed, "gemini-4-hydrogen"));
        assert_eq!(
            provider("gemini")
                .unwrap()
                .efforts_for("gemini-4-hydrogen", Some(&listed)),
            ["low", "medium", "high", "xhigh"]
        );
    }

    #[test]
    fn gemini_errors_in_a_list() {
        let (url, server) = serve(
            400,
            r#"[{"error":{"code":400,"message":"API key not valid. Please pass a valid API key.","status":"INVALID_ARGUMENT"}}]"#,
        );
        let e = block(check(Endpoint {
            api: Api::OpenAi,
            base_url: url,
            key: Some("k".into()),
            model: "gemini-4-hydrogen".into(),
            effort: None,
        }))
        .unwrap_err();
        server.join().unwrap();
        assert_eq!(
            e.to_string(),
            "API key not valid. Please pass a valid API key."
        );
    }

    #[test]
    fn a_key_the_provider_echoes_is_taken_out() {
        let (url, server) = serve(
            400,
            r#"{"error":{"message":"Invalid header: Bearer sk-secret-123456 is malformed"}}"#,
        );
        let e = block(check(Endpoint {
            api: Api::OpenAi,
            base_url: url,
            key: Some("sk-secret-123456".into()),
            model: "m".into(),
            effort: None,
        }))
        .unwrap_err();
        server.join().unwrap();
        assert_eq!(e.to_string(), "Invalid header: Bearer … is malformed");
    }

    #[test]
    fn a_summary_cut_short_is_a_failure() {
        let (url, server) = serve(
            200,
            r###"{"choices":[{"finish_reason":"length","message":{"content":"## Summary\nThe team"}}]}"###,
        );
        let e = block(summarize(
            Endpoint {
                api: Api::OpenAi,
                base_url: url,
                key: None,
                model: "m".into(),
                effort: Some("max".into()),
            },
            call(),
        ))
        .unwrap_err();
        server.join().unwrap();
        assert!(e.to_string().contains("ran out of room"), "{e}");
    }

    #[test]
    fn a_call_too_long_for_the_model_is_said_so() {
        let (url, server) = serve(
            200,
            r#"{"model":"m","stop_reason":"model_context_window_exceeded","content":[{"type":"text","text":"Summary"}]}"#,
        );
        let e = block(summarize(
            Endpoint {
                api: Api::Anthropic,
                base_url: url,
                key: None,
                model: "m".into(),
                effort: None,
            },
            call(),
        ))
        .unwrap_err();
        server.join().unwrap();
        assert!(e.to_string().contains("too long for m"), "{e}");
    }

    #[test]
    fn a_check_that_answers_nothing_fails() {
        let (url, server) = serve(
            200,
            r#"{"choices":[{"finish_reason":"length","message":{"content":""}}]}"#,
        );
        let e = block(check(Endpoint {
            api: Api::OpenAi,
            base_url: url,
            key: None,
            model: "m".into(),
            effort: Some("max".into()),
        }))
        .unwrap_err();
        server.join().unwrap();
        assert!(e.to_string().contains("ran out of room"), "{e}");
    }

    #[test]
    fn a_server_that_refuses_max_tokens_is_asked_again() {
        let (url, server) = serve_all(&[
            (
                400,
                r#"{"error":{"message":"Unsupported parameter: 'max_tokens' is not supported with this model. Use 'max_completion_tokens' instead."}}"#,
            ),
            (
                200,
                r#"{"choices":[{"finish_reason":"stop","message":{"content":"OK"}}]}"#,
            ),
        ]);
        block(check(Endpoint {
            api: Api::OpenAi,
            base_url: url,
            key: None,
            model: "m".into(),
            effort: None,
        }))
        .unwrap();
        let sent = server.join().unwrap();
        let first: Value = serde_json::from_str(&sent[0].1).unwrap();
        let second: Value = serde_json::from_str(&sent[1].1).unwrap();
        assert_eq!(first["max_tokens"], 4000);
        assert_eq!(second["max_completion_tokens"], 4000);
        assert!(second.get("max_tokens").is_none());
    }

    #[test]
    fn a_short_key_is_taken_out_before_the_message_is_cut() {
        let long = format!("{}key9", "x".repeat(298));
        let endpoint = Endpoint {
            api: Api::OpenAi,
            base_url: String::new(),
            key: Some("key9".into()),
            model: "m".into(),
            effort: None,
        };
        let said = scrub(&long, &endpoint);
        assert!(!said.contains("key"), "{said}");
        assert!(said.ends_with('…'));
    }

    #[test]
    fn listed_models_are_ordered_by_when_they_came_out() {
        assert_eq!(
            created(&json!({"created_at": "2026-02-17T00:00:00Z"})),
            Some(1_771_286_400)
        );
        assert_eq!(
            created(&json!({"created": 1_700_000_000})),
            Some(1_700_000_000)
        );
        assert!(natural("gpt-5.10-mini", "gpt-5.9-mini").is_gt());
        let listed = vec![
            Listed {
                id: "openai/gpt-6.2-mini".into(),
                created: Some(100),
                ..Default::default()
            },
            Listed {
                id: "openai/gpt-6.1-mini".into(),
                created: Some(200),
                ..Default::default()
            },
        ];
        let or = provider("openrouter").unwrap();
        // The provider's dates outrank the names.
        assert_eq!(
            or.successor("openai/gpt-5-mini", &listed, &[]).as_deref(),
            Some("openai/gpt-6.1-mini")
        );
    }

    #[test]
    fn an_answer_the_filter_stopped_is_a_failure() {
        let (url, server) = serve(
            200,
            r#"{"choices":[{"finish_reason":"content_filter","message":{"content":"Summary: the team"}}]}"#,
        );
        let e = block(summarize(
            Endpoint {
                api: Api::OpenAi,
                base_url: url,
                key: None,
                model: "m".into(),
                effort: None,
            },
            call(),
        ))
        .unwrap_err();
        server.join().unwrap();
        assert!(e.to_string().contains("filtered"), "{e}");
    }

    #[test]
    fn a_limit_too_large_is_not_asked_again() {
        let (url, server) = serve(
            400,
            r#"{"error":{"message":"max_tokens is too large: 4000. This model supports at most 2048.","param":"max_tokens"}}"#,
        );
        let e = block(check(Endpoint {
            api: Api::OpenAi,
            base_url: url,
            key: None,
            model: "m".into(),
            effort: None,
        }))
        .unwrap_err();
        server.join().unwrap();
        assert!(e.to_string().contains("too large"), "{e}");
    }

    #[test]
    fn a_gateway_error_is_never_asked_again() {
        // Naming the field isn't enough: only a 400 for it was never run.
        let (url, server) = serve(
            502,
            r#"{"error":{"message":"upstream failed after max_completion_tokens"}}"#,
        );
        let e = block(check(Endpoint {
            api: Api::OpenAi,
            base_url: url,
            key: None,
            model: "m".into(),
            effort: None,
        }))
        .unwrap_err();
        server.join().unwrap();
        assert!(e.to_string().contains("upstream failed"), "{e}");
    }

    #[test]
    fn openai_is_given_its_own_limit() {
        // Only OpenAI's own address gets `max_completion_tokens`.
        assert_eq!(
            origin("https://api.openai.com/v1/").as_deref(),
            Some("https://api.openai.com")
        );
        assert_eq!(
            origin("http://127.0.0.1:8765/v1").as_deref(),
            Some("http://127.0.0.1:8765")
        );
        assert_eq!(origin("not a url"), None);
    }

    #[test]
    fn successors_are_newer_and_from_the_same_maker() {
        let listed: Vec<Listed> = [
            "anthropic/claude-haiku-5.5",
            "google/gemini-3.5-flash-lite",
            "openai/gpt-4.1-mini",
            "openai/gpt-6-luna",
            "openai/gpt-6.2-mini",
            "openai/gpt-6.2-mini:batch",
        ]
        .iter()
        .map(|id| Listed {
            id: (*id).into(),
            ..Default::default()
        })
        .collect();
        let or = provider("openrouter").unwrap();
        assert_eq!(
            or.successor("openai/gpt-5.4-mini", &listed, &[]).as_deref(),
            Some("openai/gpt-6.2-mini")
        );
    }

    #[test]
    fn an_openai_refusal_is_said_as_one() {
        let (url, server) = serve(
            200,
            r#"{"choices":[{"finish_reason":"stop","message":{"content":null,"refusal":"I can't help with that."}}]}"#,
        );
        let e = block(summarize(
            Endpoint {
                api: Api::OpenAi,
                base_url: url,
                key: None,
                model: "m".into(),
                effort: None,
            },
            call(),
        ))
        .unwrap_err();
        server.join().unwrap();
        assert_eq!(
            e.to_string(),
            "m declined to summarize this call. I can't help with that."
        );
        let endpoint = Endpoint {
            api: Api::OpenAi,
            base_url: String::new(),
            key: Some("sk-secret".into()),
            model: "m".into(),
            effort: None,
        };
        assert!(!format!("{endpoint:?}").contains("sk-secret"));
    }

    #[test]
    fn efforts_by_family() {
        let p = |id| provider(id).unwrap();
        assert_eq!(p("anthropic").efforts_of("claude-opus-5-5").len(), 5);
        assert_eq!(
            p("anthropic").efforts_of("claude-opus-4-6"),
            ["low", "medium", "high", "max"]
        );
        assert!(p("anthropic").efforts_of("claude-haiku-4-5").is_empty());
        // Unknown: nothing offered, so nothing is sent that could be refused.
        assert!(p("anthropic").efforts_of("claude-opus-50").is_empty());
        let openai = p("openai");
        assert_eq!(
            openai.efforts_of("gpt-6.2-sol"),
            ["low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(openai.efforts_of("gpt-6-luna")[0], "none");
        assert_eq!(openai.efforts_of("gpt-5.5")[0], "none");
        assert_eq!(
            openai.efforts_of("gpt-5.5-pro"),
            ["medium", "high", "xhigh"]
        );
        assert_eq!(openai.efforts_of("gpt-5.4-mini").len(), 5);
        assert_eq!(openai.efforts_of("gpt-5.1-codex-max").len(), 4);
        assert_eq!(openai.efforts_of("gpt-5-mini")[0], "minimal");
        assert!(openai.efforts_of("gpt-4.1").is_empty());
        assert_eq!(
            p("deepseek").efforts_of("deepseek-v4-pro"),
            ["none", "high", "max"]
        );
        assert_eq!(p("glm").efforts_of("glm-5.3-flash"), ["low", "high", "max"]);
        assert!(p("glm").efforts_of("glm-5.1").is_empty());
        assert_eq!(
            p("gemini").efforts_of("gemini-3.5-flash-lite")[0],
            "minimal"
        );
        assert_eq!(
            p("gemini").efforts_of("gemini-4-carbon"),
            ["low", "medium", "high"]
        );
        for provider in PROVIDERS {
            for f in provider.families {
                assert!(
                    f.efforts.iter().all(|e| EFFORTS.contains(e)),
                    "{}",
                    f.prefix
                );
            }
        }
    }

    #[test]
    fn a_retired_model_has_a_successor_of_its_kind() {
        let listed: Vec<Listed> = ["claude-haiku-5-5", "claude-opus-5-5", "claude-sonnet-5-5"]
            .iter()
            .map(|id| Listed {
                id: (*id).into(),
                ..Default::default()
            })
            .collect();
        let claude = provider("anthropic").unwrap();
        let none: &[String] = &[];
        assert_eq!(
            claude
                .successor("claude-opus-4-1", &listed, none)
                .as_deref(),
            Some("claude-opus-5-5")
        );
        assert_eq!(
            claude
                .successor("claude-3-5-haiku-latest", &listed, none)
                .as_deref(),
            Some("claude-haiku-5-5")
        );
        // Of no kind: the usual one; never one already added.
        assert_eq!(
            claude
                .successor("claude-2", &listed, &["claude-sonnet-5-5".into()])
                .as_deref(),
            Some("claude-opus-5-5")
        );
        let deepseek = provider("deepseek").unwrap();
        let listed = vec![
            Listed {
                id: "deepseek-flash".into(),
                ..Default::default()
            },
            Listed {
                id: "deepseek-v4-pro".into(),
                ..Default::default()
            },
        ];
        assert_eq!(
            deepseek
                .successor("deepseek-v4-flash", &listed, none)
                .as_deref(),
            Some("deepseek-flash")
        );
    }

    #[test]
    fn tidies_what_models_add() {
        assert_eq!(
            tidy("<think>hmm</think>\n## Summary\n- **Ship** it\n* Later\n\n"),
            "## Summary\n• Ship it\n• Later"
        );
        // A stray closing tag first doesn't keep later thinking in.
        assert_eq!(tidy("a </think> b<think>x</think> c"), "a </think> b c");
    }
}
