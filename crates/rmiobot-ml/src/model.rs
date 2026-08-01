//! 本地模型文件探测：判断 candle judge 权重是否就位。
//! 纯文件系统检查，默认构建即可单测，不需要下载任何模型。

use std::path::{Path, PathBuf};

/// candle judge 所需的最小文件集合（对齐 docs/candle-integration.md §7.1 目录布局）。
const REQUIRED_FILES: [&str; 2] = ["tokenizer.json", "config.json"];
/// 权重文件候选（任一存在即可）。
const WEIGHT_CANDIDATES: [&str; 3] = ["model.safetensors", "model.gguf", "model-q4.gguf"];

/// 模型目录：`{models_dir}/{model_id}`。
pub fn model_dir(models_dir: &str, model_id: &str) -> PathBuf {
    Path::new(models_dir).join(model_id)
}

/// 判断指定模型的权重与配置文件是否齐备。
pub fn model_files_present(models_dir: &str, model_id: &str) -> bool {
    let dir = model_dir(models_dir, model_id);
    if !dir.is_dir() {
        return false;
    }
    let required_ok = REQUIRED_FILES.iter().all(|f| dir.join(f).is_file());
    let weight_ok = WEIGHT_CANDIDATES.iter().any(|f| dir.join(f).is_file());
    required_ok && weight_ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir(tag: &str) -> PathBuf {
        let mut base = std::env::temp_dir();
        base.push(format!("rmiobot_ml_{tag}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        base
    }

    #[test]
    fn missing_dir_is_absent() {
        assert!(!model_files_present("/nonexistent/path/xyz", "m"));
    }

    #[test]
    fn partial_files_not_present() {
        let base = temp_dir("partial");
        let md = base.join("m");
        fs::create_dir_all(&md).unwrap();
        fs::write(md.join("tokenizer.json"), "{}").unwrap();
        // 缺 config.json 与权重
        assert!(!model_files_present(base.to_str().unwrap(), "m"));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn complete_files_present() {
        let base = temp_dir("complete");
        let md = base.join("phi");
        fs::create_dir_all(&md).unwrap();
        fs::write(md.join("tokenizer.json"), "{}").unwrap();
        fs::write(md.join("config.json"), "{}").unwrap();
        fs::write(md.join("model.safetensors"), b"\x00").unwrap();
        assert!(model_files_present(base.to_str().unwrap(), "phi"));
        let _ = fs::remove_dir_all(&base);
    }
}
