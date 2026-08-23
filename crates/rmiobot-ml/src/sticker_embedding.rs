use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use image::imageops::FilterType;
use ort::{session::Session, value::Tensor};
use rmiobot_config::MlStickerEmbeddingsConfig;
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokenizers::{
    models::wordpiece::WordPiece, normalizers::bert::BertNormalizer,
    pre_tokenizers::bert::BertPreTokenizer, Tokenizer,
};

const IMAGE_SIZE: usize = 224;
const IMAGE_MEAN: [f32; 3] = [0.481_454_66, 0.457_827_5, 0.408_210_73];
const IMAGE_STD: [f32; 3] = [0.268_629_54, 0.261_302_6, 0.275_777_1];
const CLS_TOKEN_ID: i64 = 101;
const SEP_TOKEN_ID: i64 = 102;
const PAD_TOKEN_ID: i64 = 0;

/// 图文双编码器边界。贴纸图片和中文查询必须由同一模型编码到共享空间。
#[async_trait]
pub trait StickerEmbeddingModel: Send + Sync {
    fn model_id(&self) -> &str;
    fn dimension(&self) -> usize;
    async fn embed_image(&self, bytes: &[u8]) -> Result<Vec<f32>>;
    async fn embed_text(&self, text: &str) -> Result<Vec<f32>>;
}

struct ChineseClipInner {
    image_session: Mutex<Session>,
    text_session: Mutex<Session>,
    tokenizer: Tokenizer,
    dimension: usize,
    context_length: usize,
}

#[derive(Clone)]
pub struct ChineseClipOnnx {
    model_id: String,
    timeout: Duration,
    inner: Arc<ChineseClipInner>,
}

impl ChineseClipOnnx {
    pub async fn from_config(config: &MlStickerEmbeddingsConfig) -> Result<Self> {
        let config = config.clone();
        tokio::task::spawn_blocking(move || Self::load(config))
            .await
            .context("等待 Chinese-CLIP 初始化任务失败")?
    }

    fn load(config: MlStickerEmbeddingsConfig) -> Result<Self> {
        for (label, path) in [
            ("图像模型", config.image_model_path.as_str()),
            ("文本模型", config.text_model_path.as_str()),
            ("词表", config.vocab_path.as_str()),
            ("ONNX Runtime 动态库", config.runtime_library_path.as_str()),
        ] {
            if !Path::new(path).is_file() {
                return Err(anyhow!("Chinese-CLIP {label}不存在: {path}"));
            }
        }

        let _environment_initialized = ort::init_from(&config.runtime_library_path)
            .with_context(|| {
                format!(
                    "加载 ONNX Runtime 动态库失败: {}",
                    config.runtime_library_path
                )
            })?
            .with_name("rmiobot-chinese-clip")
            .commit();
        ort::environment::Environment::current()
            .map_err(|error| anyhow!("获取 ONNX Runtime Environment 失败: {error}"))?
            .set_log_level(ort::logging::LogLevel::Warning);

        let image_session = Session::builder()
            .context("创建 Chinese-CLIP 图像 Session builder 失败")?
            .with_intra_threads(config.intra_threads)
            .map_err(|error| anyhow!("配置 Chinese-CLIP 图像线程数失败: {error}"))?
            .commit_from_file(&config.image_model_path)
            .map_err(|error| {
                anyhow!(
                    "加载 Chinese-CLIP 图像模型失败（{}）: {error}",
                    config.image_model_path
                )
            })?;
        let text_session = Session::builder()
            .context("创建 Chinese-CLIP 文本 Session builder 失败")?
            .with_intra_threads(config.intra_threads)
            .map_err(|error| anyhow!("配置 Chinese-CLIP 文本线程数失败: {error}"))?
            .commit_from_file(&config.text_model_path)
            .map_err(|error| {
                anyhow!(
                    "加载 Chinese-CLIP 文本模型失败（{}）: {error}",
                    config.text_model_path
                )
            })?;

        let wordpiece = WordPiece::from_file(&config.vocab_path)
            .unk_token("[UNK]".into())
            .max_input_chars_per_word(200)
            .build()
            .map_err(|error| anyhow!("加载 Chinese-CLIP 词表失败: {error}"))?;
        let mut tokenizer = Tokenizer::new(wordpiece);
        tokenizer
            .with_normalizer(Some(BertNormalizer::new(true, true, Some(true), true)))
            .map_err(|error| anyhow!("配置 Chinese-CLIP tokenizer normalizer 失败: {error}"))?;
        tokenizer.with_pre_tokenizer(Some(BertPreTokenizer));

        Ok(Self {
            model_id: config.model_id,
            timeout: Duration::from_millis(config.timeout_ms),
            inner: Arc::new(ChineseClipInner {
                image_session: Mutex::new(image_session),
                text_session: Mutex::new(text_session),
                tokenizer,
                dimension: config.dimension,
                context_length: config.context_length,
            }),
        })
    }

