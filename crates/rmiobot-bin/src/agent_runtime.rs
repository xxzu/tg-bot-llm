use async_trait::async_trait;
use grammers_client::peer::Peer;
use grammers_client::Client as MtprotoClient;
use grammers_mtsender::SenderPool;
use grammers_session::storages::MemorySession;
use rmiobot_agent::{ModerationRuntime, StickerRuntime};
use rmiobot_config::AgentToolsConfig;
use rmiobot_ml::StickerEmbeddingModel;
use rmiobot_storage::{
    pick_sticker, GroupSettingsRepo, MediaLearningStore, MessageCacheStore, ModerationRecordsRepo,
    SpamWarningsRepo, STICKER_CANDIDATE_LIMIT,
};
use serde::Deserialize;
use std::sync::Arc;
use teloxide::prelude::*;
use teloxide::types::{ChatPermissions, FileId, InputFile, MessageId, UserId};
use tracing::{info, warn};

const MIN_MUTE_SECONDS: u64 = 30;
const MAX_MUTE_SECONDS: u64 = 2_592_000;

pub struct TelegramStickerRuntime {
    bot: Bot,
    media: MediaLearningStore,
    embeddings: Option<Arc<dyn StickerEmbeddingModel>>,
    min_ready_count: u32,
    no_repeat_hours: u64,
}

impl TelegramStickerRuntime {
    pub fn new(
        bot: Bot,
        media: MediaLearningStore,
        embeddings: Option<Arc<dyn StickerEmbeddingModel>>,
        min_ready_count: u32,
        no_repeat_hours: u64,
    ) -> Self {
        Self {
            bot,
            media,
            embeddings,
            min_ready_count: min_ready_count.max(1),
            no_repeat_hours,
        }
    }
}

#[async_trait]
impl StickerRuntime for TelegramStickerRuntime {
    async fn is_available(&self, chat_id: i64) -> bool {
        if chat_id >= 0 {
            return false;
        }
        let Some(embeddings) = self.embeddings.as_ref() else {
            return false;
        };
        match self
            .media
            .ready_sticker_count(chat_id, embeddings.model_id(), embeddings.dimension())
            .await
        {
            Ok(count) => count >= self.min_ready_count,
            Err(error) => {
                warn!(?error, chat_id, "检查语义表情包库存失败，隐藏工具");
                false
            }
        }
    }

    async fn send(&self, chat_id: i64, query: &str) -> Result<String, String> {
        let Some(embeddings) = self.embeddings.as_ref() else {
            return Ok("未发送表情包：Chinese-CLIP 检索尚未配置，请直接用文字回复。".to_string());
        };
        let query = query.trim();
        if query.is_empty() {
            return Ok("未发送表情包：缺少要表达的情绪或含义。".to_string());
        }
        let embedding = match embeddings.embed_text(query).await {
            Ok(embedding) => embedding,
            Err(error) => {
                warn!(
                    ?error,
                    chat_id, "Chinese-CLIP 文本编码失败，按未发送返回 Agent"
                );
                return Ok("未发送表情包：暂时无法理解查询含义，请直接用文字回复。".to_string());
            }
        };
        // 取 CLIP top-N 候选，过滤掉 no_repeat_hours 窗口内发过的，再按「语义优先、偏好次之」挑一张。
        let candidates = match self
            .media
            .semantic_candidates(
                chat_id,
                embeddings.model_id(),
                &embedding,
                STICKER_CANDIDATE_LIMIT,
                self.no_repeat_hours,
            )
            .await
        {
            Ok(candidates) => candidates,
            Err(error) => {
                warn!(?error, chat_id, "语义表情包检索失败，按未发送返回 Agent");
                return Ok(format!("未发送表情包：{error}。请直接用文字回复。"));
            }
        };
        let Some(sticker) = pick_sticker(&candidates, sticker_pick_roll(chat_id)) else {
            return Ok(if candidates.is_empty() {
                "未发送表情包：当前群还没有完成语义学习的候选，请直接用文字回复。".to_string()
            } else {
                "未发送表情包：合适的表情最近都发过了，请直接用文字回复。".to_string()
            });
        };
        let file_id = sticker.file_id.clone();
        let emoji = sticker.emoji.clone();
        self.bot
            .send_sticker(ChatId(chat_id), InputFile::file_id(FileId(file_id.clone())))
            .await
            .map_err(|error| format!("发送表情包失败: {error}"))?;
        // 记录本次发送：写入 24h 不重发窗口，同时累加偏好计数。
        if let Err(error) = self.media.record_sticker_sent(chat_id, &file_id).await {
            warn!(?error, chat_id, %file_id, "记录表情包发送失败");
        }
        Ok(format!(
            "表情包已发送{}",
            emoji
                .as_deref()
                .map(|emoji| format!("（{emoji}）"))
                .unwrap_or_default()
        ))
    }
}

