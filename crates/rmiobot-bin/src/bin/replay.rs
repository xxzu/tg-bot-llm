//! 人设回放测试（开发工具，不参与 bot 运行时）。
//!
//! 照搬「大肥鱼」的做法：从 `conversation_messages` 抽真实群聊对话，
//! 用指定人设（当前人设 / 旧版人设备份）重新生成回复，做 A/B 对比。
//!
//! 只读数据库、不发 Telegram 消息、不打印 API key。
//!
//! 用法：
//! ```text
//! cargo run --release --bin replay -- --dry-run --limit 3
//! cargo run --release --bin replay -- --limit 10
//! cargo run --release --bin replay -- --limit 10 \
//!     --prompt-a config/settings.toml.bak-meow-20261022-185800 \
//!     --prompt-b config/settings.toml
//! ```

use anyhow::{bail, Context, Result};
use async_trait::async_trait;
use rmiobot_agent::{LlmRuntime, ModelSelector};
use rmiobot_config::AppConfig;
use rmiobot_pipeline::limit_reply;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::Row;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

/// 硬上限：防烧 token。
const HARD_LIMIT: usize = 50;
/// 一次最多从库里捞多少条消息用于配对。
const SCAN_ROWS: i64 = 2000;
/// `--with-context` 时带上的历史条数。
const CONTEXT_TURNS: usize = 3;

/// 「论文腔」标记：做不了的事讲原理、总结陈词、书面连接词。
const ACADEMIC_MARKERS: [&str; 7] = [
    "只能说明",
    "不能证明",
    "综上所述",
    "值得注意的是",
    "；",
    "因此",
    "从而",
];

/// 语气词。
const PARTICLES: [char; 7] = ['啦', '咯', '嘛', '诶', '呀', '呜', '～'];

struct Args {
    limit: usize,
    prompt_a: Option<PathBuf>,
    prompt_b: Option<PathBuf>,
    db: Option<PathBuf>,
    env_file: PathBuf,
    dry_run: bool,
    with_context: bool,
    timeout_sec: u64,
    /// 可选：对每条新回复套一层发送前的 `limit_reply`，看截断后的实际发送效果。
    apply_limit: Option<usize>,
}

impl Args {
    fn parse() -> Result<Self> {
        let mut args = Args {
            limit: 10,
            prompt_a: None,
            prompt_b: None,
            db: None,
            env_file: PathBuf::from("config/secrets.env"),
            dry_run: false,
            with_context: false,
            timeout_sec: 90,
            apply_limit: None,
        };
        let mut it = std::env::args().skip(1);
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "--limit" => {
                    let value = it.next().context("--limit 缺少数值")?;
                    let parsed: usize = value
                        .parse()
                        .with_context(|| format!("--limit 需要正整数，收到 {value}"))?;
                    args.limit = parsed.clamp(1, HARD_LIMIT);
                }
                "--prompt-a" => args.prompt_a = Some(PathBuf::from(next(&mut it, "--prompt-a")?)),
                "--prompt-b" => args.prompt_b = Some(PathBuf::from(next(&mut it, "--prompt-b")?)),
                "--db" => args.db = Some(PathBuf::from(next(&mut it, "--db")?)),
                "--env-file" => {
                    args.env_file = PathBuf::from(next(&mut it, "--env-file")?);
                }
                "--timeout" => {
                    let value = next(&mut it, "--timeout")?;
                    args.timeout_sec = value
                        .parse()
                        .with_context(|| format!("--timeout 需要秒数，收到 {value}"))?;
                }
                "--apply-limit" => {
                    let value = next(&mut it, "--apply-limit")?;
                    let parsed: usize = value
                        .parse()
                        .with_context(|| format!("--apply-limit 需要正整数，收到 {value}"))?;
                    args.apply_limit = Some(parsed.clamp(1, 2000));
                }
                "--with-context" => args.with_context = true,
                "--dry-run" => args.dry_run = true,
                "-h" | "--help" => {
                    print_help();
                    std::process::exit(0);
                }
                other => bail!("未知参数: {other}（用 --help 查看用法）"),
            }
        }
        Ok(args)
    }
}

