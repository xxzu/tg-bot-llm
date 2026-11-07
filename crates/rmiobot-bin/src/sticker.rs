//! 表情包库 service：解析表情包名、按上限导入 Telegram 表情包并写入 CLIP 向量。
//!
//! Handler 只负责鉴权与回执；真正的下载、编码、入库都在这里完成，便于单测。

use crate::state::AppState;
use rmiobot_storage::{ImportedSticker, StickerImportOutcome};
use teloxide::prelude::*;
use tracing::{info, warn};

/// 相邻两张之间稍作停顿，避免 `getFile` 触发 Telegram 频控。
const IMPORT_STEP_DELAY_MS: u64 = 150;

/// 单次导入的计划：处理多少张、被哪个上限截断。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImportPlan {
    pub limit: usize,
    pub truncated_by_set_limit: bool,
    pub truncated_by_library_limit: bool,
}

/// 计算本次导入实际处理多少张。
///
/// 先按 `import_max_per_set` 截断，再按 `library_max_per_chat` 剩余空间截断。
pub fn plan_import(
    requested: usize,
    existing: usize,
    import_max_per_set: u32,
    library_max_per_chat: u32,
) -> ImportPlan {
    let set_cap = import_max_per_set as usize;
    let mut limit = requested.min(set_cap);
    let truncated_by_set_limit = limit < requested;

    let room = (library_max_per_chat as usize).saturating_sub(existing);
    let truncated_by_library_limit = limit > room;
    if truncated_by_library_limit {
        limit = room;
    }

    ImportPlan {
        limit,
        truncated_by_set_limit,
        truncated_by_library_limit,
    }
}

/// 解析 `CatHappy` / `https://t.me/addstickers/CatHappy` / 带空格的输入。
///
/// Telegram 包名只允许字母、数字和下划线，因此先去掉所有空白再取最后一段路径。
pub fn parse_sticker_set_name(input: &str) -> Result<String, String> {
    let compact: String = input.chars().filter(|ch| !ch.is_whitespace()).collect();
    if compact.is_empty() {
        return Err("用法：/导入表情包 <包名或 t.me 链接>，例：/导入表情包 CatHappy".to_string());
    }
    let without_query = compact.split(['?', '#']).next().unwrap_or("");
    let trimmed = without_query.trim_end_matches('/');
    if trimmed.is_empty() || trimmed.ends_with("addstickers") {
        return Err("链接里缺少表情包名，例：https://t.me/addstickers/CatHappy".to_string());
    }
    let name = trimmed
        .rsplit('/')
        .next()
        .unwrap_or("")
        .trim_start_matches('@');
    if name.is_empty()
        || name.len() > 64
        || !name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
    {
        return Err(format!(
            "无法识别的表情包名「{name}」，只支持英文字母、数字和下划线。"
        ));
    }
    Ok(name.to_string())
}

/// 一次导入的结果，用于拼回执。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ImportReport {
    pub imported: u32,
    pub skipped_existing: u32,
    pub skipped_unsupported: u32,
    pub failed: u32,
    pub library_total: u32,
    pub import_max_per_set: u32,
    pub library_max_per_chat: u32,
    pub plan: ImportPlan,
}

impl Default for ImportPlan {
    fn default() -> Self {
        Self {
            limit: 0,
            truncated_by_set_limit: false,
            truncated_by_library_limit: false,
        }
    }
}

/// 渲染导入回执（对齐大肥鱼的四件事：导入、跳过、库存、上限提示）。
pub fn render_import_report(set_title: &str, report: &ImportReport) -> String {
    let mut lines = vec![format!(
        "✅ 表情包「{set_title}」导入完成：导入 {} 张，跳过 {} 张（已存在），当前表情库 {} 张。",
        report.imported, report.skipped_existing, report.library_total
    )];
    if report.skipped_unsupported > 0 {
        lines.push(format!(
            "另有 {} 张动图/视频贴纸没有可用缩略图，已跳过。",
            report.skipped_unsupported
        ));
    }
    if report.failed > 0 {
        lines.push(format!(
            "{} 张下载或编码失败，稍后重新导入即可补齐（已入库的不会重复编码）。",
            report.failed
        ));
    }
    if report.plan.truncated_by_set_limit {
        lines.push(format!(
            "单次最多导入 {} 张，本包剩余部分未处理，可再执行一次继续导入。",
            report.import_max_per_set
        ));
    }
    if report.plan.truncated_by_library_limit {
        lines.push(format!(
            "本群表情库已达上限 {} 张，先 /清表情库 confirm 再导入。",
            report.library_max_per_chat
        ));
    }
    lines.join("\n")
}

