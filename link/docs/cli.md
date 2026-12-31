# GeodomLink 本机命令参考

先打开桌面窗口或[本机交互控制台](usage.md)。同一系统用户使用包内的 `geodomlink-cli`。Windows PowerShell 下在程序目录用 `.\geodomlink-cli.exe`，Linux 用 `./geodomlink-cli`。下表省略程序名，尖括号表示要替换的参数，方括号表示可选项。

`--version` 查看版本，`--help --json` 查看 `capabilities`、`signals` 和等待上限。普通命令默认输出 JSON，也接受 `--json`。先检查退出码和 `ok`，失败时读取 `code`、`error` 和 `next`。配对与授权由现场人员确认。

## 选择设备和会话

| 命令 | 结果 |
| --- | --- |
| `status` | 查看本机工作区快照。 |
| `devices [--query <关键词>] [--limit <数量>]` | 搜索本机目录。默认 12 条，范围 1–256。检查 `total` 和 `truncated`。可加 `--online` 选在线设备，或加 `--ready` 选就绪会话，两者互斥。 |
| `interfaces`、`refresh` | 前者查看网卡，后者刷新已登记设备的可达性。`refreshing=true` 时仍在刷新，稍后用 `devices` 复查，无需再次发起刷新。 |
| `status <设备ID> [--session <会话ID>] [--wait-ready <秒>]` | 只查目标。已知会话时传回原标识，避免在会话更换后操作新连接。 |
| `reconnect <设备ID> [--wait-ready <秒>]` | 复用健康会话，或按已登记的互信地址发起重连。记录 `session` 和 `reused`。 |

设备 ID 需完整的 64 个十六进制字符。同名时先核对身份。等待时间为 1–90 秒。`online=true` 表示设备可达，`ready=true` 才能交换状态。连接中、等待现场确认或恢复中，沿用原 `session` 等待。

## 协作和回收

| 命令 | 行为 |
| --- | --- |
| `signal <设备ID> <会话ID> <状态>` | 发送 `available`、`need_help`、`received`、`finished` 或 `none`。`delivery=local` 仅表示本机已接受。 |
| `wait-signal <设备ID> <会话ID> <状态> [秒]` | 默认等 8 秒。对方当前状态匹配即返回。已匹配的旧状态不能证明对方收到本次消息。 |
| `map <设备ID> <会话ID> [本地端口]` | 回环只读状态映射。省略或填 0 自动分配，指定端口范围 1024–65535。保存 `port`、`mapping_id` 和 `reused`。 |
| `unmap <设备ID> <会话ID> <实际端口> --mapping-id <原映射ID>` | 用创建时保存的端口和标识释放映射，防止误关后来占用同一端口的映射。 |
| `disconnect <设备ID> <会话ID>` | 关闭指定会话和关联的内置映射。 |
| `tunnels` | 列出本机 GeodomDesk CLI 已有映射。`installed=false` 表示未在受支持的路径找到该 CLI。 |

`tunnels` 中的 `device_id` 是 GeodomDesk 入口设备的数字 ID 或自定义 ID，保留原大小写。指定服务器时显示为 `设备ID@…`，并标记 `read_only=true`。用完整的 `tunnel_id` 区分同一 ID 的不同映射。请勿去掉服务器后缀后操作。标记 `private_stream=true` 的专用数据流也只能查看。

`--help --json` 的 `capabilities` 中，`terminal=false`、`arbitrary_forwarding=false` 表示 GeodomLink 不执行远端脚本或任意目标转发。

会话和映射分别判断归属。若 `reused=true`、归属不明或仍有人使用，则保留对应资源。仅回收本次新建且不再共用的资源，先解除映射，再按需断开会话，最后按原标识复查状态。

## 遇到错误

- `wait_timeout`、`wait_busy` 时先查原会话。等待结束不会取消连接。`response_unknown` 表示结果未知，先查状态再决定下一步。
- `port_unavailable` 时若允许换端口，可重新指定 0。`stale_session`、`stale_mapping`、`mapping_id_required` 时停止原操作，勿用新标识替旧任务清理。
- `next=open_app` 时由现场打开程序，`open_matching_app` 时改用同包 CLI，`ask_peer` 时请对方发起。`review_locally` 需要现场人员审批。拒绝、撤销、主动断开或 `next=stop` 时停止重连。
- 看到 `revocation_pending=true` 或 `next=retry_revocation` 时，即使会话已结束（`phase=revoked`），撤销也只在本次运行中生效。保存前请勿退出或重新配对。由现场人员检查配置目录权限和可用空间，在“互信设备”点“重试撤销”，或在[现场交互控制台](usage.md#无桌面的现场操作)执行 `revoke <完整设备标识>`。用 `status` 确认 `peers` 中已无该设备。