fn next(it: &mut impl Iterator<Item = String>, flag: &str) -> Result<String> {
    it.next().with_context(|| format!("{flag} 缺少取值"))
}

fn print_help() {
    println!(
        r#"人设回放测试：用真实群聊历史重放，A/B 对比人设效果（只读数据库，不发 TG 消息）

用法: replay [选项]

选项:
  --limit N           抽最近 N 段「用户消息 + 当时的回复」，默认 10，上限 {HARD_LIMIT}
  --prompt-a <file>   人设 A：纯文本人设，或任意 settings.toml（自动取 agent.system_prompt）
  --prompt-b <file>   人设 B：同上；省略时用「历史回复」当基线
  --db <path>         只读打开的主库，默认 data/rmiobot.db
  --env-file <path>   密钥环境文件，默认 config/secrets.env（取值永不打印）
  --with-context      额外带上该群最近 {CONTEXT_TURNS} 条消息做上下文
  --apply-limit N     对生成结果套用发送前截断 limit_reply(N)，看实际发出的效果
  --dry-run           不调模型，只打印会测哪些对话
  --timeout N         单次生成超时秒数，默认 90

例:
  replay --dry-run --limit 3
  replay --limit 10 --prompt-a config/settings.toml.bak-meow-20261022-185800 \
         --prompt-b config/settings.toml"#
    );
}

#[derive(Debug, Clone)]
struct Message {
    id: i64,
    chat_id: i64,
    role: String,
    content: String,
    created_at: String,
}

#[derive(Debug, Clone)]
struct Pair {
    user: Message,
    assistant: Message,
}

/// 把按 id 升序排列的消息配成「用户消息 → 紧跟其后的回复」。
///
/// 同一 chat 内按 id 顺序看：`user` 记为待配对，下一条 `assistant` 消费它；
/// 连续两条 user（中间没有回复）时，前一条被丢弃，和线上行为一致。
fn pair_messages(messages: &[Message]) -> Vec<Pair> {
    let mut pending: HashMap<i64, Message> = HashMap::new();
    let mut pairs = Vec::new();
    for message in messages {
        match message.role.as_str() {
            "user" => {
                pending.insert(message.chat_id, message.clone());
            }
            "assistant" => {
                if let Some(user) = pending.remove(&message.chat_id) {
                    pairs.push(Pair {
                        user,
                        assistant: message.clone(),
                    });
                }
            }
            _ => {}
        }
    }
    pairs
}

/// 用户消息是否值得回放：至少 2 个非空白字符，且不是 `/` 开头的命令。
fn eligible_user_text(content: &str) -> bool {
    let trimmed = content.trim();
    !trimmed.starts_with('/') && trimmed.chars().filter(|c| !c.is_whitespace()).count() >= 2
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Metrics {
    chars: usize,
    meow: bool,
    academic: bool,
    particle: bool,
}

impl Metrics {
    fn of(text: &str) -> Self {
        Self {
            chars: text.chars().filter(|c| !c.is_whitespace()).count(),
            meow: text.contains('喵'),
            academic: has_academic_tone(text),
            particle: has_particle(text),
        }
    }
}

fn has_academic_tone(text: &str) -> bool {
    ACADEMIC_MARKERS.iter().any(|marker| text.contains(marker))
}

fn has_particle(text: &str) -> bool {
    text.chars().any(|c| PARTICLES.contains(&c))
}

/// 前 4 个非空白字符（不足 4 个就整句），用于检测「开头重复」。
fn head(text: &str, n: usize) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace())
        .take(n)
        .collect::<String>()
}

fn same_head(new: &str, old: &str) -> bool {
    let old_head = head(old, 4);
    old_head.chars().count() >= 4 && head(new, 4) == old_head
}

fn mark(flag: bool) -> &'static str {
    if flag {
        "✓"
    } else {
        "✗"
    }
}

/// 读人设：settings.toml（或备份）取 `agent.system_prompt`，否则按纯文本处理。
fn load_prompt(path: &Path, nickname: &str) -> Result<String> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("读不到人设文件: {}", path.display()))?;
    let text = match AppConfig::load_from_paths(&[path]) {
        Ok(config) if !config.agent.system_prompt.trim().is_empty() => config.agent.system_prompt,
        _ => raw,
    };
    Ok(text
        .trim()
        .replace("{{bot_nickname}}", nickname)
        .replace("{{chat_type}}", "group"))
}

