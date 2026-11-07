//! Agent 工具注册与执行（对标 gemini `services/agent_tools.py` 的最小可用子集）。
//!
//! 工具实现保持纯粹/可测：`webfetch` 用 reqwest 拉取并截断网页文本（wiremock 可测）；
//! 群历史与 Telegram 群管通过 trait 注入，避免 agent crate 依赖具体存储和 Bot API。

use crate::tool_loop::{ToolExecutor, ToolSpec};
use async_trait::async_trait;
use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, NaiveDateTime, Utc, Weekday};
use futures_util::StreamExt;
use rmiobot_config::AgentToolsConfig;
use serde_json::Value;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracing::{info, warn};

const FETCH_MAX_CHARS: usize = 2000;
const FETCH_MAX_BYTES: usize = 1_048_576;

#[derive(Clone, Default)]
pub struct ToolExecutionContext {
    pub chat_id: i64,
    pub operator_user_id: i64,
    pub operator_is_anonymous_admin: bool,
    pub reply_to_message_id: Option<i32>,
    pub reply_to_user_id: Option<i64>,
    pub history: Option<Arc<dyn crate::HistoryProvider>>,
    pub moderation: Option<Arc<dyn ModerationRuntime>>,
    pub stickers: Option<Arc<dyn StickerRuntime>>,
    pub config: AgentToolsConfig,
}

#[async_trait]
pub trait StickerRuntime: Send + Sync {
    async fn is_available(&self, _chat_id: i64) -> bool {
        true
    }

    async fn send(&self, chat_id: i64, query: &str) -> Result<String, String>;
}

#[async_trait]
pub trait ModerationRuntime: Send + Sync {
    async fn resolve_member(
        &self,
        _chat_id: i64,
        _operator_user_id: i64,
        _operator_is_anonymous_admin: bool,
        _username: &str,
    ) -> Result<String, String> {
        Err("群成员解析 runtime 未接入".to_string())
    }

    async fn execute(
        &self,
        chat_id: i64,
        operator_user_id: i64,
        operator_is_anonymous_admin: bool,
        arguments: &str,
    ) -> Result<String, String>;
}

/// 根据配置构建启用的工具规格列表。
pub fn build_tool_specs(cfg: &AgentToolsConfig) -> Vec<ToolSpec> {
    build_tool_specs_with_runtime(cfg, false, false)
}

pub fn build_tool_specs_with_runtime(
    cfg: &AgentToolsConfig,
    moderation_enabled: bool,
    sticker_enabled: bool,
) -> Vec<ToolSpec> {
    let mut specs = vec![
        ToolSpec::new("ping", "健康检查，返回 pong"),
        ToolSpec::new(
            "current_time",
            "获取服务器当前本地时间、日期、时区和 UTC 时间。凡涉及今天、现在、日期、时间、星期或相对日期的问题，必须先调用此工具。",
        ),
    ];

    if cfg.webfetch_enabled {
        specs.push(ToolSpec::with_parameters(
            "webfetch",
            "抓取给定 URL 的网页正文（截断），用于查证链接内容。",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "要抓取的完整 http(s) URL" }
                },
                "required": ["url"]
            }),
        ));
    }

    if cfg.websearch_enabled {
        specs.push(ToolSpec::with_parameters(
            "newssearch",
            "搜索近期新闻、资讯、热点和头条。用户询问最新新闻、最近事件或其他时效性新闻时优先调用此工具，不要用普通 websearch 代替；只传用户关注的主题，不要自行添加日期，运行时会注入东八区当天日期。",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "新闻主题；泛新闻请求可传用户原始问题" }
                },
                "required": ["query"]
            }),
        ));
        specs.push(ToolSpec::with_parameters(
            "websearch",
            "搜索一般网页信息，返回候选结果摘要。新闻和热点请使用 newssearch。",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "搜索关键词" }
                },
                "required": ["query"]
            }),
        ));
    }

    if cfg.weather_enabled {
        specs.push(ToolSpec::with_parameters(
            "weather",
            "查询指定地点的当前天气和未来 7 天结构化预报。天气、气温、降雨、风力等问题必须使用此工具，禁止改用 websearch 或 newssearch。location 只填写地点，不要包含日期或‘天气’二字。每轮最多调用一次。",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "location": { "type": "string", "description": "包含城市的地点名称，例如：北京、北京西城区、广州市天河区、Tokyo" }
                },
                "required": ["location"]
            }),
        ));
    }

    if cfg.group_history_enabled {
        specs.push(ToolSpec::with_parameters(
            "search_group_history",
            "检索本群已索引的历史消息；可按成员、时间范围筛选和分页。chat_id 由系统固定。",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "检索内容；按成员列出发言时可省略" },
                    "user_id": { "type": "integer", "description": "精确筛选 Telegram user_id，优先于 username" },
                    "username": { "type": "string", "description": "精确筛选当前已记录的用户名，可带 @" },
                    "since": { "type": "string", "description": "起始时间（含），YYYY-MM-DD 或 RFC3339" },
                    "until": { "type": "string", "description": "结束时间（含），YYYY-MM-DD 或 RFC3339" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 20, "default": 5 },
                    "offset": { "type": "integer", "minimum": 0, "maximum": 1000, "default": 0 }
                }
            }),
        ));
    }

    if moderation_enabled {
        specs.push(ToolSpec::with_parameters(
            "resolve_group_member",
            "把本群 Bot 已见过的精确 @username 解析为真实 user_id，并向 Telegram 二次确认成员身份。按用户名群管前必须先调用；找不到时要求用户回复目标消息，禁止用搜索正文猜 ID。",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "username": { "type": "string", "description": "目标的精确 Telegram @username" }
                },
                "required": ["username"]
            }),
        ));
        specs.push(ToolSpec::with_parameters(
            "telegram_moderate",
            "执行群管动作。必须提供明确的 target_user_id；delete 必须提供 message_id。",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["delete", "warn", "mute", "unmute", "kick", "ban"] },
                    "target_user_id": { "type": "integer" },
                    "message_id": { "type": "integer" },
                    "duration_sec": { "type": "integer", "minimum": 30, "maximum": 2592000 },
                    "reason": { "type": "string" }
                },
                "required": ["action"]
            }),
        ));
    }

    if sticker_enabled {
        specs.push(ToolSpec::with_parameters(
            "send_sticker",
            "从当前聊天已经见过的表情包中选择并发送。适合用表情自然回应时调用；不要连续发送。query 填情绪、含义或 emoji。",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "例如：开心、无语、赞、😂" }
                },
                "required": ["query"]
            }),
        ));
    }

    specs
}

/// 从 `arguments`（JSON 字符串）解析出 url。
fn parse_url_arg(args: &str) -> Result<String, String> {
    let v: Value = serde_json::from_str(args).map_err(|e| format!("参数解析失败: {e}"))?;
    v.get("url")
        .and_then(Value::as_str)
        .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
        .map(str::to_string)
        .ok_or_else(|| "缺少合法的 url 参数".to_string())
}

fn parse_string_arg(args: &str, key: &str) -> Result<String, String> {
    let value: Value =
        serde_json::from_str(args).map_err(|error| format!("参数解析失败: {error}"))?;
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| format!("缺少 {key} 参数"))
}