    async fn run_blocking<F>(&self, operation: &'static str, task: F) -> Result<Vec<f32>>
    where
        F: FnOnce(Arc<ChineseClipInner>) -> Result<Vec<f32>> + Send + 'static,
    {
        let inner = Arc::clone(&self.inner);
        let handle = tokio::task::spawn_blocking(move || task(inner));
        tokio::time::timeout(self.timeout, handle)
            .await
            .with_context(|| format!("Chinese-CLIP {operation}超时"))?
            .with_context(|| format!("Chinese-CLIP {operation}任务异常退出"))?
    }
}

#[async_trait]
impl StickerEmbeddingModel for ChineseClipOnnx {
    fn model_id(&self) -> &str {
        &self.model_id
    }

    fn dimension(&self) -> usize {
        self.inner.dimension
    }

    async fn embed_image(&self, bytes: &[u8]) -> Result<Vec<f32>> {
        let bytes = bytes.to_vec();
        self.run_blocking("图像编码", move |inner| {
            let input = preprocess_image(&bytes)?;
            let tensor = Tensor::from_array(([1, 3, IMAGE_SIZE, IMAGE_SIZE], input))
                .context("创建 Chinese-CLIP 图像输入失败")?;
            let mut session = inner
                .image_session
                .lock()
                .map_err(|_| anyhow!("Chinese-CLIP 图像 Session 锁已损坏"))?;
            let outputs = session
                .run(ort::inputs!["image" => tensor])
                .context("运行 Chinese-CLIP 图像编码失败")?;
            let (_, values) = outputs["unnorm_image_features"]
                .try_extract_tensor::<f32>()
                .context("读取 Chinese-CLIP 图像向量失败")?;
            normalize(values, inner.dimension)
        })
        .await
    }

    async fn embed_text(&self, text: &str) -> Result<Vec<f32>> {
        let text = text.trim().to_string();
        if text.is_empty() {
            return Err(anyhow!("Chinese-CLIP 查询文本不能为空"));
        }
        self.run_blocking("文本编码", move |inner| {
            let ids = tokenize(&inner.tokenizer, &text, inner.context_length)?;
            let tensor = Tensor::from_array(([1, inner.context_length], ids))
                .context("创建 Chinese-CLIP 文本输入失败")?;
            let mut session = inner
                .text_session
                .lock()
                .map_err(|_| anyhow!("Chinese-CLIP 文本 Session 锁已损坏"))?;
            let outputs = session
                .run(ort::inputs!["text" => tensor])
                .context("运行 Chinese-CLIP 文本编码失败")?;
            let (_, values) = outputs["unnorm_text_features"]
                .try_extract_tensor::<f32>()
                .context("读取 Chinese-CLIP 文本向量失败")?;
            normalize(values, inner.dimension)
        })
        .await
    }
}

fn preprocess_image(bytes: &[u8]) -> Result<Vec<f32>> {
    let image = image::load_from_memory(bytes)
        .context("解码贴纸图片失败")?
        .resize_exact(IMAGE_SIZE as u32, IMAGE_SIZE as u32, FilterType::CatmullRom)
        .to_rgb8();
    let mut values = vec![0.0; 3 * IMAGE_SIZE * IMAGE_SIZE];
    let plane = IMAGE_SIZE * IMAGE_SIZE;
    for (index, pixel) in image.pixels().enumerate() {
        for channel in 0..3 {
            values[channel * plane + index] =
                (f32::from(pixel[channel]) / 255.0 - IMAGE_MEAN[channel]) / IMAGE_STD[channel];
        }
    }
    Ok(values)
}

fn tokenize(tokenizer: &Tokenizer, text: &str, context_length: usize) -> Result<Vec<i64>> {
    let encoding = tokenizer
        .encode(text, false)
        .map_err(|error| anyhow!("Chinese-CLIP 中文分词失败: {error}"))?;
    let mut ids = Vec::with_capacity(context_length);
    ids.push(CLS_TOKEN_ID);
    ids.extend(
        encoding
            .get_ids()
            .iter()
            .take(context_length.saturating_sub(2))
            .map(|id| i64::from(*id)),
    );
    ids.push(SEP_TOKEN_ID);
    ids.resize(context_length, PAD_TOKEN_ID);
    Ok(ids)
}

fn normalize(values: &[f32], expected_dimension: usize) -> Result<Vec<f32>> {
    if values.len() != expected_dimension {
        return Err(anyhow!(
            "Chinese-CLIP 向量维度不匹配: expected={expected_dimension} got={}",
            values.len()
        ));
    }
    if values.iter().any(|value| !value.is_finite()) {
        return Err(anyhow!("Chinese-CLIP 返回了非有限向量"));
    }
    let norm = values.iter().map(|value| value * value).sum::<f32>().sqrt();
    if !norm.is_finite() || norm <= f32::EPSILON {
        return Err(anyhow!("Chinese-CLIP 返回了零向量"));
    }
    Ok(values.iter().map(|value| value / norm).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_vectors() {
        let normalized = normalize(&[3.0, 4.0], 2).expect("normalize");
        assert!((normalized[0] - 0.6).abs() < 1e-6);
        assert!((normalized[1] - 0.8).abs() < 1e-6);
    }

    #[test]
    fn rejects_wrong_dimension() {
        assert!(normalize(&[1.0], 2).is_err());
    }
}
