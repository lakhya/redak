use regex::Regex;

#[derive(Debug, Clone)]
pub struct PiiPreset {
    pub id: &'static str,
    pub name: &'static str,
    pub label: &'static str,
    pub pattern: &'static str,
    pub case_insensitive: bool,
}

pub fn passes_luhn(value: &str) -> bool {
    let digits: Vec<u32> = value.chars().filter_map(|c| c.to_digit(10)).collect();
    if !(13..=19).contains(&digits.len()) {
        return false;
    }
    let mut sum = 0u32;
    let mut alt = false;
    for &d in digits.iter().rev() {
        let mut n = d;
        if alt {
            n *= 2;
            if n > 9 {
                n -= 9;
            }
        }
        sum += n;
        alt = !alt;
    }
    sum % 10 == 0
}

fn is_valid_phone_boundary(haystack: &str, start: usize, end: usize) -> bool {
    // Reject digit runs belonging to a longer number or space/hyphen-grouped card
    let before = haystack[..start].chars().rev().take(2).collect::<Vec<_>>();
    if let Some(&c) = before.first() {
        if c.is_ascii_digit() {
            return false;
        }
        if (c == ' ' || c == '-' || c == '.') && before.get(1).is_some_and(|x| x.is_ascii_digit()) {
            return false;
        }
    }
    let after = haystack[end..].chars().take(2).collect::<Vec<_>>();
    if let Some(&c) = after.first() {
        if c.is_ascii_digit() {
            return false;
        }
        if (c == ' ' || c == '-' || c == '.') && after.get(1).is_some_and(|x| x.is_ascii_digit()) {
            return false;
        }
    }
    true
}

impl PiiPreset {
    pub fn compile(&self) -> Result<Regex, regex::Error> {
        let pat = if self.case_insensitive {
            format!("(?i){}", self.pattern)
        } else {
            self.pattern.to_string()
        };
        Regex::new(&pat)
    }

    pub fn validate(&self, haystack: &str, start: usize, end: usize) -> bool {
        let matched = &haystack[start..end];
        match self.id {
            "credit_card" => passes_luhn(matched),
            "phone" => is_valid_phone_boundary(haystack, start, end),
            _ => true,
        }
    }
}

pub fn all_presets() -> Vec<PiiPreset> {
    vec![
        PiiPreset {
            id: "email",
            name: "Email Addresses",
            label: "EMAIL",
            pattern: r"\b[A-Za-z0-9._%+\-]+@[A-Za-z0-9.\-]+\.[A-Za-z]{2,}\b",
            case_insensitive: true,
        },
        PiiPreset {
            id: "phone",
            name: "Phone Numbers",
            label: "PHONE",
            pattern: r"(?:\+\d{1,3}[\s.\-]?)?(?:\(\d{2,4}\)|\d{2,4})[\s.\-]\d{3,4}[\s.\-]\d{3,4}",
            case_insensitive: false,
        },
        PiiPreset {
            id: "ssn",
            name: "SSN (US)",
            label: "SSN",
            pattern: r"\b\d{3}-\d{2}-\d{4}\b",
            case_insensitive: false,
        },
        PiiPreset {
            id: "credit_card",
            name: "Credit Cards",
            label: "CARD",
            pattern: r"\b(?:\d[\s\-]?){13,18}\d\b",
            case_insensitive: false,
        },
        PiiPreset {
            id: "ipv4",
            name: "IPv4 Addresses",
            label: "IP",
            pattern: r"\b(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)\.){3}(?:25[0-5]|2[0-4]\d|1?\d?\d)\b",
            case_insensitive: false,
        },
        PiiPreset {
            id: "iban",
            name: "IBAN",
            label: "IBAN",
            pattern: r"\b[A-Z]{2}\d{2}[A-Z0-9]{11,30}\b",
            case_insensitive: false,
        },
        PiiPreset {
            id: "date",
            name: "Dates",
            label: "DATE",
            pattern: r"\b(?:\d{4}-\d{2}-\d{2}|\d{1,2}/\d{1,2}/\d{2,4})\b",
            case_insensitive: false,
        },
    ]
}
