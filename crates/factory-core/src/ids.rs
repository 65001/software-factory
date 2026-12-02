use serde::{Deserialize, Serialize};
use std::fmt;
use uuid::Uuid;

macro_rules! string_id {
    ($name:ident) => {
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_owned())
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(value)
            }
        }
    };
}

string_id!(WorkId);
string_id!(TaskId);
string_id!(InvariantId);
string_id!(ActorId);
string_id!(RunnerId);
string_id!(WorkerId);
string_id!(RequestId);

impl WorkId {
    pub fn generate() -> Self {
        Self(format!("wk-{}", &Uuid::new_v4().simple().to_string()[..12]))
    }

    /// Deterministic feature branch name carrying no user text (safe for PII).
    pub fn feature_branch(&self) -> String {
        format!("factory/{}", self.0)
    }

    /// Deterministic task branch name carrying no user text.
    pub fn task_branch(&self, task_id: &TaskId) -> String {
        format!("factory/{}/{}", self.0, task_id.0)
    }
}

impl RequestId {
    pub fn generate() -> Self {
        Self(format!("dep-{}", &Uuid::new_v4().simple().to_string()[..10]))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RepoRef {
    pub owner: String,
    pub name: String,
    pub default_branch: String,
    pub is_private: bool,
}

impl RepoRef {
    pub fn new(
        owner: impl Into<String>,
        name: impl Into<String>,
        default_branch: impl Into<String>,
        is_private: bool,
    ) -> Self {
        Self {
            owner: owner.into(),
            name: name.into(),
            default_branch: default_branch.into(),
            is_private,
        }
    }

    pub fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }
}

impl fmt::Display for RepoRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.owner, self.name)
    }
}

/// At-least-once delivery idempotency key per SPEC.md:
/// `(work_id, task_id or root, stage, attempt, seq)`
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct IdempotencyKey {
    pub work_id: WorkId,
    pub task_id: Option<TaskId>,
    pub stage: String,
    pub attempt: u32,
    pub seq: u32,
}

impl IdempotencyKey {
    pub fn new(
        work_id: WorkId,
        task_id: Option<TaskId>,
        stage: impl Into<String>,
        attempt: u32,
        seq: u32,
    ) -> Self {
        Self {
            work_id,
            task_id,
            stage: stage.into(),
            attempt,
            seq,
        }
    }

    pub fn raw(&self) -> String {
        let scope = self
            .task_id
            .as_ref()
            .map(TaskId::as_str)
            .unwrap_or("root");
        format!(
            "{}:{}:{}:{}:{}",
            self.work_id, scope, self.stage, self.attempt, self.seq
        )
    }

    /// HTML comment marker embedded in GitHub/Jira comments and issues so a crash
    /// mid-API-call never creates duplicates.
    pub fn html_marker(&self) -> String {
        format!("<!-- factory:key={} -->", self.raw())
    }
}

impl fmt::Display for IdempotencyKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw())
    }
}
