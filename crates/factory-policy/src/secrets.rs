use factory_traits::{SecretFinding, SecretLocation, SecretScanner};
use regex::Regex;
use std::path::Path;

pub struct RegexSecretScanner {
    rules: Vec<(&'static str, Regex)>,
}

impl Default for RegexSecretScanner {
    fn default() -> Self {
        Self::new()
    }
}

impl RegexSecretScanner {
    pub fn new() -> Self {
        let specs: &[(&str, &str)] = &[
            ("github_pat", r"\bgh[pousr]_[A-Za-z0-9_]{36,}\b"),
            ("github_fine_grained", r"\bgithub_pat_[A-Za-z0-9_]{20,}\b"),
            ("anthropic_key", r"\bsk-ant-[A-Za-z0-9\-_]{20,}\b"),
            ("openai_key", r"\bsk-(?:proj-)?[A-Za-z0-9\-_]{24,}\b"),
            ("aws_access_key", r"\bAKIA[0-9A-Z]{16}\b"),
            (
                "private_key_pem",
                r"-----BEGIN (?:RSA |EC |OPENSSH |DSA )?PRIVATE KEY-----",
            ),
            ("slack_token", r"\bxox[baprs]-[A-Za-z0-9-]{10,}\b"),
            ("google_api_key", r"\bAIza[0-9A-Za-z\-_]{35}\b"),
            (
                "generic_secret_assignment",
                r#"(?i)(?:api_key|secret_key|private_key|access_token|password)\s*[:=]\s*["'][A-Za-z0-9/+=_\-]{20,}["']"#,
            ),
        ];

        let rules = specs
            .iter()
            .map(|(name, pat)| (*name, Regex::new(pat).expect("valid secret regex")))
            .collect();
        Self { rules }
    }
}

impl SecretScanner for RegexSecretScanner {
    fn scan_text(
        &self,
        file: &Path,
        content: &str,
        location: SecretLocation,
    ) -> Vec<SecretFinding> {
        let mut findings = Vec::new();
        for (idx, line) in content.lines().enumerate() {
            for (name, re) in &self.rules {
                if re.is_match(line) {
                    findings.push(SecretFinding {
                        rule: (*name).to_owned(),
                        file: file.to_path_buf(),
                        line: Some((idx + 1) as u32),
                        location,
                    });
                    // Most-specific rule wins on a given line so `sk-ant-...` isn't double-reported as `openai_key`.
                    break;
                }
            }
        }
        findings
    }
}
