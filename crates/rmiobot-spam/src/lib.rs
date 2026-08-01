#![deny(unused_must_use)]

mod classifier;
mod cleaner;
mod detector;
mod rules;
mod tokenizer;

pub use classifier::{ClassifierState, NaiveBayesSpamClassifier};
pub use detector::{
    content_hash, scope_for_chat, BayesSpamConfig, BayesSpamDetector, ClassificationResult,
    ClassificationSource, SCOPE_GLOBAL,
};
pub use rules::{check_chinese_spacing_spam, RuleResult};
pub use tokenizer::tokenize;
