//! 验证新增的 `agent.temperature` 配置键能被正确解析。
//!
//! 背景：`AgentConfig` 未启用 `deny_unknown_fields`，因此仅凭服务启动成功
//! 无法证明该键被读取；这里直接对结构体做反序列化断言。

/// 显式设置时解析为 Some(值)。
#[test]
fn agent_temperature_parses_when_present() {
    let agent: rmiobot_config::AgentConfig = toml::from_str("temperature = 0.7\n").expect("parse");
    assert_eq!(agent.temperature, Some(0.7));
}

/// 未设置时为 None，表示不发送该字段、沿用上游默认温度。
#[test]
fn agent_temperature_defaults_to_none_when_absent() {
    let agent: rmiobot_config::AgentConfig = toml::from_str("").expect("parse");
    assert_eq!(agent.temperature, None);
}