fn parse_history_search_query(args: &str) -> Result<crate::HistorySearchQuery, String> {
    let value: Value =
        serde_json::from_str(args).map_err(|error| format!("参数解析失败: {error}"))?;
    let string = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let query = string("query").unwrap_or_default();
    let user_id = value.get("user_id").and_then(Value::as_i64);
    let username = string("username").map(|name| name.trim_start_matches('@').to_string());
    if query.is_empty() && user_id.is_none() && username.is_none() {
        return Err("query、user_id、username 至少提供一个".to_string());
    }
    let since = string("since")
        .map(|time| normalize_history_time(&time, false))
        .transpose()?;
    let until = string("until")
        .map(|time| normalize_history_time(&time, true))
        .transpose()?;
    if since
        .as_ref()
        .zip(until.as_ref())
        .is_some_and(|(since, until)| since > until)
    {
        return Err("since 不能晚于 until".to_string());
    }
    Ok(crate::HistorySearchQuery {
        query,
        user_id,
        username,
        since,
        until,
        limit: value
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(5)
            .clamp(1, 20) as u32,
        offset: value
            .get("offset")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .min(1000) as u32,
    })
}

fn normalize_history_time(value: &str, end_of_day: bool) -> Result<String, String> {
    if let Ok(date) = NaiveDate::parse_from_str(value, "%Y-%m-%d") {
        let time = if end_of_day { "23:59:59" } else { "00:00:00" };
        return Ok(format!("{date} {time}"));
    }
    if let Ok(date_time) = DateTime::parse_from_rfc3339(value) {
        return Ok(date_time
            .with_timezone(&Utc)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string());
    }
    if let Ok(date_time) = NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S") {
        return Ok(date_time.format("%Y-%m-%d %H:%M:%S").to_string());
    }
    Err(format!("时间格式无效：{value}"))
}

async fn execute_websearch(
    http: &reqwest::Client,
    config: &AgentToolsConfig,
    args: &str,
) -> Result<String, String> {
    let query = parse_string_arg(args, "query")?;
    if config.websearch_url.trim().is_empty()
        || (!config.websearch_url.starts_with("http://127.0.0.1:")
            && !config.websearch_url.starts_with("http://localhost:")
            && config.websearch_api_key.trim().is_empty())
    {
        return Err("websearch 后端未配置".to_string());
    }
    let count = config.websearch_max_results.clamp(1, 10).to_string();
    let mut request = http
        .get(config.websearch_url.trim())
        .query(&[("q", query.as_str()), ("count", count.as_str())])
        .timeout(Duration::from_secs(10));
    if !config.websearch_api_key.trim().is_empty() {
        request = request.header("X-Subscription-Token", config.websearch_api_key.trim());
        request = request.bearer_auth(config.websearch_api_key.trim());
    }
    let response = request
        .send()
        .await
        .map_err(|error| format!("搜索请求失败: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("搜索返回 HTTP {}", response.status().as_u16()));
    }
    let payload: Value = response
        .json()
        .await
        .map_err(|error| format!("搜索响应解析失败: {error}"))?;
    let upstream_status = payload
        .pointer("/meta/upstream_status")
        .and_then(Value::as_str)
        .unwrap_or("ok");
    if upstream_status == "error" {
        return Err("搜索后端当前不可用".to_string());
    }
    let results = payload
        .pointer("/web/results")
        .and_then(Value::as_array)
        .or_else(|| payload.get("results").and_then(Value::as_array))
        .ok_or_else(|| "搜索响应缺少 web.results/results".to_string())?;
    let lines: Vec<String> = results
        .iter()
        .filter_map(|item| {
            let title = item.get("title")?.as_str()?.trim();
            let url = item.get("url")?.as_str()?.trim();
            let description = item
                .get("description")
                .or_else(|| item.get("snippet"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let searchable = format!("{title} {url} {description}");
            is_search_result_relevant(&query, &searchable)
                .then(|| format!("- {title}\n  {url}\n  {description}"))
        })
        .take(config.websearch_max_results.clamp(1, 10) as usize)
        .collect();
    if lines.is_empty() {
        Ok(format!(
            "未找到与“{query}”相关的可靠网页结果。请勿依据其他主题的结果作答。"
        ))
    } else {
        let warning = if upstream_status == "degraded" {
            "搜索后端处于降级状态，以下仅保留与查询关键词相关的候选结果：\n"
        } else {
            ""
        };
        Ok(format!("{warning}{}", lines.join("\n")))
    }
}

fn search_query_terms(query: &str) -> Vec<String> {
    const STOP_WORDS: &[&str] = &[
        "a", "an", "and", "for", "in", "is", "of", "the", "to", "what", "最新", "今天", "明天",
        "后天", "一下", "什么", "如何", "怎么", "搜索", "查询", "请问", "天气", "预报",
    ];
    let mut terms = Vec::new();
    let lower = query.to_lowercase();
    for token in lower.split(|character: char| !character.is_ascii_alphanumeric()) {
        if token.len() >= 2
            && !STOP_WORDS.contains(&token)
            && !terms.iter().any(|term| term == token)
        {
            terms.push(token.to_string());
        }
    }
    let mut cjk_chunk = String::new();
    let mut push_cjk = |chunk: &mut String| {
        let cleaned = STOP_WORDS
            .iter()
            .fold(chunk.clone(), |value, stop| value.replace(stop, ""));
        let chars: Vec<char> = cleaned.chars().collect();
        if (2..=4).contains(&chars.len()) {
            terms.push(cleaned);
        } else {
            for pair in chars.windows(2) {
                let term: String = pair.iter().collect();
                if !terms.contains(&term) {
                    terms.push(term);
                }
            }
        }
        chunk.clear();
    };
    for character in query.chars() {
        if ('\u{3400}'..='\u{9fff}').contains(&character) {
            cjk_chunk.push(character);
        } else if !cjk_chunk.is_empty() {
            push_cjk(&mut cjk_chunk);
        }
    }
    if !cjk_chunk.is_empty() {
        push_cjk(&mut cjk_chunk);
    }
    terms
}

fn is_search_result_relevant(query: &str, result: &str) -> bool {
    let terms = search_query_terms(query);
    if terms.is_empty() {
        return false;
    }
    let result = result.to_lowercase();
    terms.iter().any(|term| result.contains(term))
}

async fn execute_weather(
    http: &reqwest::Client,
    config: &AgentToolsConfig,
    args: &str,
) -> Result<String, String> {
    if !config.weather_enabled {
        return Err("本群未开启天气查询工具".to_string());
    }
    let requested = parse_string_arg(args, "location")?;
    let (place, used_query) = geocode_weather_location(http, config, &requested).await?;
    let latitude = place
        .get("latitude")
        .and_then(Value::as_f64)
        .ok_or_else(|| "地点解析结果缺少纬度".to_string())?;
    let longitude = place
        .get("longitude")
        .and_then(Value::as_f64)
        .ok_or_else(|| "地点解析结果缺少经度".to_string())?;
    let timezone = place
        .get("timezone")
        .and_then(Value::as_str)
        .unwrap_or("auto");
    let response = http
        .get(config.weather_forecast_url.trim())
        .query(&[
            ("latitude", latitude.to_string()),
            ("longitude", longitude.to_string()),
            ("timezone", timezone.to_string()),
            ("forecast_days", "7".to_string()),
            ("current", "temperature_2m,apparent_temperature,relative_humidity_2m,precipitation,weather_code,wind_speed_10m".to_string()),
            ("daily", "weather_code,temperature_2m_max,temperature_2m_min,precipitation_probability_max,wind_speed_10m_max".to_string()),
        ])
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|error| format!("天气预报请求失败: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("天气预报返回 HTTP {}", response.status().as_u16()));
    }
    let payload: Value = response
        .json()
        .await
        .map_err(|error| format!("天气预报解析失败: {error}"))?;
    format_weather_output(&requested, &used_query, &place, &payload)
}

async fn geocode_weather_location(
    http: &reqwest::Client,
    config: &AgentToolsConfig,
    requested: &str,
) -> Result<(Value, String), String> {
    let mut candidates = vec![requested.to_string()];
    for municipality in ["北京", "上海", "天津", "重庆"] {
        if requested.starts_with(municipality) && requested != municipality {
            candidates.push(municipality.to_string());
        }
    }
    if let Some(city_end) = requested.chars().position(|character| character == '市') {
        let city: String = requested.chars().take(city_end + 1).collect();
        if city.chars().count() >= 2 && !candidates.contains(&city) {
            candidates.push(city);
        }
    }
    for candidate in candidates {
        let response = http
            .get(config.weather_geocoding_url.trim())
            .query(&[
                ("name", candidate.as_str()),
                ("count", "5"),
                ("language", "zh"),
                ("format", "json"),
            ])
            .timeout(Duration::from_secs(8))
            .send()
            .await
            .map_err(|error| format!("地点解析请求失败: {error}"))?;
        if !response.status().is_success() {
            continue;
        }
        let payload: Value = response
            .json()
            .await
            .map_err(|error| format!("地点解析响应无效: {error}"))?;
        if let Some(place) = payload
            .get("results")
            .and_then(Value::as_array)
            .and_then(|results| results.first())
        {
            return Ok((place.clone(), candidate));
        }
    }
    Err(format!("无法解析地点“{requested}”，请提供城市名称"))
}

fn format_weather_output(
    requested: &str,
    used_query: &str,
    place: &Value,
    payload: &Value,
) -> Result<String, String> {
    let place_name = ["country", "admin1", "admin2", "name"]
        .iter()
        .filter_map(|key| place.get(key).and_then(Value::as_str))
        .filter(|value| !value.is_empty())
        .fold(Vec::<&str>::new(), |mut values, value| {
            if !values.contains(&value) {
                values.push(value);
            }
            values
        })
        .join(" · ");
    let current = payload.get("current").and_then(Value::as_object);
    let current_line = current.map(|current| {
        format!(
            "当前：{}，气温 {}°C，体感 {}°C，湿度 {}%，降水 {} mm，风速 {} km/h。",
            weather_code_text(current.get("weather_code").and_then(Value::as_i64)),
            json_number(current.get("temperature_2m")),
            json_number(current.get("apparent_temperature")),
            json_number(current.get("relative_humidity_2m")),
            json_number(current.get("precipitation")),
            json_number(current.get("wind_speed_10m")),
        )
    });
    let daily = payload
        .get("daily")
        .and_then(Value::as_object)
        .ok_or_else(|| "天气响应缺少 daily 数据".to_string())?;
    let dates = daily
        .get("time")
        .and_then(Value::as_array)
        .ok_or_else(|| "天气响应缺少日期".to_string())?;
    let mut lines = Vec::new();
    for (index, date) in dates.iter().take(7).enumerate() {
        let date = date.as_str().unwrap_or("未知日期");
        let code = daily_array_value(daily, "weather_code", index).and_then(Value::as_i64);
        lines.push(format!(
            "- {date}：{}，{}～{}°C，最大降水概率 {}%，最大风速 {} km/h",
            weather_code_text(code),
            json_number(daily_array_value(daily, "temperature_2m_min", index)),
            json_number(daily_array_value(daily, "temperature_2m_max", index)),
            json_number(daily_array_value(
                daily,
                "precipitation_probability_max",
                index
            )),
            json_number(daily_array_value(daily, "wind_speed_10m_max", index)),
        ));
    }
    if lines.is_empty() {
        return Err("天气响应没有可用预报".to_string());
    }
    let fallback = (requested != used_query)
        .then(|| format!("注意：区县“{requested}”未精确命中，已按上级地点“{used_query}”查询。\n"));
    Ok(format!(
        "天气数据（Open-Meteo）\n查询地点：{requested}\n解析地点：{place_name}\n{}{}\n未来 7 天：\n{}",
        fallback.unwrap_or_default(),
        current_line.unwrap_or_else(|| "当前实况暂缺。".to_string()),
        lines.join("\n")
    ))
}

fn daily_array_value<'a>(
    daily: &'a serde_json::Map<String, Value>,
    key: &str,
    index: usize,
) -> Option<&'a Value> {
    daily
        .get(key)
        .and_then(Value::as_array)
        .and_then(|values| values.get(index))
}

fn json_number(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_f64)
        .map(|number| format!("{number:.1}"))
        .unwrap_or_else(|| "未知".to_string())
}

