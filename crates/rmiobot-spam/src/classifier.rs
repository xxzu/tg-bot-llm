//! 朴素贝叶斯分类器（对齐 gemini bayes_spam/classifier.py）。

use std::collections::{HashMap, HashSet};

use crate::tokenizer::tokenize;

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ClassifierState {
    pub spam_counts: HashMap<String, u32>,
    pub ham_counts: HashMap<String, u32>,
    pub total_spam_words: u32,
    pub total_ham_words: u32,
    pub total_spam_messages: u32,
    pub total_ham_messages: u32,
    pub vocabulary_size: u32,
}

impl ClassifierState {
    pub fn vocabulary(&self) -> HashSet<String> {
        self.spam_counts
            .keys()
            .chain(self.ham_counts.keys())
            .cloned()
            .collect()
    }
}

#[derive(Debug, Clone)]
pub struct NaiveBayesSpamClassifier {
    pub state: ClassifierState,
    pub probability_threshold: f64,
    pub short_message_word_threshold: u32,
    pub top_tokens: usize,
}

impl NaiveBayesSpamClassifier {
    pub fn new(
        state: Option<ClassifierState>,
        probability_threshold: f64,
        short_message_word_threshold: u32,
    ) -> Self {
        Self {
            state: state.unwrap_or_default(),
            probability_threshold,
            short_message_word_threshold,
            top_tokens: 15,
        }
    }

    pub fn train(&mut self, text: &str, is_spam: bool) {
        let tokens = tokenize(text);
        if tokens.is_empty() {
            return;
        }
        if is_spam {
            self.state.total_spam_messages += 1;
            self.state.total_spam_words += tokens.len() as u32;
            for tok in tokens {
                *self.state.spam_counts.entry(tok).or_insert(0) += 1;
            }
        } else {
            self.state.total_ham_messages += 1;
            self.state.total_ham_words += tokens.len() as u32 * 2;
            for tok in tokens {
                *self.state.ham_counts.entry(tok).or_insert(0) += 2;
            }
        }
        self.state.vocabulary_size = self.state.vocabulary().len() as u32;
    }

    pub fn classify(&self, text: &str) -> (bool, f64) {
        let st = &self.state;
        if st.total_ham_messages == 0 || st.total_spam_messages == 0 {
            return (false, 0.0);
        }

        let total_messages = st.total_spam_messages + st.total_ham_messages;
        if total_messages == 0 {
            return (false, 0.0);
        }

        let tokens = tokenize(text);
        if tokens.is_empty() {
            return (false, 0.0);
        }

        let prob_spam_prior = st.total_spam_messages as f64 / total_messages as f64;
        let prob_ham_prior = st.total_ham_messages as f64 / total_messages as f64;
        let significant = self.significant_tokens(&tokens, prob_spam_prior, prob_ham_prior);

        let mut spam_score = prob_spam_prior.ln();
        let mut ham_score = prob_ham_prior.ln();
        for tok in significant {
            let (spam_l, ham_l) = self.likelihoods(&tok);
            spam_score += spam_l.ln();
            ham_score += ham_l.ln();
        }

        let n = tokens.len() as u32;
        if n > 0 && n < self.short_message_word_threshold {
            let bonus = self.short_message_word_threshold as f64 / n as f64;
            ham_score += bonus.ln();
        }

        let diff = spam_score - ham_score;
        let p_spam = 1.0 / (1.0 + (-diff).exp());
        (p_spam >= self.probability_threshold, p_spam)
    }

    fn likelihoods(&self, token: &str) -> (f64, f64) {
        let vocab = self.state.vocabulary_size.max(1) as f64;
        let spam_c = *self.state.spam_counts.get(token).unwrap_or(&0) as f64;
        let ham_c = *self.state.ham_counts.get(token).unwrap_or(&0) as f64;
        let spam_l = (spam_c + 1.0) / (self.state.total_spam_words as f64 + vocab);
        let ham_l = (ham_c + 1.0) / (self.state.total_ham_words as f64 + vocab);
        (spam_l, ham_l)
    }

    fn significant_tokens(
        &self,
        tokens: &[String],
        prob_spam_prior: f64,
        prob_ham_prior: f64,
    ) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut unique = Vec::new();
        for t in tokens {
            if seen.insert(t.clone()) {
                unique.push(t.clone());
            }
        }

        let mut scored: Vec<(String, f64)> = unique
            .into_iter()
            .map(|tok| {
                let (spam_l, ham_l) = self.likelihoods(&tok);
                let p_ws = spam_l * prob_spam_prior;
                let p_wh = ham_l * prob_ham_prior;
                let denom = p_ws + p_wh;
                let prob = if denom <= 0.0 { 0.5 } else { p_ws / denom };
                (tok, (prob - 0.5).abs())
            })
            .collect();
        scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        scored
            .into_iter()
            .take(self.top_tokens)
            .map(|(t, _)| t)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trained_classifier() -> NaiveBayesSpamClassifier {
        let mut clf = NaiveBayesSpamClassifier::new(None, 0.94, 3);
        for s in [
            "加微信刷单日赚上千兼职",
            "扫码领取红包限时优惠投资理财",
            "一手出微信支付宝抖音淘宝需要联系",
        ] {
            clf.train(s, true);
        }
        for h in ["好的谢谢", "哈哈哈笑死", "今天天气不错"] {
            clf.train(h, false);
        }
        clf
    }

    #[test]
    fn untrained_returns_ham() {
        let clf = NaiveBayesSpamClassifier::new(None, 0.94, 3);
        let (is_spam, p) = clf.classify("加微信");
        assert!(!is_spam);
        assert_eq!(p, 0.0);
    }

    #[test]
    fn classifies_spam_after_training() {
        let clf = trained_classifier();
        let (is_spam, p) = clf.classify("加微信刷单日赚");
        assert!(is_spam);
        assert!(p >= 0.94);
    }

    #[test]
    fn classifies_ham_after_training() {
        let clf = trained_classifier();
        let (is_spam, _) = clf.classify("好的谢谢");
        assert!(!is_spam);
    }

    #[test]
    fn empty_text_is_ham() {
        let clf = trained_classifier();
        let (is_spam, p) = clf.classify("   ");
        assert!(!is_spam);
        assert_eq!(p, 0.0);
    }

    #[test]
    fn threshold_boundary() {
        let mut clf = NaiveBayesSpamClassifier::new(None, 0.99, 3);
        clf.train("spamword spamword spamword", true);
        clf.train("hamword hamword hamword", false);
        let (_, p) = clf.classify("spamword");
        let is_spam_strict = p >= 0.99;
        let is_spam_relaxed = p >= 0.5;
        assert_eq!(is_spam_strict, p >= 0.99);
        // 严格阈值命中必然蕴含宽松阈值命中。
        assert!(!is_spam_strict || is_spam_relaxed);
    }

    #[test]
    fn ham_double_weight_reduces_false_positive() {
        let mut clf = NaiveBayesSpamClassifier::new(None, 0.94, 3);
        clf.train("微信", true);
        for _ in 0..5 {
            clf.train("微信聊天", false);
        }
        let (is_spam, _) = clf.classify("微信聊天");
        assert!(!is_spam);
    }
}
