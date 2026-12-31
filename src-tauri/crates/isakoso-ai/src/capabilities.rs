use isakoso_domain::AiStructuredOutputMode;
use std::collections::HashMap;
use std::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StructuredTier {
    JsonSchema,
    JsonObject,
    PromptOnly,
}

impl StructuredTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::JsonSchema => "json_schema",
            Self::JsonObject => "json_object",
            Self::PromptOnly => "prompt_only",
        }
    }

    pub fn downgrade(self) -> Option<Self> {
        match self {
            Self::JsonSchema => Some(Self::JsonObject),
            Self::JsonObject => Some(Self::PromptOnly),
            Self::PromptOnly => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ModelCapabilities {
    pub supports_stream_options: bool,
    pub use_max_completion_tokens: bool,
    pub structured_tier: StructuredTier,
}

impl Default for ModelCapabilities {
    fn default() -> Self {
        Self {
            supports_stream_options: true,
            use_max_completion_tokens: false,
            structured_tier: StructuredTier::PromptOnly,
        }
    }
}

#[derive(Default)]
pub struct CapabilityCache {
    inner: Mutex<HashMap<(String, String), ModelCapabilities>>,
}

impl CapabilityCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, profile_id: &str, model: &str, mode: AiStructuredOutputMode) -> ModelCapabilities {
        let cached = self
            .inner
            .lock()
            .ok()
            .and_then(|m| m.get(&(profile_id.to_string(), model.to_string())).copied());
        let mut caps = cached.unwrap_or_default();

        // Cap the desired mode by any previously learned downgrade so 400/422 retries advance
        let requested_tier = match mode {
            AiStructuredOutputMode::Auto => StructuredTier::PromptOnly,
            AiStructuredOutputMode::JsonSchema => StructuredTier::JsonSchema,
            AiStructuredOutputMode::JsonObject => StructuredTier::JsonObject,
            AiStructuredOutputMode::PromptOnly => StructuredTier::PromptOnly,
        };
        caps.structured_tier = match cached {
            Some(c) => most_conservative_tier(requested_tier, c.structured_tier),
            None => requested_tier,
        };
        caps
    }

    pub fn mark_no_stream_options(&self, profile_id: &str, model: &str) {
        if let Ok(mut map) = self.inner.lock() {
            let entry = map
                .entry((profile_id.to_string(), model.to_string()))
                .or_default();
            entry.supports_stream_options = false;
        }
    }

    pub fn mark_use_max_completion_tokens(&self, profile_id: &str, model: &str) {
        if let Ok(mut map) = self.inner.lock() {
            let entry = map
                .entry((profile_id.to_string(), model.to_string()))
                .or_default();
            entry.use_max_completion_tokens = true;
        }
    }

    pub fn record_structured_tier(&self, profile_id: &str, model: &str, tier: StructuredTier) {
        if let Ok(mut map) = self.inner.lock() {
            let entry = map
                .entry((profile_id.to_string(), model.to_string()))
                .or_default();
            entry.structured_tier = tier;
        }
    }

    pub fn clear_profile(&self, profile_id: &str) {
        if let Ok(mut map) = self.inner.lock() {
            map.retain(|(pid, _), _| pid != profile_id);
        }
    }
}

fn most_conservative_tier(a: StructuredTier, b: StructuredTier) -> StructuredTier {
    match (a, b) {
        (StructuredTier::PromptOnly, _) | (_, StructuredTier::PromptOnly) => {
            StructuredTier::PromptOnly
        }
        (StructuredTier::JsonObject, _) | (_, StructuredTier::JsonObject) => {
            StructuredTier::JsonObject
        }
        _ => StructuredTier::JsonSchema,
    }
}