fn weather_code_text(code: Option<i64>) -> &'static str {
    match code {
        Some(0) => "晴",
        Some(1) => "大致晴朗",
        Some(2) => "局部多云",
        Some(3) => "阴",
        Some(45 | 48) => "雾",
        Some(51 | 53 | 55) => "毛毛雨",
        Some(56 | 57) => "冻毛毛雨",
        Some(61) => "小雨",
        Some(63) => "中雨",
        Some(65) => "大雨",
        Some(66 | 67) => "冻雨",
        Some(71) => "小雪",
        Some(73) => "中雪",
        Some(75 | 77) => "大雪",
        Some(80..=82) => "阵雨",
        Some(85 | 86) => "阵雪",
        Some(95) => "雷雨",
        Some(96 | 99) => "雷雨伴冰雹",
        _ => "天气状况未知",
    }
}

pub(crate) async fn execute_newssearch(
    http: &reqwest::Client,
    config: &AgentToolsConfig,
    user_query: &str,
) -> Result<String, String> {
    if !config.websearch_enabled {
        return Err("本群未开启联网新闻搜索".to_string());
    }
    let query = normalize_news_query(user_query);
    let limit = config.websearch_max_results.clamp(1, 10) as usize;
    let search_url = config.websearch_url.trim().trim_end_matches('/');
    let local_configured = !search_url.is_empty()
        && (search_url.starts_with("http://127.0.0.1:")
            || search_url.starts_with("http://localhost:")
            || !config.websearch_api_key.trim().is_empty());
    if !local_configured && !config.firecrawl_enabled {
        return Err("新闻搜索后端未配置".to_string());
    }

    if local_configured {
        let news_url = agentsearch_endpoint(search_url, "news");
        match search_agentsearch(
            http,
            &news_url,
            &config.websearch_api_key,
            &query,
            limit,
            Duration::from_secs(12),
        )
        .await
        {
            Ok(results) if !results.is_empty() => {
                info!(
                    provider = "agentsearch_news",
                    result_count = results.len(),
                    "新闻搜索成功"
                );
                return Ok(format_news_results(
                    &query,
                    "AgentSearch News",
                    &results,
                    limit,
                ));
            }
            Ok(_) => warn!(
                provider = "agentsearch_news",
                "新闻专用搜索为空，进入下一层回退"
            ),
            Err(error) => warn!(
                provider = "agentsearch_news",
                %error,
                "新闻专用搜索失败，进入下一层回退"
            ),
        }
    }

    if config.firecrawl_enabled {
        match search_firecrawl(http, config, &query, limit).await {
            Ok(results) if !results.is_empty() => {
                info!(
                    provider = "firecrawl",
                    result_count = results.len(),
                    "Firecrawl 新闻搜索成功"
                );
                return Ok(format_news_results(&query, "Firecrawl", &results, limit));
            }
            Ok(_) => warn!(
                provider = "firecrawl",
                "Firecrawl 搜索为空，回退本地通用搜索"
            ),
            Err(error) => warn!(
                provider = "firecrawl",
                %error,
                "Firecrawl 搜索失败，回退本地通用搜索"
            ),
        }
    }

    if local_configured {
        let general_url = agentsearch_endpoint(search_url, "search");
        match search_agentsearch(
            http,
            &general_url,
            &config.websearch_api_key,
            &query,
            limit,
            Duration::from_secs(10),
        )
        .await
        {
            Ok(results) if !results.is_empty() => {
                info!(
                    provider = "agentsearch_web",
                    result_count = results.len(),
                    "本地通用搜索新闻回退成功"
                );
                return Ok(format_news_results(
                    &query,
                    "AgentSearch Web",
                    &results,
                    limit,
                ));
            }
            Ok(_) => warn!(provider = "agentsearch_web", "本地通用搜索也未找到新闻"),
            Err(error) => warn!(
                provider = "agentsearch_web",
                %error,
                "本地通用搜索新闻回退失败"
            ),
        }
    }

    Ok(format!("没有检索到“{query}”的近期新闻。"))
}

