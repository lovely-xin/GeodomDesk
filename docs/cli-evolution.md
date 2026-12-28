# GeodomDesk CLI 能力与验证

| 用途 | 工作流 | 验证 |
| --- | --- | --- |
| 查找设备 | `device list --recent --online --json`。优先查询云端，可用 `--query TEXT` 先筛选，用 `--limit N` 控制返回数量。 | 校验账号、过滤已删除记录，列表只输出设备元数据。 |
| 探测连接 | `doctor` 检查终端或指定 TCP 目标，返回故障阶段和建议。 | 核对设备平台、主机名和目标端口。经 A 访问 B 时另行校验 B 的服务身份。 |
| 使用 TCP 工具 | `tunnel run -- TOOL ...` 托管单个前台工具。`tunnel open/list/close` 支持复用映射。 | 核对应用握手、业务结果、退出码、活动记录和监听释放。 |
| 长会话和实时输出 | 经隧道使用 tmux 或已启用的 WinRM 会话。标准输出与错误由本机工具直接传递。 | 验证附加、断开后恢复、会话结束和隧道释放。 |
| 连接恢复 | `session` 检查 `connection_id`、`reused_connection` 和 `execution_state`。 | 中断和回执丢失先只读核对，明确拒绝或主动断开后停止。 |
| 三种工具 | 随包版通过系统 OpenSSH 执行 Bash，独立版内置 SSH，GeodomLink 单独管理协作。 | 检查本机 `--help` 和版本。Windows 及中转优先选已授权 TCP，查明不可用原因后再按授权选择终端。 |

两种 GeodomDesk 发行版见[连接与故障恢复](cli-reliability.md)和[独立 CLI 使用说明](standalone-cli.md)。操作技能见 [GeodomDesk CLI](../skills/geodomdesk-cli/SKILL.md)。
