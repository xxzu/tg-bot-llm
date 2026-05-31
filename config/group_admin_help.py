"""群管命令说明（对齐 bayes_spam_sniper README_zh.org）。"""

GROUP_ADMIN_HELP_HTML = """
<b>📋 喵喵 · 贝叶斯广告拦截</b>

实现思路参考 <a href="https://github.com/ramsayleung/bayes_spam_sniper">bayes_spam_sniper</a>：
朴素贝叶斯 + 自学习，<b>不再使用关键词黑名单</b>。

<b>使用前</b>
1. 将机器人加入群组并授予管理员（删消息、封禁用户）
2. 机器人自动扫描每条消息；模型数据在 <code>data/bayes_spam.db</code>

<b>━━ 自动行为（无需命令）━━</b>
• 贝叶斯判定为广告（默认概率 ≥ 94%）→ <b>删除消息 + 群内警告</b>（含群管理员发的广告，第 n/3 次）
• 同一用户累计警告达 <code>SPAM_BAN_THRESHOLD</code> 次（默认 3）→ 踢出或封禁真人；若为访客/绑定机器人发广告，<b>同时移出该机器人</b>
• 另含汉字故意加空格规则（如「跟 单 像 捡 钱」）
• <b>访客 AI 机器人</b>发的广告：按 <code>guest_bot_caller_user</code> 归责；同群同机器人一旦绑定过真人，后续无 caller 字段的广告仍算在该用户头上
• 普通机器人发的广告：可删帖；若从未绑定过真人则无法计次警告
• <b>新人 / 首图 / 入群不足 7 天</b> 发图 → 视觉审核（广告/诈骗/色情等）；违规则删图并在群内<b>简短说明</b>，不做闲聊识图

<b>━━ 官方四类命令（与 BSS 一致）━━</b>

<b>/markspam</b> 🔒
回复要处理的垃圾消息。删除消息、<b>训练为广告</b>；若为目标为访客机器人且带 <code>guest_bot_caller_user</code> 或历史绑定，则<b>封禁真人并移出对应机器人</b>；仅机器人且无绑定则封禁机器人并标注「未绑定真人」。

<b>/listbanuser</b> 🔒
查看本群封禁列表（区分 👤 真人与 🤖 机器人；机器人显示绑定真人 ID 或「未绑定真人」）。解封：回复该用户/机器人消息，发送 <code>/unban</code>。

<b>/listspam</b> 🔒
查看近期被判定/记录的广告消息（含自动删除的条目）。
若某条为误杀：发送 <code>/markham &lt;编号&gt;</code>（编号见列表前的 #数字）。

<b>/feedspam</b> 文本
投喂广告样本训练，无需回复消息；群内或私聊均可。
例：<code>/feedspam 加微信刷单日赚上千</code>

<b>━━ 补充命令 ━━</b>

<b>/markham</b> 🔒 — 两种方式标为正常：
• <code>/markham 12</code> — 配合 <code>/listspam</code> 列表中的 #编号
• 回复一条消息 — 将该正文训练为正常（等同 BSS 在 listspam 里标正常）

<b>/grouphelp</b> — 显示本说明

<b>━━ 机器人管控（anti-ad-bot）━━</b>
新机器人入群 5 分钟内未被设为管理员 → <b>自动永久禁言 + 群内提示管理员</b>（默认开启，可在 <code>/config</code> 按群关闭）。我们自己、已是管理员或白名单内的机器人不会被禁言。
<code>/allowbot &lt;id|@user&gt;</code> 🔒 加白名单（永不禁言）
<code>/unallowbot &lt;id|@user&gt;</code> 🔒 移出白名单
<code>/listbots</code> 🔒 列出本群已知机器人及状态（管理员/禁言/白名单/入群时间）
<code>/unmute</code> 🔒 解除禁言（回复消息或 <code>/unmute &lt;id|@user&gt;</code>）
<i>注：需机器人具备「封禁用户」权限；且机器人须为群管理员才能收到成员变更事件。</i>

<b>━━ 可选扩展（手动群管）━━</b>
<code>/unban</code> <code>/del</code> <code>/mute</code> <code>/unmute</code> <code>/ban</code> <code>/kick</code> <code>/warn</code>
<code>/ignore</code> <code>/unignore</code> <code>/ignorelist</code> <code>/stats</code>

<b>━━ AI 网络工具（Agent）━━</b>
支持 function calling 的模型可自动 <b>搜索网页</b>（websearch）并<b>抓取文章全文</b>（webfetch）。
群内可在 <code>/config</code> 关闭「网络检索」；Gemini 暂不支持工具调用。
可选配置远程 Crawl4AI：<code>AGENT_CRAWL_API_URL</code>（JS 渲染页面）。

<b>━━ 环境变量 ━━</b>
<code>BAYES_SPAM_ENABLED</code> · <code>BAYES_SPAM_THRESHOLD</code>（默认 0.94）
<code>SPAM_BAN_THRESHOLD</code>（默认 3）· <code>SPAM_ESCALATE_ACTION</code>（kick/ban）
<code>BAYES_CHINESE_SPACE_THRESHOLD</code>
<code>MODERATE_OTHER_BOT_MESSAGES</code>（默认 1，是否扫描其他机器人消息）
<code>GROUP_IMAGE_MOD_ENABLED</code> · <code>GROUP_IMAGE_VIOLATION_CONFIDENCE</code>（默认 0.72）

<b>误删怎么办？</b>
用 <code>/listspam</code> 查看记录，再用 <code>/markham &lt;编号&gt;</code> 纠正；漏网广告用 <code>/markspam</code> 回复训练。
""".strip()
