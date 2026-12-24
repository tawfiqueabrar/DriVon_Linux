//! The model providers, which keys the brain gets, and who receives data.
//! The wording follows the macOS app (FreefallCore `BrainLaunch` and
//! `Disclosure`), so consent means the same thing on both.

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Provider {
    pub name: &'static str,
    pub vendor: &'static str,
    /// The key's name, both in the password store and as the brain's
    /// environment variable. None: no key needed.
    pub key: Option<&'static str>,
    pub default_model: &'static str,
    pub hint: &'static str,
    pub key_url: &'static str,
}

pub const PROVIDERS: [Provider; 8] = [
    Provider {
        name: "Gemini",
        vendor: "gemini",
        key: Some("GEMINI_API_KEY"),
        default_model: "gemini-3.1-flash-lite",
        hint: "Runs Live too. Google offers a free tier.",
        key_url: "https://aistudio.google.com/apikey",
    },
    Provider {
        name: "OpenRouter",
        vendor: "openrouter",
        key: Some("OPENROUTER_API_KEY"),
        default_model: "anthropic/claude-haiku-5.5",
        hint: "One key for many models.",
        key_url: "https://openrouter.ai/keys",
    },
    Provider {
        name: "OpenAI",
        vendor: "openai",
        key: Some("OPENAI_API_KEY"),
        default_model: "gpt-6-luna",
        hint: "Runs Live too.",
        key_url: "https://platform.openai.com/api-keys",
    },
    Provider {
        name: "Anthropic",
        vendor: "anthropic",
        key: Some("ANTHROPIC_API_KEY"),
        default_model: "claude-haiku-5-5",
        hint: "Claude models.",
        key_url: "https://console.anthropic.com/settings/keys",
    },
    Provider {
        name: "DeepSeek",
        vendor: "deepseek",
        key: Some("DEEPSEEK_API_KEY"),
        default_model: "deepseek-flash",
        hint: "DeepSeek models.",
        key_url: "https://platform.deepseek.com/api_keys",
    },
    Provider {
        name: "Local",
        vendor: "ollama",
        key: None,
        default_model: "qwen3-vl:4b-instruct",
        hint: "Runs on this PC with Ollama, no key needed.",
        key_url: "https://ollama.com/download",
    },
    Provider {
        name: "ChatGPT plan",
        vendor: "chatgpt",
        key: None,
        default_model: "default",
        hint: "Uses your own Codex CLI (run codex login first), no API key.",
        key_url: "https://developers.openai.com/codex/cli",
    },
    Provider {
        name: "Demo",
        vendor: "fake",
        key: None,
        default_model: "demo",
        hint: "A scripted model for a first look: no key, no network. Dry-run only.",
        key_url: "",
    },
];

pub const LIVE_MODELS: [(&str, &str); 2] = [
    ("gemini-live:gemini-live-1", "Gemini Live"),
    ("openai-realtime:gpt-realtime-2.1", "OpenAI Realtime"),
];

pub fn provider(name: &str) -> &'static Provider {
    PROVIDERS
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(name))
        .unwrap_or(&PROVIDERS[0])
}

/// `vendor:model` for the brain's `--app-provider`.
pub fn spec(name: &str, model: &str) -> String {
    let p = provider(name);
    let m = model.trim();
    format!("{}:{}", p.vendor, if m.is_empty() { p.default_model } else { m })
}

/// The key a Live model needs.
pub fn live_key(spec: &str) -> &'static str {
    if spec.starts_with("openai") {
        "OPENAI_API_KEY"
    } else {
        "GEMINI_API_KEY"
    }
}

/// Every key name the app may store.
pub fn key_names() -> Vec<&'static str> {
    PROVIDERS.iter().filter_map(|p| p.key).collect()
}

/// The keys handed to the brain: the chosen model's, the Live model's, and
/// OpenAI's (speech to text and the safety check). Others stay stored.
pub fn brain_keys(provider_name: &str, live: &str) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    for k in [
        provider(provider_name).key,
        Some(live_key(live)),
        Some("OPENAI_API_KEY"),
    ]
    .into_iter()
    .flatten()
    {
        if !out.contains(&k) {
            out.push(k);
        }
    }
    out
}

/// A model key in the app's own environment is never passed on: only keys
/// saved in the app reach its brain, so the disclosure stays complete.
pub fn is_inherited_key(name: &str) -> bool {
    name.to_ascii_uppercase().ends_with("_API_KEY")
}

pub struct Setup<'a> {
    pub provider: &'a str,
    pub model: &'a str,
    /// The Live model, only while Live is on.
    pub live: Option<&'a str>,
    pub openai_key: bool,
    /// Planner, safety check and speech to text the connected brain reported.
    pub reported: &'a [String],
}

/// Every company that receives data with this setup, in order.
pub fn recipients(s: &Setup) -> Vec<String> {
    let none = |_: &str| None;
    let mut out: Vec<String> = Vec::new();
    let mut add = |spec: &str| {
        if let Some(name) = freefall_client_core::disclosure::recipient(spec, &none)
            && !out.contains(&name)
        {
            out.push(name);
        }
    };
    add(&spec(s.provider, s.model));
    if let Some(live) = s.live {
        add(live);
    }
    if s.openai_key {
        add("openai:speech");
    }
    for r in s.reported {
        add(r);
    }
    out
}

pub fn list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// The text shown before anything is sent.
pub fn disclosure(names: &[String], private_app: Option<&str>, memory: bool) -> String {
    let what = match private_app {
        Some(app) => format!("the windows of {app}"),
        None => "your screen".into(),
    };
    let mut s = if names.is_empty() {
        format!(
            "DriVon reads {what}, your voice and the text of the app you are using on this PC only, while it is running."
        )
    } else {
        format!(
            "DriVon sends {what}, your voice and the text of the app you are using to {}, while it is running.",
            list(names)
        )
    };
    if memory {
        s.push_str(if names.is_empty() {
            " Memory is on: your recent tasks and stated preferences stay on this PC."
        } else {
            " Memory is on: your requests also carry a short list of your recent tasks and stated preferences, kept only on this PC."
        });
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_every_company_once() {
        let r = recipients(&Setup {
            provider: "OpenRouter",
            model: "",
            live: Some("gemini-live:gemini-live-1"),
            openai_key: true,
            reported: &["openrouter:anthropic/claude-haiku-5.5".into(), "openai:whisper".into()],
        });
        assert_eq!(r.len(), 3, "{r:?}");
        assert!(r[0].contains("OpenRouter") && r[0].contains("Anthropic"), "{r:?}");
        assert_eq!(&r[1..], ["Google", "OpenAI"]);
    }

    #[test]
    fn a_local_model_sends_nothing() {
        let r = recipients(&Setup {
            provider: "Local",
            model: "",
            live: None,
            openai_key: false,
            reported: &["ollama:x".into(), "local".into(), "off".into()],
        });
        assert!(r.is_empty(), "{r:?}");
        assert!(disclosure(&r, None, true).contains("on this PC only"));
    }

    #[test]
    fn the_brain_gets_only_the_keys_it_needs() {
        assert_eq!(
            brain_keys("Anthropic", LIVE_MODELS[0].0),
            ["ANTHROPIC_API_KEY", "GEMINI_API_KEY", "OPENAI_API_KEY"]
        );
        assert_eq!(
            brain_keys("Gemini", LIVE_MODELS[0].0),
            ["GEMINI_API_KEY", "OPENAI_API_KEY"]
        );
        assert!(is_inherited_key("Groq_api_key") && !is_inherited_key("PATH"));
    }
}
