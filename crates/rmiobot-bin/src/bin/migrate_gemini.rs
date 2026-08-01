use anyhow::{bail, Context, Result};
use rmiobot_config::AppConfig;
use rmiobot_storage::{
    backup_sqlite, connect_all, migrate_bayes, migrate_group_admin, LegacyMigrationReport,
};
use std::path::{Path, PathBuf};

struct Args {
    legacy_dir: PathBuf,
    backup_dir: PathBuf,
    apply: bool,
}

fn parse_args() -> Result<Args> {
    let mut legacy_dir = None;
    let mut backup_dir = PathBuf::from("data/migration-backups");
    let mut apply = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--apply" => apply = true,
            "--backup-dir" => {
                backup_dir = args
                    .next()
                    .map(PathBuf::from)
                    .context("--backup-dir 缺少路径")?;
            }
            "-h" | "--help" => {
                println!(
                    "用法: migrate_gemini <gemini-data-dir> [--backup-dir DIR] [--apply]\n\
                     默认只做 dry-run；--apply 会先在线备份两个目标数据库，再提交迁移。"
                );
                std::process::exit(0);
            }
            value if value.starts_with('-') => bail!("未知参数: {value}"),
            value if legacy_dir.is_none() => legacy_dir = Some(PathBuf::from(value)),
            value => bail!("多余参数: {value}"),
        }
    }
    Ok(Args {
        legacy_dir: legacy_dir.context("缺少 GeminiBot data 目录")?,
        backup_dir,
        apply,
    })
}

fn print_report(label: &str, report: &LegacyMigrationReport) {
    println!(
        "{label}: group_settings={} warnings={} bot_whitelist={} bot_pending={} \
         ignored_users={} banned_users={} violations={} bayes_states={} bayes_samples={} \
         spam_records={} applied={}",
        report.group_settings,
        report.warnings,
        report.bot_whitelist,
        report.bot_pending,
        report.ignored_users,
        report.banned_users,
        report.violations,
        report.bayes_states,
        report.bayes_samples,
        report.spam_records,
        report.applied
    );
}

fn legacy_db(dir: &Path, name: &str) -> Result<PathBuf> {
    let path = dir.join(name);
    if !path.is_file() {
        bail!("缺少旧数据库: {}", path.display());
    }
    Ok(path)
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = parse_args()?;
    let group_admin = legacy_db(&args.legacy_dir, "group_admin.db")?;
    let bayes = legacy_db(&args.legacy_dir, "bayes_spam.db")?;
    let config = AppConfig::load().context("加载 RmioBot 配置失败")?;
    let pools = connect_all(&config.database_url, &config.bayes_database_url).await?;

    if args.apply {
        let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
        backup_sqlite(
            &pools.main,
            &args.backup_dir.join(format!("rmiobot-{stamp}.db")),
        )
        .await?;
        backup_sqlite(
            &pools.bayes,
            &args.backup_dir.join(format!("bayes_spam-{stamp}.db")),
        )
        .await?;
        println!("目标数据库备份完成：{}", args.backup_dir.display());
    }

    let group_report = migrate_group_admin(&pools.main, &group_admin, args.apply).await?;
    let bayes_report = migrate_bayes(&pools.bayes, &bayes, args.apply).await?;
    print_report("group_admin", &group_report);
    print_report("bayes", &bayes_report);
    if !args.apply {
        println!("dry-run 已回滚；确认报告后添加 --apply 才会写入。");
    }
    Ok(())
}