fn agentsearch_endpoint(search_url: &str, endpoint: &str) -> String {
    for suffix in ["/search", "/news"] {
        if let Some(prefix) = search_url.strip_suffix(suffix) {
            return format!("{prefix}/{endpoint}");
        }
    }
    format!("{search_url}/{endpoint}")
}

async fn search_agentsearch(
    http: &reqwest::Client,
    url: &str,
    api_key: &str,
    query: &str,
    limit: usize,
    timeout: Duration,
) -> Result<Vec<Value>, String> {
    let count = limit.to_string();
    let mut request = http
        .get(url)
        .query(&[("q", query), ("count", count.as_str())])
        .timeout(timeout);
    if !api_key.trim().is_empty() {
        request = request.header("X-Subscription-Token", api_key.trim());
        request = request.bearer_auth(api_key.trim());
    }
    let response = request
        .send()
        .await
        .map_err(|error| format!("AgentSearch 请求失败: {error}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "AgentSearch 返回 HTTP {}",
            response.status().as_u16()
        ));
    }
    let payload: Value = response
        .json()
        .await
        .map_err(|error| format!("AgentSearch 响应解析失败: {error}"))?;
    payload
        .get("results")
        .and_then(Value::as_array)
        .or_else(|| payload.pointer("/web/results").and_then(Value::as_array))
        .cloned()
        .ok_or_else(|| "AgentSearch 响应缺少 results".to_string())
}

async fn search_firecrawl(
    http: &reqwest::Client,
    config: &AgentToolsConfig,
    query: &str,
    limit: usize,
) -> Result<Vec<Value>, String> {
    let url = config.firecrawl_url.trim();
    if url.is_empty() {
        return Err("Firecrawl URL 未配置".to_string());
    }
    let mut request = http
        .post(url)
        .json(&serde_json::json!({
            "query": query,
            "limit": limit,
            "sources": ["web"],
            "tbs": "qdr:d"
        }))
        .timeout(Duration::from_secs(15));
    if !config.firecrawl_api_key.trim().is_empty() {
        request = request.bearer_auth(config.firecrawl_api_key.trim());
    }
    let response = request
        .send()
        .await
        .map_err(|error| format!("Firecrawl 请求失败: {error}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "Firecrawl 返回 HTTP {}",
            response.status().as_u16()
        ));
    }
    let payload: Value = response
        .json()
        .await
        .map_err(|error| format!("Firecrawl 响应解析失败: {error}"))?;
    if payload.get("success").and_then(Value::as_bool) == Some(false) {
        return Err("Firecrawl 返回 success=false".to_string());
    }
    payload
        .pointer("/data/news")
        .and_then(Value::as_array)
        .or_else(|| payload.pointer("/data/web").and_then(Value::as_array))
        .cloned()
        .ok_or_else(|| "Firecrawl 响应缺少 data.news/data.web".to_string())
}

