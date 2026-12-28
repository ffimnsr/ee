use std::collections::BTreeMap;

use regex::Regex;

use super::types::{RuntimeInjectionMatch, RuntimeLanguage};

struct InjectionMatcher {
    regex: Regex,
    priority: i32,
    canonical_id: String,
    display_name: String,
}

pub(super) struct InjectionMatchers {
    entries: Vec<InjectionMatcher>,
}

impl InjectionMatchers {
    pub(super) fn new() -> Self {
        Self { entries: Vec::new() }
    }

    pub(super) fn rebuild(&mut self, languages: &BTreeMap<String, RuntimeLanguage>) {
        let mut entries = languages
            .values()
            .filter_map(|language| {
                let pattern = language.injection_regex()?;
                let regex = Regex::new(pattern).ok()?;
                Some(InjectionMatcher {
                    regex,
                    priority: language.match_priority(),
                    canonical_id: language.canonical_id().to_string(),
                    display_name: language.display_name().to_string(),
                })
            })
            .collect::<Vec<_>>();
        entries.sort_by(|left, right| {
            right
                .priority
                .cmp(&left.priority)
                .then_with(|| left.canonical_id.cmp(&right.canonical_id))
        });
        self.entries = entries;
    }

    pub(super) fn find_match(&self, injection_language: &str) -> Option<RuntimeInjectionMatch> {
        self.entries.iter().find(|matcher| matcher.regex.is_match(injection_language)).map(
            |matcher| RuntimeInjectionMatch {
                canonical_id: matcher.canonical_id.clone(),
                display_name: matcher.display_name.clone(),
            },
        )
    }
}
