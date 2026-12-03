use crate::domain::{Complexity, DataClass, LanguageProfile, TaskClass};
use crate::ids::RunnerId;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Anthropic,
    OpenAi,
    Google,
    /// GitHub Copilot CLI. Serves models from several vendors, so reviewer
    /// independence is judged by model family (see `RunnerCaps::is_independent_from`).
    #[serde(rename = "github")]
    GitHub,
    Local,
}

impl Provider {
    pub fn as_str(&self) -> &'static str {
        match self {
            Provider::Anthropic => "anthropic",
            Provider::OpenAi => "openai",
            Provider::Google => "google",
            Provider::GitHub => "github",
            Provider::Local => "local",
        }
    }

    pub fn is_frontier(&self) -> bool {
        !matches!(self, Provider::Local)
    }

    /// Every provider, for code that keeps per-provider state (locks, usage readings).
    pub const ALL: [Provider; 5] = [
        Provider::Anthropic,
        Provider::OpenAi,
        Provider::Google,
        Provider::GitHub,
        Provider::Local,
    ];

    /// True when one provider fronts models from several vendors, so the provider
    /// alone says nothing about which model did the work.
    /// Copilot (GitHub) and Antigravity (Google) both serve Claude and GPT models as
    /// well as their own.
    pub fn is_multi_vendor(&self) -> bool {
        matches!(self, Provider::GitHub | Provider::Google)
    }

    pub fn auth_volume_name(&self) -> String {
        format!("factory-auth-{}", self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerCaps {
    pub runner_id: RunnerId,
    pub provider: Provider,
    pub profiles: Vec<LanguageProfile>,
    pub is_local: bool,
    pub model_family: Option<String>,
    pub context_tokens: Option<u32>,
    pub supports_images: bool,
    pub supports_resume: bool,
}

impl RunnerCaps {
    /// Independent reviewer rule:
    /// - Different single-vendor providers are independent.
    /// - Two `Local` runners, or any pair involving a multi-vendor provider (Copilot),
    ///   are independent only if both model families are known and differ.
    /// - Otherwise (same single-vendor provider) they are not independent.
    pub fn is_independent_from(&self, other: &RunnerCaps) -> bool {
        let compare_families = self.provider.is_multi_vendor()
            || other.provider.is_multi_vendor()
            || (self.provider == Provider::Local && other.provider == Provider::Local);
        if !compare_families {
            return self.provider != other.provider;
        }
        match (&self.model_family, &other.model_family) {
            (Some(a), Some(b)) => !a.eq_ignore_ascii_case(b),
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum QuotaSource {
    Reported { at: DateTime<Utc> },
    Estimated,
    CooldownOnly,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaReading {
    pub provider: Provider,
    pub remaining_fraction: f32,
    pub resets_at: Option<DateTime<Utc>>,
    pub source: QuotaSource,
    pub cooling_down: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UsageSnapshot {
    pub now: DateTime<Utc>,
    pub readings: HashMap<Provider, QuotaReading>,
    /// Historical p90 duration seconds keyed by `(runner_id, task_class, complexity)`
    pub p90_seconds: HashMap<(RunnerId, TaskClass, Complexity), (u64, u32)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum RouteRole {
    Planner,
    Builder {
        attempt: u32,
        previous_builder: Option<RunnerId>,
    },
    Reviewer {
        exclude: Vec<RunnerId>,
        allow_fallback_overlap: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteRequest {
    pub role: RouteRole,
    pub profile: LanguageProfile,
    pub complexity: Complexity,
    pub task_class: TaskClass,
    pub data_class: DataClass,
    pub allowed_runners: Option<Vec<RunnerId>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutePlan {
    pub runner_id: RunnerId,
    pub provider: Provider,
    pub wall_clock_limit: Duration,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub prompt: String,
    pub blocking: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum RouteResult {
    Assigned(RoutePlan),
    Defer {
        until: DateTime<Utc>,
        reason: String,
    },
    Block(Question),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryBase {
    FromFailedAttempt,
    Fresh,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingMode {
    MostCapacity,
    UseItOrLoseIt,
}
