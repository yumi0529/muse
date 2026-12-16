//! Minimal UI translation: Japanese (default) and English.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::settings::Language;

static ENGLISH: AtomicBool = AtomicBool::new(false);

pub fn set_language(lang: Language) {
    ENGLISH.store(matches!(lang, Language::English), Ordering::Relaxed);
}

/// Pick the string for the current UI language.
pub fn t(ja: &'static str, en: &'static str) -> &'static str {
    if ENGLISH.load(Ordering::Relaxed) { en } else { ja }
}
