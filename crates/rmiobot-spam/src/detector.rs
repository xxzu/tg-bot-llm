//! 群消息广告检测入口（对齐 gemini bayes_spam/detector.py）。

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use sha2::{Digest, Sha256};

use crate::classifier::{ClassifierState, NaiveBayesSpamClassifier};
use crate::rules::check_chinese_spacing_spam;

pub const SCOPE_GLOBAL: &str = "global";

pub fn scope_for_chat(chat_id: i64) -> String {
    if chat_id == 0 {
        SCOPE_GLOBAL.to_string()
    } else {
        format!("chat:{chat_id}")
    }
}

pub fn content_hash(text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    format!("{:x}", hasher.finalize())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClassificationSource {
    Rule,
    Cache,
    Bayes,
}

impl ClassificationSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rule => "rule",
            Self::Cache => "cache",
            Self::Bayes => "bayes",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClassificationResult {
    pub is_spam: bool,
    pub p_spam: f64,
    pub source: Option<ClassificationSource>,
}

impl ClassificationResult {
    pub fn ham() -> Self {
        Self {
            is_spam: false,
            p_spam: 0.0,
            source: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct BayesSpamConfig {
    pub enabled: bool,
    pub probability_threshold: f64,
    pub chinese_space_threshold: f64,
    pub short_message_word_threshold: u32,
}

impl Default for BayesSpamConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            probability_threshold: 0.94,
            chinese_space_threshold: 0.8,
            short_message_word_threshold: 3,
        }
    }
}

const DEFAULT_SPAM_SEEDS: &[&str] = &[
    "加微信刷单日赚上千兼职",
    "扫码领取红包限时优惠投资理财",
    "一手出微信支付宝抖音淘宝需要联系",
    "CDN加速服务器免备案大带宽直播推拉流",
];

const DEFAULT_HAM_SEEDS: &[&str] = &[
    "好的谢谢",
    "哈哈哈笑死",
    "今天天气不错",
    "这个问题我也不确定",
];

struct InnerStore {
    states: HashMap<String, ClassifierState>,
    samples: HashMap<(String, String, String), String>,
    seeded: HashMap<String, bool>,
}

impl InnerStore {
    fn new() -> Self {
        Self {
            states: HashMap::new(),
            samples: HashMap::new(),
            seeded: HashMap::new(),
        }
    }

    fn load_classifier(&self, scope: &str, config: &BayesSpamConfig) -> NaiveBayesSpamClassifier {
        let state = self.states.get(scope).cloned().unwrap_or_default();
        NaiveBayesSpamClassifier::new(
            Some(state),
            config.probability_threshold,
            config.short_message_word_threshold,
        )
    }

    fn save_classifier(&mut self, scope: &str, clf: &NaiveBayesSpamClassifier) {
        self.states.insert(scope.to_string(), clf.state.clone());
    }

    fn get_sample_label(&self, text: &str, scope: &str, target: &str) -> Option<String> {
        let h = content_hash(text);
        self.samples
            .get(&(h, scope.to_string(), target.to_string()))
            .cloned()
    }

    fn seed_if_empty(&mut self, scope: &str, config: &BayesSpamConfig) {
        if *self.seeded.get(scope).unwrap_or(&false) {
            return;
        }
        let state = self.states.get(scope);
        if let Some(st) = state {
            if st.total_spam_messages > 0 && st.total_ham_messages > 0 {
                self.seeded.insert(scope.to_string(), true);
                return;
            }
        }
        for s in DEFAULT_SPAM_SEEDS {
            self.train_scope(scope, s, true, config);
        }
        for h in DEFAULT_HAM_SEEDS {
            self.train_scope(scope, h, false, config);
        }
        self.seeded.insert(scope.to_string(), true);
    }

    fn train_scope(&mut self, scope: &str, text: &str, is_spam: bool, config: &BayesSpamConfig) {
        let mut clf = self.load_classifier(scope, config);
        clf.train(text, is_spam);
        self.save_classifier(scope, &clf);
    }
}

/// 线程安全的内存检测器（单测与 pre_gate 使用；持久化留给 rmiobot-storage）。
pub struct BayesSpamDetector {
    config: BayesSpamConfig,
    store: Mutex<InnerStore>,
}

impl BayesSpamDetector {
    pub fn new(config: BayesSpamConfig) -> Self {
        Self {
            config,
            store: Mutex::new(InnerStore::new()),
        }
    }

    pub fn with_seeds(config: BayesSpamConfig) -> Self {
        let detector = Self::new(config.clone());
        detector.ensure_ready(0);
        detector.ensure_ready(1);
        detector
    }

    pub fn config(&self) -> &BayesSpamConfig {
        &self.config
    }

    fn lock_store(&self) -> MutexGuard<'_, InnerStore> {
        self.store.lock().expect("spam store lock")
    }

    pub fn ensure_ready(&self, chat_id: i64) {
        let mut store = self.lock_store();
        store.seed_if_empty(SCOPE_GLOBAL, &self.config);
        store.seed_if_empty(&scope_for_chat(chat_id), &self.config);
    }

    pub fn classify_message(
        &self,
        text: &str,
        chat_id: i64,
        user_display_name: &str,
    ) -> ClassificationResult {
        if !self.config.enabled {
            return ClassificationResult::ham();
        }
        let body = text.trim();
        if body.is_empty() {
            return ClassificationResult::ham();
        }

        self.ensure_ready(chat_id);

        let rule = check_chinese_spacing_spam(body, self.config.chinese_space_threshold, 5);
        if rule.is_spam {
            return ClassificationResult {
                is_spam: true,
                p_spam: 1.0,
                source: Some(ClassificationSource::Rule),
            };
        }

        for (target, value) in [
            ("message_content", body),
            ("user_name", user_display_name.trim()),
        ] {
            if value.is_empty() {
                continue;
            }
            if let Some(hit) = self.classify_target(value, chat_id, target) {
                return hit;
            }
        }
        ClassificationResult::ham()
    }

    fn classify_target(
        &self,
        text: &str,
        chat_id: i64,
        target: &str,
    ) -> Option<ClassificationResult> {
        let scopes = [scope_for_chat(chat_id), SCOPE_GLOBAL.to_string()];
        let store = self.lock_store();

        for scope in &scopes {
            if let Some(label) = store.get_sample_label(text, scope, target) {
                if label == "spam" {
                    return Some(ClassificationResult {
                        is_spam: true,
                        p_spam: 1.0,
                        source: Some(ClassificationSource::Cache),
                    });
                }
                if label == "ham" {
                    return Some(ClassificationResult {
                        is_spam: false,
                        p_spam: 0.0,
                        source: Some(ClassificationSource::Cache),
                    });
                }
            }
        }

        for scope in &scopes {
            let clf = store.load_classifier(scope, &self.config);
            let (is_spam, p_spam) = clf.classify(text);
            if is_spam {
                return Some(ClassificationResult {
                    is_spam: true,
                    p_spam,
                    source: Some(ClassificationSource::Bayes),
                });
            }
        }
        None
    }

    pub fn train_spam(&self, text: &str, chat_id: Option<i64>) {
        let scope = scope_for_chat(chat_id.unwrap_or(0));
        let mut store = self.lock_store();
        store.train_scope(&scope, text, true, &self.config);
        if scope != SCOPE_GLOBAL {
            store.train_scope(SCOPE_GLOBAL, text, true, &self.config);
        }
        let h = content_hash(text);
        store.samples.insert(
            (h, scope, "message_content".to_string()),
            "spam".to_string(),
        );
    }

    pub fn train_ham(&self, text: &str, chat_id: Option<i64>) {
        let scope = scope_for_chat(chat_id.unwrap_or(0));
        let mut store = self.lock_store();
        store.train_scope(&scope, text, false, &self.config);
        if scope != SCOPE_GLOBAL {
            store.train_scope(SCOPE_GLOBAL, text, false, &self.config);
        }
        let h = content_hash(text);
        store
            .samples
            .insert((h, scope, "message_content".to_string()), "ham".to_string());
    }

    pub fn export_state(&self, scope: &str) -> ClassifierState {
        self.lock_store()
            .states
            .get(scope)
            .cloned()
            .unwrap_or_default()
    }

    pub fn restore_state(&self, scope: &str, state: ClassifierState) {
        let mut store = self.lock_store();
        store.states.insert(scope.to_string(), state);
        store.seeded.insert(scope.to_string(), true);
    }

    pub fn restore_sample_label(&self, hash: &str, scope: &str, target: &str, label: &str) {
        let mut store = self.lock_store();
        store.samples.insert(
            (hash.to_string(), scope.to_string(), target.to_string()),
            label.to_string(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_detector_always_ham() {
        let det = BayesSpamDetector::new(BayesSpamConfig {
            enabled: false,
            ..Default::default()
        });
        let r = det.classify_message("加微信刷单日赚", 100, "");
        assert!(!r.is_spam);
    }

    #[test]
    fn seeded_detector_catches_spam() {
        let det = BayesSpamDetector::with_seeds(BayesSpamConfig::default());
        let r = det.classify_message("加微信刷单日赚", 100, "");
        assert!(r.is_spam);
        assert!(r.p_spam >= 0.94);
        assert_eq!(r.source, Some(ClassificationSource::Bayes));
    }

    #[test]
    fn seeded_detector_allows_ham() {
        let det = BayesSpamDetector::with_seeds(BayesSpamConfig::default());
        let r = det.classify_message("好的谢谢", 100, "");
        assert!(!r.is_spam);
    }

    #[test]
    fn rule_catches_spaced_chinese() {
        let det = BayesSpamDetector::with_seeds(BayesSpamConfig::default());
        let r = det.classify_message("跟 单 像 捡 钱 一 起 赚", 100, "");
        assert!(r.is_spam);
        assert_eq!(r.source, Some(ClassificationSource::Rule));
    }

    #[test]
    fn training_updates_classification() {
        let det = BayesSpamDetector::new(BayesSpamConfig {
            probability_threshold: 0.5,
            ..Default::default()
        });
        det.train_ham("独家优惠", Some(1));
        det.train_spam("独家优惠限时加微信", Some(1));
        let r = det.classify_message("独家优惠限时加微信刷单", 1, "");
        assert!(r.is_spam);
    }

    #[test]
    fn cache_label_short_circuits() {
        let det = BayesSpamDetector::with_seeds(BayesSpamConfig::default());
        det.train_ham("特殊短语测试", Some(42));
        let r = det.classify_message("特殊短语测试", 42, "");
        assert!(!r.is_spam);
        assert_eq!(r.source, Some(ClassificationSource::Cache));
    }
}
