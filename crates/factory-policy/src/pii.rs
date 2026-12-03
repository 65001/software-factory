use factory_core::DataClass;
use factory_traits::{RedactionResult, Redactor};
use regex::Regex;
use std::collections::HashMap;
use std::sync::Mutex;

/// Deterministic PII detector & redactor per SPEC.md:
/// - SSNs (with SSA area/group/serial validation)
/// - Luhn-valid credit card numbers
/// - Email addresses
/// - US/international phone numbers
/// - IPv4 addresses
///
/// Consistent token replacement + deterministic re-check pass.
pub struct DeterministicRedactor {
    ssn_re: Regex,
    card_re: Regex,
    email_re: Regex,
    phone_re: Regex,
    ipv4_re: Regex,
    tokens: Mutex<HashMap<String, String>>,
}

impl Default for DeterministicRedactor {
    fn default() -> Self {
        Self::new()
    }
}

impl DeterministicRedactor {
    pub fn new() -> Self {
        Self {
            ssn_re: Regex::new(r"\b(\d{3})-(\d{2})-(\d{4})\b").expect("valid ssn regex"),
            card_re: Regex::new(r"\b(?:\d[ -]*?){13,19}\b").expect("valid card regex"),
            email_re: Regex::new(r"\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b")
                .expect("valid email regex"),
            phone_re: Regex::new(r"(?:(?:\+?1[-.\s]?)?\(?\d{3}\)?[-.\s]\d{3}[-.\s]\d{4})\b")
                .expect("valid phone regex"),
            ipv4_re: Regex::new(
                r"\b(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)\.){3}(?:25[0-5]|2[0-4]\d|1?\d?\d)\b",
            )
            .expect("valid ipv4 regex"),
            tokens: Mutex::new(HashMap::new()),
        }
    }

    fn token_for(&self, kind: &str, raw: &str) -> String {
        let mut map = self.tokens.lock().expect("redactor mutex poisoned");
        let key = format!("{kind}:{raw}");
        if let Some(existing) = map.get(&key) {
            return existing.clone();
        }
        let next_idx = map.len() + 1;
        let token = format!("[REDACTED_{kind}_{next_idx:04}]");
        map.insert(key, token.clone());
        token
    }

    fn is_valid_ssn(area: &str, group: &str, serial: &str) -> bool {
        area != "000"
            && area != "666"
            && !area.starts_with('9')
            && group != "00"
            && serial != "0000"
    }

    fn is_luhn_valid(candidate: &str) -> bool {
        let digits: Vec<u32> = candidate.chars().filter_map(|c| c.to_digit(10)).collect();
        if digits.len() < 13 || digits.len() > 19 {
            return false;
        }
        let mut sum = 0u32;
        let mut double = false;
        for &d in digits.iter().rev() {
            let mut val = d;
            if double {
                val *= 2;
                if val > 9 {
                    val -= 9;
                }
            }
            sum += val;
            double = !double;
        }
        sum % 10 == 0
    }

    fn is_non_placeholder_ipv4(ip: &str) -> bool {
        // Ignore common loopback/documentation/example IPs that appear in code
        !ip.starts_with("127.")
            && !ip.starts_with("0.0.0.")
            && !ip.starts_with("192.0.2.")
            && !ip.starts_with("198.51.100.")
            && !ip.starts_with("203.0.113.")
    }

    fn count_hits(&self, input: &str) -> usize {
        let mut count = 0;
        for cap in self.ssn_re.captures_iter(input) {
            if Self::is_valid_ssn(&cap[1], &cap[2], &cap[3]) {
                count += 1;
            }
        }
        for m in self.card_re.find_iter(input) {
            if Self::is_luhn_valid(m.as_str()) {
                count += 1;
            }
        }
        count += self.email_re.find_iter(input).count();
        count += self.phone_re.find_iter(input).count();
        for m in self.ipv4_re.find_iter(input) {
            if Self::is_non_placeholder_ipv4(m.as_str()) {
                count += 1;
            }
        }
        count
    }
}

impl Redactor for DeterministicRedactor {
    fn redact(&self, input: &str) -> RedactionResult {
        let mut hits = 0usize;

        let step1 = self
            .ssn_re
            .replace_all(input, |caps: &regex::Captures| {
                if Self::is_valid_ssn(&caps[1], &caps[2], &caps[3]) {
                    hits += 1;
                    self.token_for("SSN", &caps[0])
                } else {
                    caps[0].to_owned()
                }
            })
            .into_owned();

        let step2 = self
            .card_re
            .replace_all(&step1, |caps: &regex::Captures| {
                if Self::is_luhn_valid(&caps[0]) {
                    hits += 1;
                    self.token_for("CARD", &caps[0])
                } else {
                    caps[0].to_owned()
                }
            })
            .into_owned();

        let step3 = self
            .email_re
            .replace_all(&step2, |caps: &regex::Captures| {
                hits += 1;
                self.token_for("EMAIL", &caps[0])
            })
            .into_owned();

        let step4 = self
            .phone_re
            .replace_all(&step3, |caps: &regex::Captures| {
                hits += 1;
                self.token_for("PHONE", &caps[0])
            })
            .into_owned();

        let step5 = self
            .ipv4_re
            .replace_all(&step4, |caps: &regex::Captures| {
                if Self::is_non_placeholder_ipv4(&caps[0]) {
                    hits += 1;
                    self.token_for("IP", &caps[0])
                } else {
                    caps[0].to_owned()
                }
            })
            .into_owned();

        // Deterministic re-check per SPEC.md: any remaining hit fails the re-check.
        let remaining = self.count_hits(&step5);
        RedactionResult {
            redacted: step5,
            hits_count: hits,
            recheck_passed: remaining == 0,
        }
    }

    fn has_pii(&self, input: &str) -> bool {
        self.count_hits(input) > 0
    }
}

/// Fail-closed Intake classification before any frontier model sees the item.
pub fn classify_intake_data_class(
    redactor: &dyn Redactor,
    goal: &str,
    body: &str,
    labels: &[String],
    repo_marks_pii: bool,
    local_classifier_result: Option<DataClass>,
) -> DataClass {
    if redactor.has_pii(goal) || redactor.has_pii(body) {
        return DataClass::PiiData;
    }
    let lower_labels: Vec<String> = labels.iter().map(|l| l.to_ascii_lowercase()).collect();
    if lower_labels
        .iter()
        .any(|l| l == "pii-data" || l == "pii" || l == "data:pii")
    {
        return DataClass::PiiData;
    }
    if lower_labels.iter().any(|l| l == "pii-handling") {
        return DataClass::PiiHandling;
    }
    if repo_marks_pii {
        return DataClass::PiiData;
    }
    if let Some(cls) = local_classifier_result {
        return cls;
    }

    // Keyword heuristic for PII-related requests: fail closed to PiiData when uncertain
    // and no local classifier was available.
    let combined = format!("{} {}", goal, body).to_ascii_lowercase();
    let pii_hints = [
        "social security",
        "ssn",
        "credit card",
        "customer data",
        "patient record",
        "hipaa",
        "personal data",
        "pii",
    ];
    if pii_hints.iter().any(|h| combined.contains(h)) {
        return DataClass::PiiData;
    }

    DataClass::Public
}
