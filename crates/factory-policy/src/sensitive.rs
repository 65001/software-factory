use anyhow::Result;
use factory_core::{DepAttestation, SensitiveHit};
use factory_traits::{DiffFile, SensitiveDetector};
use globset::{Glob, GlobSet, GlobSetBuilder};
use regex::Regex;

/// High-precision deterministic sensitive detector matching SPEC.md L515-L530.
pub struct DeterministicSensitiveDetector {
    custom_paths: GlobSet,
    builtin_path_rules: Vec<(&'static str, GlobSet)>,
    rust_code_rules: Vec<(&'static str, Regex)>,
    cargo_toml_rules: Vec<(&'static str, Regex)>,
    npm_package_rules: Vec<(&'static str, Regex)>,
    exec_rules: Vec<(&'static str, Regex)>,
    rust_test_fn_re: Regex,
    ts_test_re: Regex,
}

impl DeterministicSensitiveDetector {
    pub fn new(custom_sensitive_globs: &[String]) -> Result<Self> {
        let mut custom_builder = GlobSetBuilder::new();
        for g in custom_sensitive_globs {
            custom_builder.add(Glob::new(g)?);
        }
        let custom_paths = custom_builder.build()?;

        let builtin_path_specs: &[(&str, &[&str])] = &[
            ("factory_config", &[".factory/**"]),
            (
                "pipeline_workflow",
                &[".github/workflows/**", "**/Dockerfile*", "Dockerfile*"],
            ),
            (
                "database_migration",
                &["migrations/**", "**/migrations/**", "**/*.sql"],
            ),
            ("deps_allowlist", &[".factory/deps.toml", "deps.toml"]),
            (
                "rust_build_and_toolchain",
                &[
                    "build.rs",
                    "**/build.rs",
                    ".cargo/config.toml",
                    "**/.cargo/config.toml",
                    "rust-toolchain.toml",
                    "rust-toolchain",
                ],
            ),
            ("npm_config", &[".npmrc", "**/.npmrc"]),
            ("legal_license", &["LICENSE*", "**/LICENSE*"]),
        ];

        let mut builtin_path_rules = Vec::new();
        for (rule, globs) in builtin_path_specs {
            let mut b = GlobSetBuilder::new();
            for g in *globs {
                b.add(Glob::new(g)?);
            }
            builtin_path_rules.push((*rule, b.build()?));
        }

        let rust_code_rules = vec![
            ("rust_unsafe", Regex::new(r"\bunsafe\b").unwrap()),
            (
                "rust_no_mangle",
                Regex::new(r"#\[\s*no_mangle\s*\]").unwrap(),
            ),
            ("rust_extern_c", Regex::new(r#"extern\s+"C""#).unwrap()),
            ("rust_proc_macro", Regex::new(r"#\[\s*proc_macro").unwrap()),
        ];

        let cargo_toml_rules = vec![
            (
                "rust_proc_macro_crate",
                Regex::new(r"proc-macro\s*=\s*true").unwrap(),
            ),
            (
                "cargo_git_dependency",
                Regex::new(r#"\bgit\s*=\s*["']"#).unwrap(),
            ),
            (
                "cargo_out_of_repo_path",
                Regex::new(r#"\bpath\s*=\s*["']\.\./"#).unwrap(),
            ),
        ];

        let npm_package_rules = vec![(
            "npm_lifecycle_script",
            Regex::new(r#""(?:preinstall|postinstall|prepare)"\s*:"#).unwrap(),
        )];

        let exec_rules = vec![
            (
                "exec_std_command",
                Regex::new(r"\bstd::process::Command\b").unwrap(),
            ),
            (
                "exec_tokio_command",
                Regex::new(r"\btokio::process::Command\b").unwrap(),
            ),
            (
                "exec_command_new",
                Regex::new(r"\bCommand::new\s*\(").unwrap(),
            ),
            (
                "exec_child_process",
                Regex::new(r"\bchild_process\b|\bexecSync\s*\(").unwrap(),
            ),
            (
                "exec_js_eval",
                Regex::new(r"\beval\s*\(|\bnew\s+Function\s*\(").unwrap(),
            ),
            (
                "exec_dom_html_sink",
                Regex::new(r"\bv-html\b|\.innerHTML\b|\.outerHTML\b|\.insertAdjacentHTML\b")
                    .unwrap(),
            ),
        ];

        Ok(Self {
            custom_paths,
            builtin_path_rules,
            rust_code_rules,
            cargo_toml_rules,
            npm_package_rules,
            exec_rules,
            rust_test_fn_re: Regex::new(r"fn\s+([A-Za-z0-9_]+)\s*\(").unwrap(),
            ts_test_re: Regex::new(r#"(?:it|test)\s*\(\s*["'`]([^"'`]+)["'`]"#).unwrap(),
        })
    }

    fn normalize_path(path: &std::path::Path) -> String {
        path.to_string_lossy().replace('\\', "/")
    }
}

impl SensitiveDetector for DeterministicSensitiveDetector {
    fn detect(
        &self,
        files: &[DiffFile],
        attestation: Option<&DepAttestation>,
        is_base_fix: bool,
        replaced_test_names: &[String],
    ) -> Vec<SensitiveHit> {
        let mut hits = Vec::new();

        for file in files {
            let norm = Self::normalize_path(&file.path);

            if self.custom_paths.is_match(&norm) {
                hits.push(SensitiveHit {
                    rule: "sensitive_path".into(),
                    file: file.path.clone(),
                    line: None,
                    snippet: None,
                });
            }

            for (rule, set) in &self.builtin_path_rules {
                if set.is_match(&norm) {
                    hits.push(SensitiveHit {
                        rule: (*rule).to_owned(),
                        file: file.path.clone(),
                        line: None,
                        snippet: None,
                    });
                }
            }

            // Lockfile sensitivity: exempt ONLY if covered by an attested allowlisted-only DepAttestation
            // with no `--ignore-age` approvals.
            if norm.ends_with("Cargo.lock") || norm.ends_with("pnpm-lock.yaml") {
                let exempt = attestation
                    .map(|att| att.all_allowlisted && !att.any_ignore_age)
                    .unwrap_or(false);
                if !exempt {
                    hits.push(SensitiveHit {
                        rule: "lockfile_change".into(),
                        file: file.path.clone(),
                        line: None,
                        snippet: Some(if attestation.map(|a| a.any_ignore_age).unwrap_or(false) {
                            "approved with --ignore-age".into()
                        } else {
                            "unattested or non-allowlisted lockfile diff".into()
                        }),
                    });
                }
            }

            // Line-based rules on added lines
            let is_rust = norm.ends_with(".rs");
            let is_cargo_toml = norm.ends_with("Cargo.toml");
            let is_package_json = norm.ends_with("package.json");

            for (line_no, text) in &file.added_lines {
                if is_rust {
                    for (rule, re) in &self.rust_code_rules {
                        if re.is_match(text) {
                            hits.push(SensitiveHit {
                                rule: (*rule).to_owned(),
                                file: file.path.clone(),
                                line: Some(*line_no),
                                snippet: Some(text.trim().to_owned()),
                            });
                        }
                    }
                }
                if is_cargo_toml {
                    for (rule, re) in &self.cargo_toml_rules {
                        if re.is_match(text) {
                            hits.push(SensitiveHit {
                                rule: (*rule).to_owned(),
                                file: file.path.clone(),
                                line: Some(*line_no),
                                snippet: Some(text.trim().to_owned()),
                            });
                        }
                    }
                }
                if is_package_json {
                    for (rule, re) in &self.npm_package_rules {
                        if re.is_match(text) {
                            hits.push(SensitiveHit {
                                rule: (*rule).to_owned(),
                                file: file.path.clone(),
                                line: Some(*line_no),
                                snippet: Some(text.trim().to_owned()),
                            });
                        }
                    }
                }
                for (rule, re) in &self.exec_rules {
                    if re.is_match(text) {
                        hits.push(SensitiveHit {
                            rule: (*rule).to_owned(),
                            file: file.path.clone(),
                            line: Some(*line_no),
                            snippet: Some(text.trim().to_owned()),
                        });
                        // Most-specific exec rule wins per line (e.g., `tokio::process::Command::new` reports once).
                        break;
                    }
                }
            }

            // Deleted test detection:
            // - In a base-fix work item, ANY test deletion is sensitive.
            // - Otherwise, a test deletion without a `replaced_by` justification is sensitive.
            let mut prev_was_test_attr = false;
            for (line_no, text) in &file.removed_lines {
                let trimmed = text.trim();
                if is_rust {
                    if trimmed.starts_with("#[test")
                        || trimmed.starts_with("#[tokio::test")
                        || trimmed.starts_with("#[rstest")
                    {
                        prev_was_test_attr = true;
                        continue;
                    }
                    if prev_was_test_attr {
                        prev_was_test_attr = false;
                        if let Some(caps) = self.rust_test_fn_re.captures(trimmed) {
                            let test_name = caps[1].to_owned();
                            let replaced = replaced_test_names.iter().any(|r| r == &test_name);
                            if is_base_fix || !replaced {
                                hits.push(SensitiveHit {
                                    rule: if is_base_fix {
                                        "base_fix_test_deletion".into()
                                    } else {
                                        "unreplaced_test_deletion".into()
                                    },
                                    file: file.path.clone(),
                                    line: Some(*line_no),
                                    snippet: Some(test_name),
                                });
                            }
                        }
                    }
                } else if norm.ends_with(".ts") || norm.ends_with(".vue") || norm.ends_with(".js") {
                    if let Some(caps) = self.ts_test_re.captures(trimmed) {
                        let test_name = caps[1].to_owned();
                        let replaced = replaced_test_names.iter().any(|r| r == &test_name);
                        if is_base_fix || !replaced {
                            hits.push(SensitiveHit {
                                rule: if is_base_fix {
                                    "base_fix_test_deletion".into()
                                } else {
                                    "unreplaced_test_deletion".into()
                                },
                                file: file.path.clone(),
                                line: Some(*line_no),
                                snippet: Some(test_name),
                            });
                        }
                    }
                }
            }
        }

        hits
    }
}
