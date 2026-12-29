# GeodomLink 协作

现场独立运行 GeodomLink。纯内网直接配对，远程入口优先复用已授权的 GeodomDesk TCP 隧道。区分入口、最终设备和系统账号。内置映射只读，`terminal=false`，需要系统操作时另行核对目标服务和权限。

## 定位与复用

调用与本机窗口同包的 `geodomlink-cli`，以下省略程序名。普通命令在标准输出返回 JSON，先看退出码与 `ok`，失败再读 `code`、`next`。初次使用或换版本时查 `--help --json` 的 `capabilities`。

| 用户意图 | 最短调用 | 处理 |
| --- | --- | --- |
| 继续已知会话 | `status <ID> --session <会话ID> --json` | 已知会话优先按原标识查询，无需全量列表。 |
| 查找可复用会话 | `devices --ready --json` | 有 `ready_filter` 时可用。返回就绪会话、收发状态与已有映射摘要。 |
| 按名称或标识定位 | `devices --query <关键词> --json` | 只查本机。查看 `total` 和 `truncated`，核对完整的 Link 设备 ID（64 个十六进制字符）。同名时继续缩小范围，不默认选择第一项。 |
| 确认可达 | `refresh --json`，再用 `devices --online --json` | 仅在需要更新已登记地址时刷新。`refreshing=true` 时结果可能不全，在任务时限内稍后复查列表，无需再次刷新。在线不等于会话就绪。 |
| 等待已有连接 | `status <ID> --session <会话ID> --wait-ready 8 --json` | 连接中、待确认或恢复中沿用原会话，等待 1–90 秒。 |
| 重新连接 | `reconnect <ID> --wait-ready 8 --json` | 已互信、有登记地址且任务需要时发起。保留 `session` 和 `reused`。 |

## 执行与收尾

- 仅在 `ready=true` 时执行。用 `signal <ID> <会话ID> available --json` 发送状态。可选 `available`、`need_help`、`received`、`finished`、`none`。`delivery=local` 表示本机接收了操作。
- 有 `wait_signal` 时，`wait-signal <ID> <会话ID> received 8 --json` 等待对方当前状态为 `received`。已匹配则立即返回。默认 8 秒，可选 1–90 秒。它不发送消息，已有状态匹配也不能当作新回执。旧版本按需查单条 `status`。
- `map <ID> <会话ID> --json` 自动分配本机状态端口，末尾可指定端口。保存 `port`、`mapping_id` 和 `reused`。本机链接从窗口复制。用 `tunnels --json` 查看 GeodomDesk 的已有映射。
- `tunnels` 中的 `设备ID@…` 表示已隐藏服务器名，Desk 支持数字和自定义 ID。保留后缀，按完整 `tunnel_id` 区分映射。`read_only=true` 或 `private_stream=true` 的记录仅供查看。
- 分别记录映射和会话归属。只释放本任务明确创建且不再共用的资源。`reused=true` 或归属未知时保留。先 `unmap <ID> <会话ID> <端口> --mapping-id <原映射ID> --json`，再按需 `disconnect <ID> <会话ID> --json`，最后按原会话核对状态。

## 异常处理

- `wait_timeout`、`wait_busy` 先看原会话，按剩余任务时间有限等待。等待超时不取消连接。`response_unknown` 先核实结果，避免重复提交。`port_unavailable` 允许换端口时用 0。
- `stale_session`、`stale_mapping`、`mapping_id_required` 停止原操作，不用新标识替旧任务清理。拒绝、撤销、主动断开或 `next=stop` 时停止重试。
- `open_app` 请现场打开程序，`open_matching_app` 换同包 CLI。`ask_peer` 由对方发起。`review_locally`、`retry_revocation` 由现场在界面处理。邀请、访问链接和凭据不写进命令行参数、聊天或报告。
