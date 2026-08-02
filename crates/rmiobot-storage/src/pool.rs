use anyhow::{anyhow, Context, Result};
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteSynchronous,
};
use std::path::Path;
use std::str::FromStr;
use std::sync::OnceLock;
use std::time::Duration;

static SQLITE_VEC_REGISTER_RESULT: OnceLock<i32> = OnceLock::new();

#[derive(Clone)]
pub struct StoragePools {
    pub main: SqlitePool,
    pub bayes: SqlitePool,
}

pub async fn connect_main(database_url: &str) -> Result<SqlitePool> {
    register_sqlite_vec()?;
    ensure_sqlite_parent(database_url)?;
    let options = production_sqlite_options(database_url)?;
    let pool = SqlitePoolOptions::new()
        .max_connections(5)
        .connect_with(options)
        .await
        .with_context(|| format!("连接主数据库失败: {database_url}"))?;
    sqlx::migrate!("./migrations")
        .run(&pool)
        .await
        .context("主库 migration 失败")?;
    Ok(pool)
}

fn register_sqlite_vec() -> Result<()> {
    type ExtensionEntry = unsafe extern "C" fn(
        *mut libsqlite3_sys::sqlite3,
        *mut *mut std::os::raw::c_char,
        *const libsqlite3_sys::sqlite3_api_routines,
    ) -> std::os::raw::c_int;

    let result = *SQLITE_VEC_REGISTER_RESULT.get_or_init(|| {
        // SAFETY: sqlite-vec exposes the SQLite extension entrypoint without its
        // C parameters. SQLite requires the same symbol cast to ExtensionEntry.
        let entry = unsafe {
            std::mem::transmute::<*const (), ExtensionEntry>(
                sqlite_vec::sqlite3_vec_init as *const (),
            )
        };
        // SAFETY: `entry` is sqlite-vec's process-lifetime extension entrypoint.
        unsafe { libsqlite3_sys::sqlite3_auto_extension(Some(entry)) }
    });
    if result == libsqlite3_sys::SQLITE_OK {
        Ok(())
    } else {
        Err(anyhow!("注册 sqlite-vec 扩展失败: SQLite code={result}"))
    }
}

pub async fn connect_bayes(database_url: &str) -> Result<SqlitePool> {
    ensure_sqlite_parent(database_url)?;
    let options = production_sqlite_options(database_url)?;
    let pool = SqlitePoolOptions::new()
        .max_connections(5)
        .connect_with(options)
        .await
        .with_context(|| format!("连接 bayes 数据库失败: {database_url}"))?;
    sqlx::migrate!("./migrations_bayes")
        .run(&pool)
        .await
        .context("bayes migration 失败")?;
    Ok(pool)
}

fn production_sqlite_options(database_url: &str) -> Result<SqliteConnectOptions> {
    Ok(SqliteConnectOptions::from_str(database_url)
        .with_context(|| format!("解析 SQLite URL 失败: {database_url}"))?
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .busy_timeout(Duration::from_secs(5)))
}

pub async fn connect_all(main_url: &str, bayes_url: &str) -> Result<StoragePools> {
    let main = connect_main(main_url).await?;
    let bayes = connect_bayes(bayes_url).await?;
    Ok(StoragePools { main, bayes })
}

fn ensure_sqlite_parent(url: &str) -> Result<()> {
    if let Some(path) = sqlite_file_path(url) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("创建目录失败: {}", parent.display()))?;
        }
    }
    Ok(())
}

fn sqlite_file_path(url: &str) -> Option<std::path::PathBuf> {
    let stripped = url.strip_prefix("sqlite://")?;
    let path_part = stripped.split('?').next()?;
    if path_part == ":memory:" {
        return None;
    }
    Some(Path::new(path_part).to_path_buf())
}

#[cfg(test)]
pub fn in_memory_bayes_url(name: &str) -> String {
    format!("sqlite://file:{name}?mode=memory&cache=shared")
}

#[cfg(test)]
pub fn in_memory_main_url(name: &str) -> String {
    format!("sqlite://file:{name}?mode=memory&cache=shared")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn in_memory_migrations_apply() {
        let main_url = in_memory_main_url("rmiobot_test_main");
        let bayes_url = in_memory_bayes_url("rmiobot_test_bayes");
        let pools = connect_all(&main_url, &bayes_url).await.expect("connect");
        let row: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM group_settings")
            .fetch_one(&pools.main)
            .await
            .expect("query");
        assert_eq!(row.0, 0);
    }
}