fn format_news_results(query: &str, provider: &str, results: &[Value], limit: usize) -> String {
    let entries: Vec<String> = results
        .iter()
        .take(limit)
        .enumerate()
        .filter_map(|(index, item)| {
            let title = item.get("title")?.as_str()?.trim();
            let url = item.get("url")?.as_str()?.trim();
            let snippet = item
                .get("snippet")
                .or_else(|| item.get("description"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let source = item
                .get("source")
                .or_else(|| item.pointer("/metadata/source"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let published = item
                .get("published")
                .or_else(|| item.get("publishedDate"))
                .or_else(|| item.pointer("/metadata/publishedTime"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let inferred_source = if source.is_empty() {
                reqwest::Url::parse(url)
                    .ok()
                    .and_then(|parsed| parsed.host_str().map(str::to_string))
                    .unwrap_or_default()
            } else {
                source.to_string()
            };
            let metadata = match (inferred_source.is_empty(), published.is_empty()) {
                (false, false) => format!("\n来源：{inferred_source}｜时间：{published}"),
                (false, true) => format!("\n来源：{inferred_source}"),
                (true, false) => format!("\n时间：{published}"),
                (true, true) => String::new(),
            };
            let summary = if snippet.is_empty() {
                String::new()
            } else {
                format!("\n摘要：{}", truncate_fetch_body(snippet, 220))
            };
            Some(format!(
                "{}. {}{}{}\n链接：{}",
                index + 1,
                title,
                metadata,
                summary,
                url
            ))
        })
        .collect();
    format!(
        "最新新闻检索结果（渠道：{provider}；关键词：{query}）：\n\n{}",
        entries.join("\n\n")
    )
}

fn normalize_news_query(user_query: &str) -> String {
    let mut meaningful = user_query.trim().to_string();
    for generic in [
        "最新", "最近", "新闻", "消息", "资讯", "热点", "热搜", "头条", "的", "有", "什么", "给我",
        "看看", "一下", "？", "?", "。", "！", "!",
    ] {
        meaningful = meaningful.replace(generic, "");
    }
    let has_topic = meaningful.chars().any(|character| {
        !character.is_ascii_digit()
            && !matches!(
                character,
                '年' | '月' | '日' | '号' | '-' | '/' | '.' | ' ' | '\t' | ':'
            )
    });
    let timezone = FixedOffset::east_opt(8 * 3600).expect("valid UTC+8 offset");
    let today = Utc::now().with_timezone(&timezone).format("%Y年%-m月%-d日");
    if !has_topic {
        format!("{today} 中国 国际 科技 财经 今日要闻")
    } else {
        format!("{today} {} 最新新闻", meaningful.trim())
    }
}

fn is_forbidden_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_broadcast()
                || ip.is_documentation()
                || ip.is_multicast()
                || ip.is_unspecified()
        }
        IpAddr::V6(ip) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_multicast()
                || (ip.segments()[0] & 0xfe00) == 0xfc00
                || (ip.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

struct ResolvedTarget {
    host: String,
    addresses: Vec<SocketAddr>,
}

async fn validate_public_url(url: &str) -> Result<ResolvedTarget, String> {
    let parsed = reqwest::Url::parse(url).map_err(|e| format!("URL 解析失败: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("仅允许 http(s) URL".to_string());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "URL 缺少主机名".to_string())?;
    if host.eq_ignore_ascii_case("localhost") || host.ends_with(".localhost") {
        return Err("禁止访问本机或内网地址".to_string());
    }
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| "URL 端口无效".to_string())?;
    if let Ok(ip) = host.parse::<IpAddr>() {
        return if is_forbidden_ip(ip) {
            Err("禁止访问本机或内网地址".to_string())
        } else {
            Ok(ResolvedTarget {
                host: host.to_string(),
                addresses: vec![SocketAddr::new(ip, port)],
            })
        };
    }

    let resolved = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::net::lookup_host((host, port)),
    )
    .await
    .map_err(|_| "域名解析超时".to_string())?
    .map_err(|e| format!("域名解析失败: {e}"))?;
    let addresses: Vec<_> = resolved.collect();
    if addresses.is_empty() {
        return Err("域名没有可用地址".to_string());
    }
    if addresses.iter().any(|addr| is_forbidden_ip(addr.ip())) {
        return Err("域名解析到本机或内网地址，已拒绝".to_string());
    }
    Ok(ResolvedTarget {
        host: host.to_string(),
        addresses,
    })
}

/// 截断抓取结果（去除多余空白，限制长度）。
pub fn truncate_fetch_body(body: &str, max_chars: usize) -> String {
    let cleaned: String = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.chars().count() <= max_chars {
        cleaned
    } else {
        let truncated: String = cleaned.chars().take(max_chars).collect();
        format!("{truncated}…（已截断）")
    }
}

/// 构建工具执行器：按工具名分派。`webfetch` 使用传入的 reqwest 客户端。
pub fn build_executor(http: reqwest::Client) -> ToolExecutor {
    build_executor_with_context(http, ToolExecutionContext::default())
}

pub fn build_executor_with_context(
    http: reqwest::Client,
    context: ToolExecutionContext,
) -> ToolExecutor {
    build_executor_with_policy(http, context, false)
}

fn build_executor_with_policy(
    http: reqwest::Client,
    context: ToolExecutionContext,
    allow_private: bool,
) -> ToolExecutor {
    let moderation_results = Arc::new(Mutex::new(HashMap::<String, String>::new()));
    Box::new(move |name: String, args: String| {
        let http = http.clone();
        let context = context.clone();
        let moderation_results = moderation_results.clone();
        Box::pin(async move {
            match name.as_str() {
                "ping" => Ok("pong".to_string()),
                "current_time" => Ok(current_time_output()),
                "newssearch" => {
                    let query = parse_string_arg(&args, "query")?;
                    execute_newssearch(&http, &context.config, &query).await
                }
                "weather" => execute_weather(&http, &context.config, &args).await,
                "webfetch" => {
                    if !context.config.webfetch_enabled {
                        return Err("本群未开启网页抓取工具".to_string());
                    }
                    let url = parse_url_arg(&args)?;
                    let request_http = if allow_private {
                        http.clone()
                    } else {
                        let target = validate_public_url(&url).await?;
                        // 固定本次校验得到的公开 IP，防止 DNS rebinding 在实际连接时
                        // 将同一主机名切换到环回或内网地址。
                        reqwest::Client::builder()
                            .timeout(Duration::from_secs(15))
                            .redirect(reqwest::redirect::Policy::none())
                            .resolve_to_addrs(&target.host, &target.addresses)
                            .build()
                            .map_err(|e| format!("构建安全抓取客户端失败: {e}"))?
                    };
                    let resp = request_http
                        .get(&url)
                        .timeout(Duration::from_secs(15))
                        .send()
                        .await
                        .map_err(|e| format!("抓取失败: {e}"))?;
                    if resp.status().is_redirection() {
                        return Err("网页重定向已拒绝，请直接提供最终公开 URL".to_string());
                    }
                    if !resp.status().is_success() {
                        return Ok(format!("抓取返回 HTTP {}", resp.status().as_u16()));
                    }
                    if resp
                        .content_length()
                        .is_some_and(|length| length > FETCH_MAX_BYTES as u64)
                    {
                        return Err("网页正文超过 1 MiB 限制".to_string());
                    }
                    let mut stream = resp.bytes_stream();
                    let mut body = Vec::new();
                    while let Some(chunk) = stream.next().await {
                        let chunk = chunk.map_err(|e| format!("读取正文失败: {e}"))?;
                        if body.len().saturating_add(chunk.len()) > FETCH_MAX_BYTES {
                            return Err("网页正文超过 1 MiB 限制".to_string());
                        }
                        body.extend_from_slice(&chunk);
                    }
                    let body = String::from_utf8_lossy(&body);
                    Ok(truncate_fetch_body(&body, FETCH_MAX_CHARS))
                }
                "websearch" => execute_websearch(&http, &context.config, &args).await,
                "search_group_history" => {
                    let query = parse_history_search_query(&args)?;
                    let Some(history) = context.history else {
                        return Err("群历史存储未接入".to_string());
                    };
                    let results = history.search_history(context.chat_id, &query).await;
                    if results.is_empty() {
                        return Ok("未找到相关群消息。".to_string());
                    }
                    Ok(results
                        .into_iter()
                        .map(|message| {
                            format!(
                                "message_id={} user_id={} username={} created_at={} text={}",
                                message.message_id,
                                message.user_id,
                                message.username,
                                message.created_at,
                                message.text
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n"))
                }
                "resolve_group_member" => {
                    if let Some(user_id) = context.reply_to_user_id {
                        return Ok(format!("user_id={user_id} source=telegram_reply"));
                    }
                    let username = parse_string_arg(&args, "username")?;
                    let Some(runtime) = context.moderation else {
                        return Err("群成员解析 runtime 未接入".to_string());
                    };
                    runtime
                        .resolve_member(
                            context.chat_id,
                            context.operator_user_id,
                            context.operator_is_anonymous_admin,
                            &username,
                        )
                        .await
                }
                "telegram_moderate" => {
                    let Some(ref runtime) = context.moderation else {
                        return Err("AI 群管 runtime 未接入".to_string());
                    };
                    let arguments = apply_trusted_reply_target(&args, &context)?;
                    let dedupe_key = moderation_dedupe_key(&arguments)?;
                    if let Some(result) = moderation_results
                        .lock()
                        .map_err(|_| "群管幂等缓存不可用".to_string())?
                        .get(&dedupe_key)
                        .cloned()
                    {
                        return Ok(format!("重复群管请求已忽略；首次结果：{result}"));
                    }
                    let result = runtime
                        .execute(
                            context.chat_id,
                            context.operator_user_id,
                            context.operator_is_anonymous_admin,
                            &arguments,
                        )
                        .await?;
                    moderation_results
                        .lock()
                        .map_err(|_| "群管幂等缓存不可用".to_string())?
                        .insert(dedupe_key, result.clone());
                    Ok(result)
                }
                "send_sticker" => {
                    let query = parse_string_arg(&args, "query")?;
                    let Some(runtime) = context.stickers else {
                        return Err("表情包发送 runtime 未接入".to_string());
                    };
                    runtime.send(context.chat_id, &query).await
                }
                other => Ok(format!("未知工具 `{other}`，已忽略。")),
            }
        })
    })
}

fn apply_trusted_reply_target(
    arguments: &str,
    context: &ToolExecutionContext,
) -> Result<String, String> {
    let mut value: Value =
        serde_json::from_str(arguments).map_err(|error| format!("群管参数解析失败: {error}"))?;
    let object = value
        .as_object_mut()
        .ok_or_else(|| "群管参数必须是 JSON 对象".to_string())?;
    let action = object
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| "群管动作缺少 action".to_string())?;

    if action == "delete" {
        if let Some(message_id) = context.reply_to_message_id {
            object.insert("message_id".to_string(), Value::from(message_id));
        }
    } else if matches!(action, "warn" | "mute" | "kick" | "ban") {
        if let Some(user_id) = context.reply_to_user_id {
            object.insert("target_user_id".to_string(), Value::from(user_id));
        }
    }

    serde_json::to_string(&value).map_err(|error| format!("群管参数序列化失败: {error}"))
}

pub(crate) fn current_time_output() -> String {
    let Some(east_8) = FixedOffset::east_opt(8 * 60 * 60) else {
        return "暂时无法获取东八区时间。".to_string();
    };
    let now = Utc::now().with_timezone(&east_8);
    let weekday = match now.weekday() {
        Weekday::Mon => "星期一",
        Weekday::Tue => "星期二",
        Weekday::Wed => "星期三",
        Weekday::Thu => "星期四",
        Weekday::Fri => "星期五",
        Weekday::Sat => "星期六",
        Weekday::Sun => "星期日",
    };
    format!(
        "当前时间（东八区时间）：{}（{}）",
        now.format("%Y-%m-%d %H:%M:%S"),
        weekday
    )
}

fn moderation_dedupe_key(arguments: &str) -> Result<String, String> {
    let value: Value =
        serde_json::from_str(arguments).map_err(|error| format!("群管参数解析失败: {error}"))?;
    let action = value
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| "群管动作缺少 action".to_string())?;
    let target = value
        .get("target_user_id")
        .and_then(Value::as_i64)
        .map(|id| id.to_string())
        .unwrap_or_default();
    let message = value
        .get("message_id")
        .and_then(Value::as_i64)
        .map(|id| id.to_string())
        .unwrap_or_default();
    let duration = value
        .get("duration_sec")
        .and_then(Value::as_u64)
        .map(|seconds| seconds.to_string())
        .unwrap_or_default();
    Ok(format!("{action}:{target}:{message}:{duration}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use wiremock::matchers::{body_string_contains, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    struct RecordingSticker;

    #[async_trait]
    impl StickerRuntime for RecordingSticker {
        async fn send(&self, chat_id: i64, query: &str) -> Result<String, String> {
            Ok(format!("sent chat_id={chat_id} query={query}"))
        }
    }

    #[test]
    fn truncate_collapses_whitespace() {
        let out = truncate_fetch_body("a   b\n\nc", 100);
        assert_eq!(out, "a b c");
    }

    #[test]
    fn truncate_limits_length() {
        let out = truncate_fetch_body(&"x".repeat(50), 10);
        assert!(out.starts_with(&"x".repeat(10)));
        assert!(out.contains("已截断"));
    }

    #[test]
    fn parse_url_rejects_non_http() {
        assert!(parse_url_arg(r#"{"url":"ftp://x"}"#).is_err());
        assert!(parse_url_arg(r#"{"q":"x"}"#).is_err());
        assert_eq!(
            parse_url_arg(r#"{"url":"https://a.com"}"#).unwrap(),
            "https://a.com"
        );
    }

    #[test]
    fn specs_respect_config_flags() {
        let cfg = AgentToolsConfig {
            websearch_enabled: false,
            group_history_enabled: false,
            ..Default::default()
        };
        let specs = build_tool_specs(&cfg);
        let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"ping"));
        assert!(names.contains(&"current_time"));
        assert!(names.contains(&"weather"));
        assert!(names.contains(&"webfetch"));
        assert!(!names.contains(&"telegram_moderate"));
        assert!(!names.contains(&"websearch"));
        assert!(!names.contains(&"search_group_history"));

        let runtime_specs = build_tool_specs_with_runtime(&cfg, true, true);
        assert!(runtime_specs
            .iter()
            .any(|spec| spec.name == "resolve_group_member"));
        assert!(runtime_specs
            .iter()
            .any(|spec| spec.name == "telegram_moderate"));
        assert!(runtime_specs.iter().any(|spec| spec.name == "send_sticker"));

        // [sticker].enabled=false 时 runtime 缺失，sticker_enabled=false，工具不注册。
        let disabled_specs = build_tool_specs_with_runtime(&cfg, true, false);
        assert!(!disabled_specs.iter().any(|spec| spec.name == "send_sticker"));
    }

    #[tokio::test]
    async fn sticker_tool_uses_injected_chat_scope() {
        let context = ToolExecutionContext {
            chat_id: -100,
            stickers: Some(Arc::new(RecordingSticker)),
            ..ToolExecutionContext::default()
        };
        let exec = build_executor_with_context(reqwest::Client::new(), context);
        let output = exec("send_sticker".into(), r#"{"query":"开心"}"#.into())
            .await
            .expect("send sticker");
        assert_eq!(output, "sent chat_id=-100 query=开心");
    }

    #[tokio::test]
    async fn executor_webfetch_via_wiremock() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/page"))
            .respond_with(ResponseTemplate::new(200).set_body_string("Hello   World\nLine2"))
            .mount(&server)
            .await;

        let exec = build_executor_with_policy(
            reqwest::Client::new(),
            ToolExecutionContext::default(),
            true,
        );
        let args = format!(r#"{{"url":"{}/page"}}"#, server.uri());
        let out = exec("webfetch".to_string(), args).await.unwrap();
        assert_eq!(out, "Hello World Line2");
    }

    #[test]
    fn forbidden_ip_ranges_are_rejected() {
        for ip in [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "::1",
            "fc00::1",
            "fe80::1",
        ] {
            assert!(is_forbidden_ip(ip.parse().unwrap()), "{ip} must be blocked");
        }
        assert!(!is_forbidden_ip("1.1.1.1".parse().unwrap()));
        assert!(!is_forbidden_ip("2606:4700:4700::1111".parse().unwrap()));
    }

    #[tokio::test]
    async fn public_url_validation_rejects_local_targets() {
        assert!(validate_public_url("http://localhost/x").await.is_err());
        assert!(validate_public_url("http://127.0.0.1/x").await.is_err());
        assert!(validate_public_url("http://169.254.169.254/latest")
            .await
            .is_err());
        assert!(validate_public_url("http://[::1]/x").await.is_err());
    }

    #[tokio::test]
    async fn executor_ping_works_without_runtime() {
        let exec = build_executor(reqwest::Client::new());
        assert_eq!(
            exec("ping".to_string(), "{}".to_string()).await.unwrap(),
            "pong"
        );
        let now = exec("current_time".to_string(), "{}".to_string())
            .await
            .expect("current time");
        assert!(now.contains("当前时间（东八区时间）"));
        assert!(now.contains("星期"));
        assert!(!now.contains("UTC"));
        let error = exec(
            "telegram_moderate".to_string(),
            r#"{"action":"warn"}"#.to_string(),
        )
        .await
        .expect_err("moderation must require a runtime");
        assert!(error.contains("未接入"));
    }

    #[tokio::test]
    async fn websearch_calls_configured_backend() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .and(header("X-Subscription-Token", "search-key"))
            .and(query_param("q", "Rust"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "web": {
                    "results": [{
                        "title": "Rust",
                        "url": "https://www.rust-lang.org/",
                        "description": "A language empowering everyone."
                    }]
                }
            })))
            .mount(&server)
            .await;
        let context = ToolExecutionContext {
            config: AgentToolsConfig {
                websearch_url: format!("{}/search", server.uri()),
                websearch_api_key: "search-key".into(),
                ..AgentToolsConfig::default()
            },
            ..ToolExecutionContext::default()
        };
        let exec = build_executor_with_context(reqwest::Client::new(), context);
        let output = exec("websearch".into(), r#"{"query":"Rust"}"#.into())
            .await
            .expect("search");
        assert!(output.contains("rust-lang.org"));
    }

    #[tokio::test]
    async fn websearch_accepts_local_agentsearch_shape_without_api_key() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [{
                    "title": "AgentSearch",
                    "url": "https://github.com/brcrusoe72/agent-search",
                    "snippet": "Self-hosted search API"
                }]
            })))
            .mount(&server)
            .await;
        let context = ToolExecutionContext {
            config: AgentToolsConfig {
                websearch_url: format!("{}/search", server.uri()),
                websearch_api_key: String::new(),
                ..AgentToolsConfig::default()
            },
            ..ToolExecutionContext::default()
        };
        let exec = build_executor_with_context(reqwest::Client::new(), context);
        let output = exec("websearch".into(), r#"{"query":"AgentSearch"}"#.into())
            .await
            .expect("local search");
        assert!(output.contains("AgentSearch"));
        assert!(output.contains("Self-hosted search API"));
    }

    #[tokio::test]
    async fn websearch_filters_results_unrelated_to_query() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [
                    {
                        "title": "YouTube Creator Awards",
                        "url": "https://youtube.com/creators",
                        "snippet": "Grow your video channel"
                    },
                    {
                        "title": "北京天气预报",
                        "url": "https://weather.example/beijing",
                        "snippet": "西城区明天有雨"
                    }
                ],
                "meta": { "upstream_status": "degraded" }
            })))
            .mount(&server)
            .await;
        let context = ToolExecutionContext {
            config: AgentToolsConfig {
                websearch_url: format!("{}/search", server.uri()),
                ..AgentToolsConfig::default()
            },
            ..ToolExecutionContext::default()
        };
        let exec = build_executor_with_context(reqwest::Client::new(), context);
        let output = exec(
            "websearch".into(),
            r#"{"query":"北京西城区明天天气预报"}"#.into(),
        )
        .await
        .expect("search");

        assert!(output.contains("北京天气预报"));
        assert!(output.contains("降级状态"));
        assert!(!output.contains("YouTube"));
    }

    #[tokio::test]
    async fn weather_uses_structured_forecast_and_marks_city_fallback() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/geocode"))
            .and(query_param("name", "北京西城区"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/geocode"))
            .and(query_param("name", "北京"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [{
                    "name": "北京",
                    "latitude": 39.9075,
                    "longitude": 116.3972,
                    "timezone": "Asia/Shanghai",
                    "country": "中国",
                    "admin1": "北京市"
                }]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/forecast"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "current": {
                    "temperature_2m": 28.5,
                    "apparent_temperature": 30.0,
                    "relative_humidity_2m": 60,
                    "precipitation": 0.0,
                    "weather_code": 2,
                    "wind_speed_10m": 8.5
                },
                "daily": {
                    "time": ["2026-08-02", "2026-08-03"],
                    "weather_code": [2, 61],
                    "temperature_2m_max": [33.0, 30.0],
                    "temperature_2m_min": [24.0, 22.0],
                    "precipitation_probability_max": [10, 70],
                    "wind_speed_10m_max": [15.0, 18.0]
                }
            })))
            .mount(&server)
            .await;
        let context = ToolExecutionContext {
            config: AgentToolsConfig {
                weather_geocoding_url: format!("{}/geocode", server.uri()),
                weather_forecast_url: format!("{}/forecast", server.uri()),
                ..AgentToolsConfig::default()
            },
            ..ToolExecutionContext::default()
        };
        let exec = build_executor_with_context(reqwest::Client::new(), context);
        let output = exec("weather".into(), r#"{"location":"北京西城区"}"#.into())
            .await
            .expect("weather");

        assert!(output.contains("天气数据（Open-Meteo）"));
        assert!(output.contains("已按上级地点“北京”查询"));
        assert!(output.contains("2026-08-03：小雨"));
        assert!(output.contains("22.0～30.0°C"));
    }

    #[tokio::test]
    async fn newssearch_uses_news_endpoint_and_rewrites_generic_query() {
        let server = MockServer::start().await;
        let normalized = normalize_news_query("最新的新闻消息");
        Mock::given(method("GET"))
            .and(path("/news"))
            .and(query_param("q", normalized))
            .and(query_param("count", "5"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [{
                    "title": "新闻标题",
                    "url": "https://example.com/news/1",
                    "snippet": "新闻摘要",
                    "source": "示例新闻",
                    "published": "2026-07-19T05:00:00"
                }]
            })))
            .mount(&server)
            .await;
        let config = AgentToolsConfig {
            websearch_enabled: true,
            websearch_url: format!("{}/search", server.uri()),
            websearch_api_key: String::new(),
            websearch_max_results: 5,
            ..AgentToolsConfig::default()
        };

        let output = execute_newssearch(&reqwest::Client::new(), &config, "最新的新闻消息")
            .await
            .expect("news search");

        assert!(output.contains("最新新闻检索结果"));
        assert!(output.contains("新闻标题"));
        assert!(output.contains("示例新闻"));
        assert!(output.contains("2026-07-19T05:00:00"));
        assert!(output.contains("https://example.com/news/1"));
    }

    #[tokio::test]
    async fn newssearch_falls_back_to_firecrawl_when_local_news_is_empty() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/news"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [],
                "meta": { "upstream_status": "degraded" }
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/firecrawl"))
            .and(body_string_contains("\"tbs\":\"qdr:d\""))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "success": true,
                "data": {
                    "web": [{
                        "title": "Firecrawl 当日新闻",
                        "url": "https://news.example.com/today",
                        "description": "当天新闻摘要"
                    }]
                }
            })))
            .expect(1)
            .mount(&server)
            .await;
        let config = AgentToolsConfig {
            websearch_enabled: true,
            websearch_url: format!("{}/search", server.uri()),
            firecrawl_enabled: true,
            firecrawl_url: format!("{}/firecrawl", server.uri()),
            websearch_max_results: 5,
            ..AgentToolsConfig::default()
        };

        let output = execute_newssearch(&reqwest::Client::new(), &config, "最新新闻")
            .await
            .expect("firecrawl fallback");

        assert!(output.contains("渠道：Firecrawl"));
        assert!(output.contains("Firecrawl 当日新闻"));
        assert!(output.contains("news.example.com"));
    }

    #[tokio::test]
    async fn newssearch_falls_back_to_local_web_when_firecrawl_fails() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/news"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": []
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/firecrawl"))
            .respond_with(ResponseTemplate::new(429))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [{
                    "title": "本地通用新闻",
                    "url": "https://local.example/news",
                    "snippet": "本地搜索回退摘要"
                }]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let config = AgentToolsConfig {
            websearch_enabled: true,
            websearch_url: format!("{}/search", server.uri()),
            firecrawl_enabled: true,
            firecrawl_url: format!("{}/firecrawl", server.uri()),
            ..AgentToolsConfig::default()
        };

        let output = execute_newssearch(&reqwest::Client::new(), &config, "最新新闻")
            .await
            .expect("local web fallback");

        assert!(output.contains("渠道：AgentSearch Web"));
        assert!(output.contains("本地通用新闻"));
    }

    #[test]
    fn news_query_uses_beijing_date_and_drops_model_invented_month_only_query() {
        let normalized = normalize_news_query("2026年7月最新热点新闻");
        let timezone = FixedOffset::east_opt(8 * 3600).expect("timezone");
        let today = Utc::now()
            .with_timezone(&timezone)
            .format("%Y年%-m月%-d日")
            .to_string();

        assert!(normalized.starts_with(&today));
        assert!(normalized.contains("中国 国际 科技 财经 今日要闻"));
    }

    struct SearchHistory;

    struct CountingModeration {
        calls: AtomicUsize,
    }

    struct RecordingModeration {
        resolve_calls: AtomicUsize,
        arguments: Mutex<Vec<Value>>,
    }

    #[async_trait]
    impl ModerationRuntime for CountingModeration {
        async fn resolve_member(
            &self,
            chat_id: i64,
            operator_user_id: i64,
            _operator_is_anonymous_admin: bool,
            username: &str,
        ) -> Result<String, String> {
            assert_eq!(chat_id, -100);
            assert_eq!(operator_user_id, 42);
            assert_eq!(username, "@alice");
            Ok("user_id=88 username=@alice is_admin=false".into())
        }

        async fn execute(
            &self,
            _chat_id: i64,
            _operator_user_id: i64,
            _operator_is_anonymous_admin: bool,
            _arguments: &str,
        ) -> Result<String, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok("已封禁".into())
        }
    }

    #[async_trait]
    impl ModerationRuntime for RecordingModeration {
        async fn resolve_member(
            &self,
            _chat_id: i64,
            _operator_user_id: i64,
            _operator_is_anonymous_admin: bool,
            _username: &str,
        ) -> Result<String, String> {
            self.resolve_calls.fetch_add(1, Ordering::SeqCst);
            Ok("user_id=999 source=username".into())
        }

        async fn execute(
            &self,
            _chat_id: i64,
            _operator_user_id: i64,
            _operator_is_anonymous_admin: bool,
            arguments: &str,
        ) -> Result<String, String> {
            let value = serde_json::from_str(arguments).map_err(|error| error.to_string())?;
            self.arguments
                .lock()
                .map_err(|_| "recording mutex poisoned".to_string())?
                .push(value);
            Ok("已执行".into())
        }
    }

    #[async_trait]
    impl crate::HistoryProvider for SearchHistory {
        async fn recent_history(
            &self,
            _chat_id: i64,
            _max_messages: u32,
        ) -> Vec<crate::HistoryTurn> {
            Vec::new()
        }

        async fn search_history(
            &self,
            chat_id: i64,
            query: &crate::HistorySearchQuery,
        ) -> Vec<crate::HistorySearchResult> {
            assert_eq!(chat_id, -100);
            assert_eq!(query.query, "部署");
            assert_eq!(query.limit, 3);
            assert_eq!(query.user_id, Some(42));
            assert_eq!(query.since.as_deref(), Some("2026-07-01 00:00:00"));
            assert_eq!(query.until.as_deref(), Some("2026-07-26 23:59:59"));
            assert_eq!(query.offset, 2);
            vec![crate::HistorySearchResult {
                message_id: 9,
                user_id: 42,
                username: "alice".into(),
                text: "今晚部署".into(),
                created_at: "2026-07-26 12:00:00".into(),
            }]
        }
    }

    #[tokio::test]
    async fn group_history_uses_injected_chat_scope() {
        let context = ToolExecutionContext {
            chat_id: -100,
            history: Some(Arc::new(SearchHistory)),
            config: AgentToolsConfig::default(),
            ..ToolExecutionContext::default()
        };
        let exec = build_executor_with_context(reqwest::Client::new(), context);
        let output = exec(
            "search_group_history".into(),
            r#"{"query":"部署","user_id":42,"since":"2026-07-01","until":"2026-07-26","limit":3,"offset":2}"#
                .into(),
        )
        .await
        .expect("history");
        assert!(output.contains("user_id=42"));
        assert!(output.contains("今晚部署"));
        assert!(output.contains("created_at=2026-07-26"));
    }

    #[tokio::test]
    async fn member_resolver_uses_moderation_runtime() {
        let context = ToolExecutionContext {
            chat_id: -100,
            operator_user_id: 42,
            moderation: Some(Arc::new(CountingModeration {
                calls: AtomicUsize::new(0),
            })),
            ..ToolExecutionContext::default()
        };
        let exec = build_executor_with_context(reqwest::Client::new(), context);
        let output = exec(
            "resolve_group_member".into(),
            r#"{"username":"@alice"}"#.into(),
        )
        .await
        .expect("resolve member");
        assert!(output.contains("user_id=88"));
    }

    #[tokio::test]
    async fn reply_target_bypasses_model_username_resolution() {
        let moderation = Arc::new(RecordingModeration {
            resolve_calls: AtomicUsize::new(0),
            arguments: Mutex::new(Vec::new()),
        });
        let context = ToolExecutionContext {
            chat_id: -100,
            operator_user_id: 42,
            reply_to_user_id: Some(88),
            moderation: Some(moderation.clone()),
            ..ToolExecutionContext::default()
        };
        let exec = build_executor_with_context(reqwest::Client::new(), context);
        let output = exec(
            "resolve_group_member".into(),
            r#"{"username":"@喵"}"#.into(),
        )
        .await
        .expect("trusted reply target");

        assert_eq!(output, "user_id=88 source=telegram_reply");
        assert_eq!(moderation.resolve_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn reply_user_overrides_model_moderation_target() {
        let moderation = Arc::new(RecordingModeration {
            resolve_calls: AtomicUsize::new(0),
            arguments: Mutex::new(Vec::new()),
        });
        let context = ToolExecutionContext {
            chat_id: -100,
            operator_user_id: 42,
            reply_to_user_id: Some(88),
            moderation: Some(moderation.clone()),
            ..ToolExecutionContext::default()
        };
        let exec = build_executor_with_context(reqwest::Client::new(), context);
        exec(
            "telegram_moderate".into(),
            r#"{"action":"ban","target_user_id":999}"#.into(),
        )
        .await
        .expect("moderation");

        let arguments = moderation.arguments.lock().expect("recorded arguments");
        assert_eq!(arguments[0]["target_user_id"], 88);
    }

    #[tokio::test]
    async fn reply_message_overrides_model_delete_target() {
        let moderation = Arc::new(RecordingModeration {
            resolve_calls: AtomicUsize::new(0),
            arguments: Mutex::new(Vec::new()),
        });
        let context = ToolExecutionContext {
            chat_id: -100,
            operator_user_id: 42,
            reply_to_message_id: Some(589),
            moderation: Some(moderation.clone()),
            ..ToolExecutionContext::default()
        };
        let exec = build_executor_with_context(reqwest::Client::new(), context);
        exec(
            "telegram_moderate".into(),
            r#"{"action":"delete","message_id":999}"#.into(),
        )
        .await
        .expect("delete");

        let arguments = moderation.arguments.lock().expect("recorded arguments");
        assert_eq!(arguments[0]["message_id"], 589);
    }

    #[tokio::test]
    async fn moderation_executor_deduplicates_same_side_effect() {
        let moderation = Arc::new(CountingModeration {
            calls: AtomicUsize::new(0),
        });
        let context = ToolExecutionContext {
            chat_id: -100,
            operator_user_id: 42,
            moderation: Some(moderation.clone()),
            ..ToolExecutionContext::default()
        };
        let exec = build_executor_with_context(reqwest::Client::new(), context);
        let first = exec(
            "telegram_moderate".into(),
            r#"{"action":"ban","target_user_id":88,"reason":"广告"}"#.into(),
        )
        .await
        .expect("first moderation");
        let repeated = exec(
            "telegram_moderate".into(),
            r#"{"action":"ban","target_user_id":88,"reason":"重复表述"}"#.into(),
        )
        .await
        .expect("deduplicated moderation");

        assert_eq!(first, "已封禁");
        assert!(repeated.contains("重复群管请求已忽略"));
        assert_eq!(moderation.calls.load(Ordering::SeqCst), 1);
    }
}
