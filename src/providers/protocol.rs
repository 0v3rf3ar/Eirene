//! Provider identities, feature families and endpoint selection.

use super::{chatgpt::CHATGPT_RESOURCE, ollama};
use std::{env, io};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Protocol {
    #[default]
    Ollama,
    OpenAi,
    ChatGptPlan,
    Copilot,
    CustomOpenAi,
    Anthropic,
    CustomAnthropic,
    OllamaCloud,
    DeepSeek,
    Zai,
    ZaiCoding,
    MiniMax,
    Alibaba,
    Kimi,
    Perplexity,
    Gemini,
    Xai,
    OmniRoute,
    HuggingFace,
    OpenRouter,
}

impl Protocol {
    pub(crate) const SUPPORTED: [Self; 20] = [
        Self::Ollama,
        Self::OpenAi,
        Self::ChatGptPlan,
        Self::Copilot,
        Self::CustomOpenAi,
        Self::Anthropic,
        Self::CustomAnthropic,
        Self::OllamaCloud,
        Self::DeepSeek,
        Self::Zai,
        Self::ZaiCoding,
        Self::MiniMax,
        Self::Alibaba,
        Self::Kimi,
        Self::Perplexity,
        Self::Gemini,
        Self::Xai,
        Self::OmniRoute,
        Self::HuggingFace,
        Self::OpenRouter,
    ];

    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "ollama-local" | "local-ollama" => Some(Self::Ollama),
            "chatgpt" | "openai" => Some(Self::OpenAi),
            "chatgpt-plan" | "chatgpt-direct" | "chatgpt-oauth" => Some(Self::ChatGptPlan),
            "copilot" | "github-copilot" => Some(Self::Copilot),
            "custom-openai" | "custom" | "openai-compatible" => Some(Self::CustomOpenAi),
            "anthropic" | "claude" => Some(Self::Anthropic),
            "custom-anthropic" | "anthropic-compatible" => Some(Self::CustomAnthropic),
            "ollama" | "ollama-api" | "ollama-cloud" => Some(Self::OllamaCloud),
            "deepseek" => Some(Self::DeepSeek),
            "zai" | "glm" | "z.ai" => Some(Self::Zai),
            "zai-coding" | "glm-coding" | "z.ai-coding" => Some(Self::ZaiCoding),
            "minimax" | "mini-max" => Some(Self::MiniMax),
            "alibaba" | "qwen" | "dashscope" => Some(Self::Alibaba),
            "kimi" => Some(Self::Kimi),
            "perplexity" => Some(Self::Perplexity),
            "gemini" | "google" | "aistudio" => Some(Self::Gemini),
            "xai" | "grok" => Some(Self::Xai),
            "omniroute" => Some(Self::OmniRoute),
            "huggingface" | "hugging-face" | "hf" => Some(Self::HuggingFace),
            "openrouter" | "open-router" => Some(Self::OpenRouter),
            _ => None,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Ollama => "ollama-local",
            Self::OpenAi => "chatgpt",
            Self::ChatGptPlan => "chatgpt-plan",
            Self::Copilot => "copilot",
            Self::CustomOpenAi => "custom-openai",
            Self::Anthropic => "anthropic",
            Self::CustomAnthropic => "custom-anthropic",
            Self::OllamaCloud => "ollama",
            Self::DeepSeek => "deepseek",
            Self::Zai => "zai",
            Self::ZaiCoding => "zai-coding",
            Self::MiniMax => "minimax",
            Self::Alibaba => "alibaba",
            Self::Kimi => "kimi",
            Self::Perplexity => "perplexity",
            Self::Gemini => "gemini",
            Self::Xai => "xai",
            Self::OmniRoute => "omniroute",
            Self::HuggingFace => "huggingface",
            Self::OpenRouter => "openrouter",
        }
    }

    pub fn key_variable(self) -> &'static str {
        match self {
            Self::Ollama => "EIRENE_OLLAMA-LOCAL_API_KEY",
            Self::OpenAi => "EIRENE_CHATGPT_API_KEY",
            Self::ChatGptPlan => "EIRENE_CHATGPT_PLAN_API_KEY",
            Self::Copilot => "EIRENE_COPILOT_API_KEY",
            Self::CustomOpenAi => "EIRENE_CUSTOM-OPENAI_API_KEY",
            Self::Anthropic => "EIRENE_ANTHROPIC_API_KEY",
            Self::CustomAnthropic => "EIRENE_CUSTOM-ANTHROPIC_API_KEY",
            Self::OllamaCloud => "EIRENE_OLLAMA_API_KEY",
            Self::DeepSeek => "EIRENE_DEEPSEEK_API_KEY",
            Self::Zai => "EIRENE_ZAI_API_KEY",
            Self::ZaiCoding => "EIRENE_ZAI_CODING_API_KEY",
            Self::MiniMax => "EIRENE_MINIMAX_API_KEY",
            Self::Alibaba => "EIRENE_ALIBABA_API_KEY",
            Self::Kimi => "EIRENE_KIMI_API_KEY",
            Self::Perplexity => "EIRENE_PERPLEXITY_API_KEY",
            Self::Gemini => "EIRENE_GEMINI_API_KEY",
            Self::Xai => "EIRENE_XAI_API_KEY",
            Self::OmniRoute => "EIRENE_OMNIROUTE_API_KEY",
            Self::HuggingFace => "EIRENE_HUGGINGFACE_API_KEY",
            Self::OpenRouter => "EIRENE_OPENROUTER_API_KEY",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ollama => "Ollama",
            Self::OpenAi => "OpenAI (API)",
            Self::ChatGptPlan => "ChatGPT",
            Self::Copilot => "GitHub Copilot",
            Self::CustomOpenAi => "Custom OpenAI-compatible",
            Self::Anthropic => "Anthropic (Claude)",
            Self::CustomAnthropic => "Custom Anthropic-compatible",
            Self::OllamaCloud => "Ollama",
            Self::DeepSeek => "Deepseek (API)",
            Self::Zai => "Z.ai (GLM)",
            Self::ZaiCoding => "Z.ai (GLM Coding Plan)",
            Self::MiniMax => "MiniMax",
            Self::Alibaba => "Alibaba Cloud (Qwen)",
            Self::Kimi => "Kimi (Moonshot)",
            Self::Perplexity => "Perplexity",
            Self::Gemini => "Google (aistudio)",
            Self::Xai => "xAI (Grok)",
            Self::OmniRoute => "OmniRoute",
            Self::HuggingFace => "Hugging Face",
            Self::OpenRouter => "OpenRouter",
        }
    }

    pub(super) fn preserves_glm_thinking(self, model: &str) -> bool {
        matches!(self, Self::Zai | Self::ZaiCoding)
            && (model.starts_with("glm-5") || model.starts_with("glm-4.7"))
    }

    pub fn uses_anthropic(self) -> bool {
        matches!(self, Self::Anthropic | Self::CustomAnthropic)
    }

    pub(super) fn uses_ollama(self) -> bool {
        matches!(self, Self::Ollama | Self::OllamaCloud)
    }

    pub fn supports_local_thinking(self) -> bool {
        self == Self::Ollama
    }

    pub fn needs_base_url(self) -> bool {
        matches!(
            self,
            Self::CustomOpenAi | Self::CustomAnthropic | Self::OmniRoute
        )
    }

    pub fn setup_url(self) -> Option<&'static str> {
        match self {
            Self::Alibaba => Some("https://dashscope-intl.aliyuncs.com/compatible-mode/v1"),
            Self::OmniRoute => Some("http://localhost:20128/v1"),
            _ => None,
        }
    }

    pub fn requires_key(self) -> bool {
        matches!(
            self,
            Self::OpenAi
                | Self::Anthropic
                | Self::OllamaCloud
                | Self::DeepSeek
                | Self::Zai
                | Self::ZaiCoding
                | Self::MiniMax
                | Self::Alibaba
                | Self::Kimi
                | Self::Perplexity
                | Self::Gemini
                | Self::Xai
                | Self::HuggingFace
                | Self::OpenRouter
        )
    }

    pub(super) fn fallback_models(self) -> &'static [&'static str] {
        match self {
            Self::OllamaCloud => &[
                "gpt-oss:120b",
                "gpt-oss:20b",
                "deepseek-v3.1:671b",
                "qwen3-coder:480b",
                "kimi-k2:1t",
                "glm-4.6",
                "minimax-m2",
            ],
            Self::DeepSeek => &["deepseek-flash", "deepseek-v4-pro"],
            Self::Zai | Self::ZaiCoding => &["glm-5.4", "glm-5.1", "glm-5", "glm-4.7"],
            Self::MiniMax => &[
                "MiniMax-M4",
                "MiniMax-M3.1-Flash",
                "MiniMax-M3",
                "MiniMax-M2.5",
            ],
            Self::Alibaba => &["qwen4-max", "qwen-plus", "qwen3-coder-plus"],
            Self::Kimi => &[
                "kimi-k2-turbo-preview",
                "kimi-k2-0905-preview",
                "kimi-latest",
                "moonshot-v1-128k",
                "moonshot-v1-32k",
                "moonshot-v1-8k",
            ],
            Self::Perplexity => &[
                "sonar",
                "sonar-pro",
                "sonar-reasoning",
                "sonar-reasoning-pro",
                "sonar-deep-research",
            ],
            _ => &[],
        }
    }

    pub(super) fn url(self, base_url: Option<&str>, endpoint: &str) -> io::Result<String> {
        if self == Self::ChatGptPlan {
            return Ok(format!("{CHATGPT_RESOURCE}{endpoint}"));
        }
        if self == Self::HuggingFace {
            return Ok(format!("https://router.huggingface.co/v1{endpoint}"));
        }
        let host = if self == Self::Ollama {
            match env::var("OLLAMA_HOST") {
                Ok(host) if !host.trim().is_empty() => host,
                Ok(_) | Err(env::VarError::NotPresent) => {
                    base_url.unwrap_or(ollama::DEFAULT_HOST).to_owned()
                }
                Err(env::VarError::NotUnicode(_)) => {
                    return Err(io::Error::other("OLLAMA_HOST must be UTF-8"));
                }
            }
        } else {
            let fallback = match self {
                Self::OpenAi => Some("https://api.openai.com/v1"),
                Self::Anthropic => Some("https://api.anthropic.com/v1"),
                Self::OllamaCloud => Some("https://ollama.com"),
                Self::DeepSeek => Some("https://api.deepseek.com/v1"),
                Self::Zai => Some("https://api.z.ai/api/paas/v4"),
                Self::ZaiCoding => Some("https://api.z.ai/api/coding/paas/v4"),
                Self::MiniMax => Some("https://api.minimax.io/v1"),
                Self::Alibaba => self.setup_url(),
                Self::Kimi => Some("https://api.moonshot.ai/v1"),
                Self::Perplexity => Some("https://api.perplexity.ai"),
                Self::Gemini => Some("https://generativelanguage.googleapis.com/v1beta"),
                Self::Xai => Some("https://api.x.ai/v1"),
                Self::OpenRouter => Some("https://openrouter.ai/api/v1"),
                _ => None,
            };
            base_url
                .or(fallback)
                .ok_or_else(|| io::Error::other(format!("set a base_url for {}", self.key())))?
                .to_owned()
        };
        let host = host.trim().trim_end_matches('/');
        let scheme = if host.contains("://") { "" } else { "http://" };
        Ok(format!("{scheme}{host}{endpoint}"))
    }
}
