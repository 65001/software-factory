use crate::config::{DepsConfig, parse_duration_str};
use anyhow::Result;
use chrono::{DateTime, Utc};
use factory_core::{DepEcosystem, DepRequest, PackageAge};
use semver::{Version, VersionReq};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DepPolicyEvaluation {
    Allowlisted { min_release_age: Duration },
    RequiresHumanApproval { reasons: Vec<String> },
}

/// Evaluates whether a `DepRequest` is covered by `.factory/deps.toml`
/// (semver range match + all requested Rust features allowlisted).
pub fn evaluate_dep_request(
    deps: &DepsConfig,
    req: &DepRequest,
    resolved_version: &Version,
) -> Result<DepPolicyEvaluation> {
    let table = match req.ecosystem {
        DepEcosystem::Rust => &deps.rust,
        DepEcosystem::Npm => &deps.npm,
    };

    let Some(entry) = table.get(&req.name) else {
        return Ok(DepPolicyEvaluation::RequiresHumanApproval {
            reasons: vec![format!(
                "package '{}' is not in .factory/deps.toml",
                req.name
            )],
        });
    };

    let mut reasons = Vec::new();
    let allowed_req = VersionReq::parse(entry.version_req())?;
    if !allowed_req.matches(resolved_version) {
        reasons.push(format!(
            "resolved version {} does not match allowlisted range '{}'",
            resolved_version,
            entry.version_req()
        ));
    }

    if req.ecosystem == DepEcosystem::Rust {
        let allowed_features = entry.features();
        for feat in &req.features {
            if !allowed_features.iter().any(|f| f == feat) {
                reasons.push(format!(
                    "Rust feature '{}' for '{}' is not allowlisted in deps.toml",
                    feat, req.name
                ));
            }
        }
    }

    if !reasons.is_empty() {
        return Ok(DepPolicyEvaluation::RequiresHumanApproval { reasons });
    }

    let min_age_str = entry
        .min_release_age()
        .unwrap_or(&deps.policy.min_release_age);
    let min_release_age = parse_duration_str(min_age_str)?;

    Ok(DepPolicyEvaluation::Allowlisted { min_release_age })
}

/// Checks every resolved package (including transitives) against minimum release age.
pub fn check_release_ages(
    deps: &DepsConfig,
    packages: &[PackageAge],
    now: DateTime<Utc>,
) -> Result<Vec<String>> {
    let default_age = parse_duration_str(&deps.policy.min_release_age)?;
    let mut violations = Vec::new();

    for pkg in packages {
        if pkg.ignore_age_approved {
            continue;
        }
        let table = match pkg.ecosystem {
            DepEcosystem::Rust => &deps.rust,
            DepEcosystem::Npm => &deps.npm,
        };
        let required_age = table
            .get(&pkg.name)
            .and_then(|e| e.min_release_age())
            .map(parse_duration_str)
            .transpose()?
            .unwrap_or(default_age);

        let age = now
            .signed_duration_since(pkg.published_at)
            .to_std()
            .unwrap_or(Duration::ZERO);
        if age < required_age {
            violations.push(format!(
                "{}@{} is too new ({}h old < {}h minimum)",
                pkg.name,
                pkg.version,
                age.as_secs() / 3600,
                required_age.as_secs() / 3600
            ));
        }
    }

    Ok(violations)
}