/// 从候选池里挑一张时的轮转值：时间纳秒混入 chat_id，避免总挑同一张。
fn sticker_pick_roll(chat_id: i64) -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.subsec_nanos() as u64)
        .unwrap_or(0);
    nanos ^ (chat_id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum AgentModAction {
    Delete,
    Warn,
    Mute,
    Unmute,
    Kick,
    Ban,
}

#[derive(Debug, Deserialize)]
struct AgentModRequest {
    action: AgentModAction,
    target_user_id: Option<i64>,
    message_id: Option<i32>,
    duration_sec: Option<u64>,
    #[serde(default)]
    reason: String,
}

impl AgentModRequest {
    fn parse(arguments: &str) -> Result<Self, String> {
        let request: Self = serde_json::from_str(arguments)
            .map_err(|error| format!("群管参数解析失败: {error}"))?;
        match request.action {
            AgentModAction::Delete if request.message_id.is_none() => {
                return Err("delete 必须提供 message_id".to_string());
            }
            AgentModAction::Delete => {}
            _ if request.target_user_id.is_none() => {
                return Err("该群管动作必须提供 target_user_id".to_string());
            }
            _ => {}
        }
        if let Some(seconds) = request.duration_sec {
            if !(MIN_MUTE_SECONDS..=MAX_MUTE_SECONDS).contains(&seconds) {
                return Err(format!(
                    "duration_sec 必须在 {MIN_MUTE_SECONDS}..={MAX_MUTE_SECONDS} 之间"
                ));
            }
        }
        Ok(request)
    }
}

#[derive(Clone)]
struct MtprotoUsernameResolver {
    client: MtprotoClient,
}

impl MtprotoUsernameResolver {
    async fn connect(config: &AgentToolsConfig, bot_token: &str) -> Result<Option<Self>, String> {
        if config.member_resolver_api_id == 0 {
            return Ok(None);
        }
        // Bot Token 可以无交互重新授权，因此使用内存会话，避免与业务库的 SQLite
        // 原生符号冲突。进程重启时只会重新建立 MTProto 会话。
        let session = std::sync::Arc::new(MemorySession::default());
        let SenderPool { runner, handle, .. } =
            SenderPool::new(session, config.member_resolver_api_id);
        tokio::spawn(runner.run());
        let client = MtprotoClient::new(handle);
        if !client
            .is_authorized()
            .await
            .map_err(|error| format!("检查 MTProto Bot 授权失败: {error}"))?
        {
            client
                .bot_sign_in(bot_token, config.member_resolver_api_hash.trim())
                .await
                .map_err(|error| format!("MTProto Bot 登录失败: {error}"))?;
        }
        info!("内嵌 Rust MTProto username resolver 已就绪");
        Ok(Some(Self { client }))
    }

    async fn resolve(&self, username: &str) -> Result<Option<i64>, String> {
        let peer = self
            .client
            .resolve_username(username)
            .await
            .map_err(|error| format!("MTProto 用户名解析失败: {error}"))?;
        let Some(peer) = peer else {
            return Ok(None);
        };
        let Peer::User(user) = peer else {
            return Ok(None);
        };
        let username_matches = user
            .username()
            .into_iter()
            .chain(user.usernames())
            .any(|resolved| resolved.eq_ignore_ascii_case(username));
        if !username_matches {
            return Err("MTProto 返回的 username 与请求不一致，已拒绝".to_string());
        }
        Ok(user.id().bot_api_dialog_id())
    }
}

pub async fn resolve_username_diagnostic(
    config: &AgentToolsConfig,
    bot_token: &str,
    username: &str,
) -> Result<Option<i64>, String> {
    let username = username.trim().trim_start_matches('@');
    if username.is_empty() {
        return Err("username 不能为空".to_string());
    }
    let resolver = MtprotoUsernameResolver::connect(config, bot_token)
        .await?
        .ok_or_else(|| "MTProto username resolver 未启用".to_string())?;
    resolver.resolve(username).await
}

pub struct TelegramModerationRuntime {
    bot: Bot,
    warnings: SpamWarningsRepo,
    groups: GroupSettingsRepo,
    moderation: ModerationRecordsRepo,
    members: MessageCacheStore,
    resolver: Option<MtprotoUsernameResolver>,
}

impl TelegramModerationRuntime {
    pub async fn new(
        bot: Bot,
        warnings: SpamWarningsRepo,
        groups: GroupSettingsRepo,
        moderation: ModerationRecordsRepo,
        members: MessageCacheStore,
        tools: AgentToolsConfig,
        bot_token: &str,
    ) -> Result<Self, String> {
        let resolver = MtprotoUsernameResolver::connect(&tools, bot_token).await?;
        Ok(Self {
            bot,
            warnings,
            groups,
            moderation,
            members,
            resolver,
        })
    }

    async fn resolve_username_via_mtproto(&self, username: &str) -> Result<Option<i64>, String> {
        let Some(resolver) = self.resolver.as_ref() else {
            return Ok(None);
        };
        resolver.resolve(username).await
    }

    async fn require_admin(&self, chat_id: ChatId, user_id: UserId) -> Result<(), String> {
        let member = self
            .bot
            .get_chat_member(chat_id, user_id)
            .await
            .map_err(|error| format!("无法校验管理员权限: {error}"))?;
        if member.kind.is_administrator() || member.kind.is_owner() {
            Ok(())
        } else {
            Err("已拒绝：只有当前群管理员才能调用 AI 群管工具".to_string())
        }
    }

    async fn checked_target(&self, chat_id: ChatId, target_user_id: i64) -> Result<UserId, String> {
        let raw_id =
            u64::try_from(target_user_id).map_err(|_| "target_user_id 必须为正整数".to_string())?;
        let target = UserId(raw_id);
        let member = self
            .bot
            .get_chat_member(chat_id, target)
            .await
            .map_err(|error| format!("无法校验目标成员: {error}"))?;
        if member.kind.is_administrator() || member.kind.is_owner() {
            return Err("已拒绝：AI 群管不能处罚管理员或群主".to_string());
        }
        Ok(target)
    }
}

#[async_trait]
impl ModerationRuntime for TelegramModerationRuntime {
    async fn resolve_member(
        &self,
        chat_id: i64,
        operator_user_id: i64,
        operator_is_anonymous_admin: bool,
        username: &str,
    ) -> Result<String, String> {
        if chat_id >= 0 {
            return Err("群成员解析只能在群组中使用".to_string());
        }
        let enabled = self
            .groups
            .get(chat_id)
            .await
            .map_err(|error| format!("无法读取本群 AI 群管策略: {error}"))?
            .ai_mod_tools_enabled;
        if !enabled {
            return Err("本群未开启 AI 群管工具；请管理员在 /config 中显式开启".to_string());
        }
        let chat = ChatId(chat_id);
        if !operator_is_anonymous_admin {
            let operator = u64::try_from(operator_user_id)
                .map(UserId)
                .map_err(|_| "无法识别工具调用者".to_string())?;
            self.require_admin(chat, operator).await?;
        }

        let normalized = username.trim().trim_start_matches('@');
        if normalized.is_empty() {
            return Err("username 不能为空".to_string());
        }
        let mut candidate_ids = self
            .members
            .find_members_by_username(chat_id, normalized)
            .await
            .map_err(|error| format!("查询本群成员目录失败: {error}"))?
            .into_iter()
            .filter_map(|member| u64::try_from(member.user_id).ok())
            .collect::<Vec<_>>();
        let admins = self
            .bot
            .get_chat_administrators(chat)
            .await
            .map_err(|error| format!("查询群管理员失败: {error}"))?;
        candidate_ids.extend(admins.iter().filter_map(|member| {
            member
                .user
                .username
                .as_deref()
                .filter(|name| name.eq_ignore_ascii_case(normalized))
                .map(|_| member.user.id.0)
        }));
        match self.resolve_username_via_mtproto(normalized).await {
            Ok(Some(user_id)) => candidate_ids.push(
                u64::try_from(user_id).map_err(|_| "MTProto 返回了无效 user_id".to_string())?,
            ),
            Ok(None) => {}
            Err(error) => {
                warn!(?error, username = normalized, "MTProto 用户名解析回退失败");
            }
        }
        candidate_ids.sort_unstable();
        candidate_ids.dedup();

        let mut verified = Vec::new();
        for candidate_id in candidate_ids {
            let member = self
                .bot
                .get_chat_member(chat, UserId(candidate_id))
                .await
                .map_err(|error| format!("校验候选成员失败: {error}"))?;
            let matches = member
                .user
                .username
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case(normalized));
            if matches {
                verified.push(member);
            }
        }
        match verified.as_slice() {
            [] => Err(format!(
                "本群成员目录中找不到 @{normalized}；请回复该用户的消息后再执行群管"
            )),
            [member] => Ok(format!(
                "user_id={} username=@{} is_admin={}",
                member.user.id.0,
                member.user.username.as_deref().unwrap_or(normalized),
                member.kind.is_administrator() || member.kind.is_owner()
            )),
            _ => Err(format!(
                "@{normalized} 对应多个历史用户，无法安全确定目标；请回复目标消息"
            )),
        }
    }

    async fn execute(
        &self,
        chat_id: i64,
        operator_user_id: i64,
        operator_is_anonymous_admin: bool,
        arguments: &str,
    ) -> Result<String, String> {
        if chat_id >= 0 {
            return Err("AI 群管只能在群组中使用".to_string());
        }
        let policy_enabled = self
            .groups
            .get(chat_id)
            .await
            .map_err(|error| format!("无法读取本群 AI 群管策略: {error}"))?
            .ai_mod_tools_enabled;
        if !policy_enabled {
            return Err("本群未开启 AI 群管工具；请管理员在 /config 中显式开启".to_string());
        }
        let chat = ChatId(chat_id);
        if !operator_is_anonymous_admin {
            let operator = u64::try_from(operator_user_id)
                .map(UserId)
                .map_err(|_| "无法识别工具调用者".to_string())?;
            self.require_admin(chat, operator).await?;
        }

        let request = AgentModRequest::parse(arguments)?;
        let reason = request.reason.trim();
        let suffix = if reason.is_empty() {
            String::new()
        } else {
            format!("，原因：{reason}")
        };

        if request.action == AgentModAction::Delete {
            let message_id = request
                .message_id
                .ok_or_else(|| "delete 必须提供 message_id".to_string())?;
            self.bot
                .delete_message(chat, MessageId(message_id))
                .await
                .map_err(|error| format!("删除消息失败: {error}"))?;
            return Ok(format!("已删除消息 {message_id}{suffix}"));
        }

        let target_id = request
            .target_user_id
            .ok_or_else(|| "缺少 target_user_id".to_string())?;
        let target = self.checked_target(chat, target_id).await?;
        match request.action {
            AgentModAction::Warn => {
                let count = self
                    .warnings
                    .increment_warning(chat_id, target_id)
                    .await
                    .map_err(|error| format!("记录警告失败: {error}"))?;
                if let Err(error) = self
                    .moderation
                    .record_violation(chat_id, target_id, "", reason, "manual", "agent:warn")
                    .await
                {
                    warn!(?error, chat_id, target_id, "AI 警告记录保存失败");
                }
                Ok(format!("已警告用户 {target_id}，累计 {count} 次{suffix}"))
            }
            AgentModAction::Mute => {
                let seconds = request.duration_sec.unwrap_or(600);
                let until = chrono::Utc::now()
                    + chrono::Duration::seconds(seconds.try_into().unwrap_or(i64::MAX));
                self.bot
                    .restrict_chat_member(chat, target, ChatPermissions::empty())
                    .until_date(until)
                    .await
                    .map_err(|error| format!("禁言失败: {error}"))?;
                Ok(format!("已禁言用户 {target_id} {seconds} 秒{suffix}"))
            }
            AgentModAction::Unmute => {
                let permissions = self
                    .bot
                    .get_chat(chat)
                    .await
                    .map_err(|error| format!("读取本群默认权限失败: {error}"))?
                    .permissions()
                    .unwrap_or(
                        ChatPermissions::SEND_MESSAGES
                            | ChatPermissions::SEND_MEDIA_MESSAGES
                            | ChatPermissions::SEND_OTHER_MESSAGES
                            | ChatPermissions::SEND_POLLS
                            | ChatPermissions::ADD_WEB_PAGE_PREVIEWS,
                    );
                self.bot
                    .restrict_chat_member(chat, target, permissions)
                    .await
                    .map_err(|error| format!("解除禁言失败: {error}"))?;
                Ok(format!("已解除用户 {target_id} 的禁言{suffix}"))
            }
            AgentModAction::Kick => {
                self.bot
                    .ban_chat_member(chat, target)
                    .await
                    .map_err(|error| format!("踢出失败: {error}"))?;
                self.bot
                    .unban_chat_member(chat, target)
                    .only_if_banned(true)
                    .await
                    .map_err(|error| format!("解除临时封禁失败: {error}"))?;
                Ok(format!("已踢出用户 {target_id}{suffix}"))
            }
            AgentModAction::Ban => {
                self.bot
                    .ban_chat_member(chat, target)
                    .await
                    .map_err(|error| format!("封禁失败: {error}"))?;
                if let Err(error) = self
                    .moderation
                    .record_ban(chat_id, target_id, "", reason, operator_user_id, "agent")
                    .await
                {
                    warn!(?error, chat_id, target_id, "AI 封禁记录保存失败");
                }
                Ok(format!("已封禁用户 {target_id}{suffix}"))
            }
            AgentModAction::Delete => Err("内部群管动作错误".to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn resolver_runtime() -> TelegramModerationRuntime {
        let pool = sqlx::SqlitePool::connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite");
        TelegramModerationRuntime::new(
            Bot::new("123456:TEST_TOKEN"),
            SpamWarningsRepo::new(pool.clone()),
            GroupSettingsRepo::new(pool.clone()),
            ModerationRecordsRepo::new(pool.clone()),
            MessageCacheStore::new(pool),
            AgentToolsConfig::default(),
            "123456:TEST_TOKEN",
        )
        .await
        .expect("disabled resolver runtime")
    }

    #[test]
    fn validates_required_ids_and_duration() {
        assert!(AgentModRequest::parse(r#"{"action":"delete"}"#).is_err());
        assert!(AgentModRequest::parse(r#"{"action":"warn"}"#).is_err());
        assert!(AgentModRequest::parse(
            r#"{"action":"mute","target_user_id":42,"duration_sec":29}"#
        )
        .is_err());
        assert!(AgentModRequest::parse(
            r#"{"action":"mute","target_user_id":42,"duration_sec":600}"#
        )
        .is_ok());
        assert!(AgentModRequest::parse(r#"{"action":"unmute","target_user_id":42}"#).is_ok());
    }

    #[tokio::test]
    async fn disabled_mtproto_resolver_returns_no_candidate() {
        let runtime = resolver_runtime().await;

        assert_eq!(
            runtime
                .resolve_username_via_mtproto("missing")
                .await
                .expect("resolver"),
            None
        );
    }
}
