use crate::config::FollowupsConfig;
use factory_core::{LanguageProfile, SizeEstimate, TaskGraph};
use globset::{Glob, GlobSetBuilder};
use std::collections::HashSet;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FollowupSizeDecision {
    Small,
    Large { reasons: Vec<String> },
}

pub fn classify_followup_estimate(
    cfg: &FollowupsConfig,
    language: LanguageProfile,
    estimate: &SizeEstimate,
    sensitive_globs: &[String],
    depth: u32,
    max_depth: u32,
) -> FollowupSizeDecision {
    let mut reasons = Vec::new();
    if depth > max_depth {
        reasons.push(format!(
            "follow-up depth {} exceeds max_followup_depth {}",
            depth, max_depth
        ));
    }

    let thresholds = match language {
        LanguageProfile::Rust => &cfg.rust,
        LanguageProfile::TypescriptVue => &cfg.typescript,
    };

    if estimate.files.len() > thresholds.files {
        reasons.push(format!(
            "{} files exceeds limit {}",
            estimate.files.len(),
            thresholds.files
        ));
    }
    if estimate.est_changed_lines > thresholds.est_changed_lines {
        reasons.push(format!(
            "{} estimated lines exceeds limit {}",
            estimate.est_changed_lines, thresholds.est_changed_lines
        ));
    }
    if estimate.packages_touched > thresholds.packages {
        reasons.push(format!(
            "{} packages exceeds limit {}",
            estimate.packages_touched, thresholds.packages
        ));
    }
    if estimate.needs_new_dependency {
        reasons.push("needs new dependency".into());
    }
    if estimate.changes_schema_or_public_api {
        reasons.push("changes schema or public API".into());
    }
    if touches_sensitive(&estimate.files, sensitive_globs) {
        reasons.push("touches sensitive path".into());
    }

    if reasons.is_empty() {
        FollowupSizeDecision::Small
    } else {
        FollowupSizeDecision::Large { reasons }
    }
}

/// Deterministic re-check at Decompose's exit gate (SPEC.md L138):
/// catches reviewer underestimates before Build spends tokens.
pub fn classify_followup_graph(
    cfg: &FollowupsConfig,
    language: LanguageProfile,
    graph: &TaskGraph,
    sensitive_globs: &[String],
) -> FollowupSizeDecision {
    let files = graph.all_expected_files();
    let thresholds = match language {
        LanguageProfile::Rust => &cfg.rust,
        LanguageProfile::TypescriptVue => &cfg.typescript,
    };
    let mut reasons = Vec::new();
    if files.len() > thresholds.files {
        reasons.push(format!(
            "decomposed graph touches {} files (> {})",
            files.len(),
            thresholds.files
        ));
    }
    // Estimate packages by distinct top-level crate/package dirs (e.g., crates/<name>, packages/<name>)
    let mut pkgs = HashSet::new();
    for f in &files {
        let norm = f.to_string_lossy().replace('\\', "/");
        let parts: Vec<&str> = norm.split('/').collect();
        if parts.len() >= 2 && (parts[0] == "crates" || parts[0] == "packages") {
            pkgs.insert(format!("{}/{}", parts[0], parts[1]));
        } else if !parts.is_empty() {
            pkgs.insert(parts[0].to_owned());
        }
    }
    if pkgs.len() as u32 > thresholds.packages {
        reasons.push(format!(
            "decomposed graph touches {} packages (> {})",
            pkgs.len(),
            thresholds.packages
        ));
    }
    if touches_sensitive(&files, sensitive_globs) {
        reasons.push("decomposed graph touches sensitive path".into());
    }

    if reasons.is_empty() {
        FollowupSizeDecision::Small
    } else {
        FollowupSizeDecision::Large { reasons }
    }
}

fn touches_sensitive(files: &[PathBuf], sensitive_globs: &[String]) -> bool {
    let mut builder = GlobSetBuilder::new();
    let _ = builder.add(Glob::new(".factory/**").unwrap());
    let _ = builder.add(Glob::new(".github/workflows/**").unwrap());
    for g in sensitive_globs {
        if let Ok(glob) = Glob::new(g) {
            builder.add(glob);
        }
    }
    let Ok(set) = builder.build() else {
        return false;
    };
    files.iter().any(|f| {
        let norm = f.to_string_lossy().replace('\\', "/");
        set.is_match(&norm)
    })
}