/// 渲染 `/表情库` 回执：数量、来源分布、最近用过的几张（只出数字与时间）。
pub fn render_library_stats(stats: &rmiobot_storage::StickerLibraryStats) -> String {
    if stats.total == 0 {
        return "📭 本群表情库还是空的。\n用 /导入表情包 <包名或 t.me 链接> 收一批，我平时也会自己攒。"
            .to_string();
    }
    let mut lines = vec![
        format!("📚 本群表情库共 {} 张", stats.total),
        format!("• 导入（Telegram 表情包）：{} 张", stats.imported),
        format!("• 平时收集：{} 张", stats.collected),
    ];
    if stats.recent.is_empty() {
        lines.push(String::new());
        lines.push("最近还没有发送记录。".to_string());
        return lines.join("\n");
    }
    lines.push(String::new());
    lines.push("最近用过：".to_string());
    for row in &stats.recent {
        let label = row.emoji.as_deref().unwrap_or("贴纸");
        let when = row.last_used_at.as_deref().unwrap_or("未知时间");
        lines.push(format!(
            "• {label} · 用过 {} 次 · {when}",
            row.use_count.max(0)
        ));
    }
    lines.join("\n")
}

/// 导入一个 Telegram 表情包到本群表情库。
///
/// - 单次最多 `sticker.import_max_per_set` 张；
/// - 单群总量不超过 `sticker.library_max_per_chat`；
/// - 已存在的 `file_id` 直接跳过，不重复下载或编码。
pub async fn import_sticker_set(
    bot: &Bot,
    state: &AppState,
    chat_id: i64,
    input: &str,
) -> Result<String, String> {
    let name = parse_sticker_set_name(input)?;
    let Some(embeddings) = state.sticker_embeddings.as_ref() else {
        return Err(
            "Chinese-CLIP 贴纸编码器未启用（ml.sticker_embeddings.enabled=false），无法导入表情包。"
                .to_string(),
        );
    };
    let set = bot
        .get_sticker_set(name.clone())
        .await
        .map_err(|error| format!("获取表情包 {name} 失败：{error}"))?;
    let set_title = if set.title.trim().is_empty() {
        name.clone()
    } else {
        set.title.clone()
    };

    let existing = state
        .media_learning
        .library_count(chat_id)
        .await
        .map_err(|error| format!("读取本群表情库失败：{error}"))? as usize;
    let plan = plan_import(
        set.stickers.len(),
        existing,
        state.config.sticker.import_max_per_set,
        state.config.sticker.library_max_per_chat,
    );
    let mut report = ImportReport {
        library_total: u32::try_from(existing).unwrap_or(u32::MAX),
        import_max_per_set: state.config.sticker.import_max_per_set,
        library_max_per_chat: state.config.sticker.library_max_per_chat,
        plan,
        ..ImportReport::default()
    };
    if plan.limit == 0 {
        return Ok(render_import_report(&set_title, &report));
    }

    for sticker in set.stickers.iter().take(plan.limit) {
        let file_id = sticker.file.id.0.clone();
        let file_unique_id = sticker.file.unique_id.0.clone();
        match state.media_learning.sticker_exists(chat_id, &file_id).await {
            Ok(true) => {
                report.skipped_existing += 1;
                continue;
            }
            Ok(false) => {}
            Err(error) => {
                warn!(?error, chat_id, %file_id, "检查表情是否已存在失败，跳过该张");
                report.failed += 1;
                continue;
            }
        }

        // 动图/视频贴纸本身不能直接解码，优先用 Telegram 给的静态缩略图。
        let source_file = match sticker.thumbnail.as_ref() {
            Some(thumb) => thumb.file.id.clone(),
            None if sticker.flags.is_animated || sticker.flags.is_video => {
                report.skipped_unsupported += 1;
                continue;
            }
            None => sticker.file.id.clone(),
        };

        let bytes = match crate::media::download_limited(
            bot,
            &source_file,
            state.config.agent.media_max_bytes,
        )
        .await
        {
            Ok(bytes) => bytes,
            Err(error) => {
                warn!(?error, chat_id, %file_id, "下载表情缩略图失败");
                report.failed += 1;
                continue;
            }
        };
        let embedding = match embeddings.embed_image(&bytes).await {
            Ok(embedding) => embedding,
            Err(error) => {
                warn!(?error, chat_id, %file_id, "表情图片编码失败");
                report.failed += 1;
                continue;
            }
        };

        let emoji = sticker.emoji.clone();
        let set_name = sticker.set_name.clone().or_else(|| Some(name.clone()));
        let imported = ImportedSticker {
            file_unique_id,
            file_id: file_id.clone(),
            emoji: emoji.clone(),
            set_name: set_name.clone(),
            description: sticker_description(emoji.as_deref(), set_name.as_deref()),
            model_id: embeddings.model_id().to_string(),
            embedding,
        };
        match state.media_learning.import_sticker(chat_id, &imported).await {
            Ok(StickerImportOutcome::Inserted) => report.imported += 1,
            Ok(StickerImportOutcome::SkippedExisting) => report.skipped_existing += 1,
            Err(error) => {
                warn!(?error, chat_id, %file_id, "表情入库失败");
                report.failed += 1;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(IMPORT_STEP_DELAY_MS)).await;
    }

    if let Ok(total) = state.media_learning.library_count(chat_id).await {
        report.library_total = total;
    }
    info!(
        chat_id,
        set = %name,
        imported = report.imported,
        skipped_existing = report.skipped_existing,
        skipped_unsupported = report.skipped_unsupported,
        failed = report.failed,
        library_total = report.library_total,
        "表情包导入完成"
    );
    Ok(render_import_report(&set_title, &report))
}

fn sticker_description(emoji: Option<&str>, set_name: Option<&str>) -> String {
    let mut parts = vec!["Telegram 表情包".to_string()];
    if let Some(emoji) = emoji {
        parts.push(format!("emoji={emoji}"));
    }
    if let Some(set_name) = set_name {
        parts.push(format!("set={set_name}"));
    }
    parts.join("；")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sticker_set_name_is_parsed_from_plain_name_link_and_spaces() {
        for raw in [
            "CatHappy",
            "  CatHappy  ",
            "Cat Happy",
            "https://t.me/addstickers/CatHappy",
            "https://t.me/addstickers/CatHappy/",
            "https://t.me/addstickers/CatHappy?single",
            "t.me/addstickers/CatHappy",
            "@CatHappy",
        ] {
            assert_eq!(
                parse_sticker_set_name(raw).expect(raw),
                "CatHappy",
                "输入 {raw:?} 应解析出 CatHappy"
            );
        }

        assert!(parse_sticker_set_name("   ").is_err());
        assert!(parse_sticker_set_name("https://t.me/addstickers/").is_err());
        assert!(parse_sticker_set_name("bad name!").is_err());
    }

    #[test]
    fn import_is_capped_by_per_set_limit_and_library_limit() {
        let capped = plan_import(120, 0, 60, 300);
        assert_eq!(capped.limit, 60);
        assert!(capped.truncated_by_set_limit);
        assert!(!capped.truncated_by_library_limit);

        let room_limited = plan_import(50, 290, 60, 300);
        assert_eq!(room_limited.limit, 10);
        assert!(!room_limited.truncated_by_set_limit);
        assert!(room_limited.truncated_by_library_limit);

        let full = plan_import(50, 300, 60, 300);
        assert_eq!(full.limit, 0);
        assert!(full.truncated_by_library_limit);

        let normal = plan_import(12, 7, 60, 300);
        assert_eq!(normal.limit, 12);
        assert!(!normal.truncated_by_set_limit);
        assert!(!normal.truncated_by_library_limit);
    }

    #[test]
    fn library_stats_render_counts_sources_and_recent_rows() {
        use rmiobot_storage::{StickerLibraryStats, StickerUsageRow};

        let empty = render_library_stats(&StickerLibraryStats::default());
        assert!(empty.contains("还是空的"));

        let stats = StickerLibraryStats {
            total: 74,
            imported: 60,
            collected: 14,
            recent: vec![
                StickerUsageRow {
                    file_id: "abc".to_string(),
                    emoji: Some("😂".to_string()),
                    use_count: 3,
                    last_used_at: Some("2026-11-07 12:00:00".to_string()),
                },
                StickerUsageRow {
                    file_id: "def".to_string(),
                    emoji: None,
                    use_count: 1,
                    last_used_at: Some("2026-11-06 09:30:00".to_string()),
                },
            ],
        };
        let text = render_library_stats(&stats);
        assert!(text.contains("共 74 张"));
        assert!(text.contains("导入（Telegram 表情包）：60 张"));
        assert!(text.contains("平时收集：14 张"));
        assert!(text.contains("😂 · 用过 3 次 · 2026-11-07 12:00:00"));
        assert!(text.contains("贴纸 · 用过 1 次"));
    }

    #[test]
    fn import_report_mentions_counts_and_truncation() {
        let report = ImportReport {
            imported: 42,
            skipped_existing: 8,
            library_total: 74,
            import_max_per_set: 60,
            library_max_per_chat: 300,
            plan: plan_import(120, 0, 60, 300),
            ..ImportReport::default()
        };
        let text = render_import_report("Cat Happy", &report);
        assert!(text.contains("导入 42 张"));
        assert!(text.contains("跳过 8 张（已存在）"));
        assert!(text.contains("当前表情库 74 张"));
        assert!(text.contains("单次最多导入 60 张"));
    }
}
