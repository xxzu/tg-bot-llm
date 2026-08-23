#![deny(unused_must_use)]

#[cfg(feature = "candle-judge")]
mod candle_judge;
mod embedding;
mod judge;
mod model;
mod sticker_embedding;
mod turbo_index;

#[cfg(feature = "candle-judge")]
pub use candle_judge::CandleFollowUpJudge;
pub use embedding::{EmbeddingModel, RemoteEmbeddingModel};
pub use judge::{build_follow_up_judge, HeuristicFollowUpJudge};
pub use model::{model_dir, model_files_present};
pub use sticker_embedding::{ChineseClipOnnx, StickerEmbeddingModel};
pub use turbo_index::TurboVectorIndex;