/// 和 systemd 的 `EnvironmentFile=config/secrets.env` 对齐：把 KEY=VALUE 灌进进程环境。
/// 已有环境变量优先；绝不打印任何取值。
fn load_env_file(path: &Path) -> usize {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return 0;
    };
    let mut loaded = 0;
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim().trim_matches('"').trim_matches('\'');
        if key.is_empty() || std::env::var_os(key).is_some() {
            continue;
        }
        std::env::set_var(key, value);
        loaded += 1;
    }
    loaded
}

struct FixedSelector;

#[async_trait]
impl ModelSelector for FixedSelector {
    async fn selected_model(&self, _chat_id: i64) -> Option<String> {
        None // 交给 LlmRuntime 回落到 agent.default_model
    }
}

async fn open_readonly_pool(url: &str) -> Result<sqlx::SqlitePool> {
    let options = SqliteConnectOptions::from_str(url)
        .with_context(|| format!("解析 SQLite URL 失败: {url}"))?
        .read_only(true)
        .busy_timeout(Duration::from_secs(5));
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .context("只读打开主数据库失败")?;
    Ok(pool)
}

async fn load_messages(pool: &sqlx::SqlitePool) -> Result<Vec<Message>> {
    let rows = sqlx::query(
        "SELECT id, chat_id, role, content, created_at FROM conversation_messages \
         WHERE role IN ('user', 'assistant') ORDER BY id DESC LIMIT ?",
    )
    .bind(SCAN_ROWS)
    .fetch_all(pool)
    .await
    .context("读取 conversation_messages 失败")?;
    let mut messages: Vec<Message> = rows
        .into_iter()
        .map(|row| Message {
            id: row.get("id"),
            chat_id: row.get("chat_id"),
            role: row.get("role"),
            content: row.get("content"),
            created_at: row.get("created_at"),
        })
        .collect();
    messages.reverse(); // 回到 id 升序，便于配对
    Ok(messages)
}

/// DB 里存 UTC，展示成本地时间（+08）。
fn local_time(utc: &str) -> String {
    chrono::NaiveDateTime::parse_from_str(utc, "%Y-%m-%d %H:%M:%S")
        .map(|naive| {
            (naive + chrono::Duration::hours(8))
                .format("%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|_| utc.to_string())
}

fn context_block(all: &[Message], pair: &Pair, nickname: &str) -> String {
    let mut prior: Vec<&Message> = all
        .iter()
        .filter(|m| m.chat_id == pair.user.chat_id && m.id < pair.user.id)
        .collect();
    if prior.len() > CONTEXT_TURNS {
        prior = prior.split_off(prior.len() - CONTEXT_TURNS);
    }
    if prior.is_empty() {
        return String::new();
    }
    let mut block = String::from("【最近的群聊】\n");
    for message in prior {
        let speaker = if message.role == "assistant" {
            nickname
        } else {
            "群友"
        };
        block.push_str(&format!("{speaker}: {}\n", message.content.trim()));
    }
    block.push_str("【当前消息】\n");
    block
}

#[derive(Default)]
struct Bucket {
    count: usize,
    chars: usize,
    meow: usize,
    academic: usize,
    particle: usize,
    head_repeat: usize,
}

impl Bucket {
    fn push(&mut self, metrics: &Metrics, repeated_head: Option<bool>) {
        self.count += 1;
        self.chars += metrics.chars;
        self.meow += usize::from(metrics.meow);
        self.academic += usize::from(metrics.academic);
        self.particle += usize::from(metrics.particle);
        if repeated_head == Some(true) {
            self.head_repeat += 1;
        }
    }

    fn pct(&self, hits: usize) -> String {
        if self.count == 0 {
            "-".to_string()
        } else {
            format!("{:.0}%", hits as f64 * 100.0 / self.count as f64)
        }
    }

    fn avg_chars(&self) -> String {
        if self.count == 0 {
            "-".to_string()
        } else {
            format!("{:.0}", self.chars as f64 / self.count as f64)
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse()?;
    // 配置里用 `env:VAR` 引用密钥，这里补上和 systemd 相同的环境（内容不打印）。
    load_env_file(&args.env_file);
    let config = AppConfig::load().context("加载 RmioBot 配置失败")?;
    let nickname = config.performance.bot_nickname.clone();
    let db_path = args
        .db
        .clone()
        .unwrap_or_else(|| PathBuf::from("data/rmiobot.db"));
    let db_url = format!("sqlite://{}?mode=ro", db_path.display());

    let prompt_a = match &args.prompt_a {
        Some(path) => Some(load_prompt(path, &nickname)?),
        None => Some(load_prompt(Path::new("config/settings.toml"), &nickname)?),
    };
    let prompt_b = match &args.prompt_b {
        Some(path) => Some(load_prompt(path, &nickname)?),
        None => None,
    };

    let pool = open_readonly_pool(&db_url).await?;
    let messages = load_messages(&pool).await?;
    let mut pairs: Vec<Pair> = pair_messages(&messages)
        .into_iter()
        .filter(|pair| eligible_user_text(&pair.user.content))
        .collect();
    let available = pairs.len();
    if pairs.len() > args.limit {
        pairs = pairs.split_off(pairs.len() - args.limit);
    }
    if pairs.is_empty() {
        bail!("没有可回放的对话（库内配对后为空）");
    }

    println!(
        "人设回放: {} 段（库内可用 {available} 段，上限 {HARD_LIMIT}）| 模型 {} | max_tokens {} | 喵 = {}",
        pairs.len(),
        config.agent.default_model,
        config.agent.max_output_tokens,
        nickname
    );
    if args.dry_run {
        println!("[dry-run] 不调用模型，仅列出待测对话\n");
    }

    let runtime = if args.dry_run {
        None
    } else {
        Some(LlmRuntime::new(
            config.agent.clone(),
            Arc::new(FixedSelector),
        ))
    };

    let mut origin = Bucket::default();
    let mut bucket_a = Bucket::default();
    let mut bucket_b = Bucket::default();

    for (index, pair) in pairs.iter().enumerate() {
        let original = pair.assistant.content.trim().to_string();
        let original_metrics = Metrics::of(&original);
        origin.push(&original_metrics, None);

        println!(
            "\n[{}] chat={} {} (UTC {})",
            index + 1,
            pair.user.chat_id,
            local_time(&pair.user.created_at),
            pair.user.created_at
        );
        println!("[用户] {}", pair.user.content.trim());
        println!("[原] {original}");

        if args.dry_run {
            println!(
                "指标(原): 字数 {}, 喵 {}, 论文腔 {}, 语气词 {}",
                original_metrics.chars,
                mark(original_metrics.meow),
                mark(original_metrics.academic),
                mark(original_metrics.particle)
            );
            continue;
        }

        let runtime = runtime.as_ref().context("LLM runtime 未初始化")?;
        let mut user_message = pair.user.content.trim().to_string();
        if args.with_context {
            let block = context_block(&messages, pair, &nickname);
            if !block.is_empty() {
                user_message = format!("{block}{user_message}");
            }
        }

        for (label, prompt, bucket) in [
            ("A", prompt_a.as_deref(), &mut bucket_a),
            ("B", prompt_b.as_deref(), &mut bucket_b),
        ] {
            let Some(prompt) = prompt else { continue };
            let result = runtime
                .chat_once(pair.user.chat_id, prompt, &user_message, args.timeout_sec)
                .await;
            match result {
                Ok(reply) => {
                    let reply = match args.apply_limit {
                        Some(limit) => limit_reply(&reply, limit),
                        None => reply.trim().to_string(),
                    };
                    let metrics = Metrics::of(&reply);
                    let repeated = same_head(&reply, &original);
                    bucket.push(&metrics, Some(repeated));
                    println!("[新/{label}] {reply}");
                    println!(
                        "指标 {label}: 字数 {}→{}, 喵 {}→{}, 论文腔 {}→{}, 语气词 {}→{}, 开头重复 {}",
                        original_metrics.chars,
                        metrics.chars,
                        mark(original_metrics.meow),
                        mark(metrics.meow),
                        mark(original_metrics.academic),
                        mark(metrics.academic),
                        mark(original_metrics.particle),
                        mark(metrics.particle),
                        mark(repeated)
                    );
                }
                Err(error) => {
                    println!("[新/{label}] <生成失败: {error}>");
                }
            }
        }
    }

    if args.dry_run {
        println!("\n[dry-run] 结束：共 {} 段，未调用模型。", pairs.len());
        return Ok(());
    }

    println!("\n=== 汇总 (n={}) ===", pairs.len());
    println!(
        "{:<6}{:>10}{:>10}{:>10}{:>10}{:>12}",
        "版本", "平均字数", "喵命中", "论文腔", "语气词", "开头重复"
    );
    println!(
        "{:<6}{:>10}{:>10}{:>10}{:>10}{:>12}",
        "原",
        origin.avg_chars(),
        origin.pct(origin.meow),
        origin.pct(origin.academic),
        origin.pct(origin.particle),
        "-"
    );
    for (label, bucket) in [("A", &bucket_a), ("B", &bucket_b)] {
        if bucket.count == 0 {
            continue;
        }
        println!(
            "{:<6}{:>10}{:>10}{:>10}{:>10}{:>12}",
            format!("{label}(n={})", bucket.count),
            bucket.avg_chars(),
            bucket.pct(bucket.meow),
            bucket.pct(bucket.academic),
            bucket.pct(bucket.particle),
            bucket.pct(bucket.head_repeat)
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(id: i64, chat_id: i64, role: &str, content: &str) -> Message {
        Message {
            id,
            chat_id,
            role: role.to_string(),
            content: content.to_string(),
            created_at: "2026-11-07 15:59:34".to_string(),
        }
    }

    #[test]
    fn academic_tone_detects_explainer_and_allows_casual() {
        // 改前典型症状：做不了的事讲原理、书面总结。
        assert!(has_academic_tone(
            "喝水多尿多只能说明排水通畅，不能证明肾好。"
        ));
        assert!(has_academic_tone("综上所述，多喝水没坏处"));
        assert!(has_academic_tone("尿多；也可能是糖尿病"));
        // 改后目标语气：说人话，不该被判成论文腔。
        assert!(!has_academic_tone("喝多尿多很正常啦"));
        assert!(!has_academic_tone("行喵，这下总不人机了吧喵"));
    }

    #[test]
    fn particle_detection_matches_soft_tone_only() {
        assert!(has_particle("行啦～"));
        assert!(has_particle("好嘛"));
        assert!(!has_particle("因此"));
        assert!(!has_particle("只能说明这个结论"));
    }

    #[test]
    fn pairs_user_with_following_reply_and_skips_commands() {
        let messages = vec![
            msg(1, 100, "user", "在吗"),
            msg(2, 100, "assistant", "在呀～"),
            msg(3, 100, "user", "/start"),
            msg(4, 100, "assistant", "命令的回复"),
            msg(5, 100, "user", "今天好累"),
            msg(6, 100, "assistant", "那就早点睡嘛"),
            // 另一个群的消息不能串到 100 群里
            msg(7, 200, "user", "别的群"),
            msg(8, 200, "assistant", "别的群回复"),
        ];
        let pairs: Vec<Pair> = pair_messages(&messages)
            .into_iter()
            .filter(|pair| eligible_user_text(&pair.user.content))
            .collect();
        assert_eq!(pairs.len(), 3);
        assert_eq!(pairs[0].user.id, 1);
        assert_eq!(pairs[0].assistant.id, 2);
        assert_eq!(pairs[1].user.id, 5);
        assert_eq!(pairs[1].assistant.id, 6);
        assert_eq!(pairs[2].user.chat_id, 200);
        assert!(pairs.iter().all(|pair| pair.user.content != "/start"));
    }

    #[test]
    fn head_repeat_needs_four_shared_chars() {
        assert!(same_head("在呀～有事就说嘛", "在呀～有事说"));
        assert!(!same_head("行喵，这下总不人机了吧喵", "喝水多尿多只能说明"));
        // 历史回复太短时不判重复，避免误报
        assert!(!same_head("在吗在吗", "在"));
    }
}
