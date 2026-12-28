# GeodomDesk CLI 连接与故障恢复

适用于 `session_protocol=2`。首次使用或换版本时运行 `--version` 和 `--help`，从 `ready` 记录 `cli_version` 和 `cli_build`。随包版依赖同目录主程序，独立版支持 `account` 和内置 SSH。独立的 GeodomLink 用 `geodomlink-cli` 管理协作与本机状态映射。三者的登录和资源归属分别核对。

## 从已授权的 TCP 通道开始

先核对用户指定的设备。查找候选时可用 `device list --recent --online --query TEXT --limit N --json`。看 `origin`、`count` 和 `truncated`。若重名或结果不完整，扩大范围并核对完整 ID。在线状态不能证明服务可用。缓存仅用于发现，认证被拒时停止。

```text
geodomdesk-cli doctor --id DEVICE_ID --expect-hostname HOST --remote-port 22 --pretty
geodomdesk-cli exec --id DEVICE_ID --expect-hostname HOST --expect-platform Linux --transport ssh --ssh-user USER --ssh-strict-host-key --shell bash --command hostname --json
geodomdesk-cli session --id DEVICE_ID --expect-hostname HOST --expect-platform Linux --transport ssh --ssh-user USER --ssh-strict-host-key --shell bash
```

上例假设已有可信主机记录。已知服务可用时直接握手，无需在每条命令前运行发现和诊断。`doctor --remote-port` 验证 TCP 转发，普通 `doctor` 检查原生终端，`probe` 报告连接和设备能力。SSH 探测会准备 SSH 通道，均不发送用户脚本。

| 选择 | 随包版 | 独立版 |
| --- | --- | --- |
| `--transport ssh` | 系统 OpenSSH 执行 Bash，使用本机回环端口 | 内置 SSH 执行 Bash、Windows PowerShell 或 pwsh，使用进程内数据流 |
| `auto` | Bash 选 SSH。PowerShell、无默认 Shell 的会话走原生终端 | Bash 或已指定 SSH 参数的 PowerShell 选 SSH。其余同随包版 |
| `--transport terminal` | 已授权的原生终端 | 已授权的原生终端 |
| `tunnel run/open` | 供本机工具使用的回环 TCP 映射 | 同随包版 |

Windows、Linux 和经入口访问下游的任务都优先使用已授权 TCP。Windows 随包版可搭配本机 OpenSSH 或已启用的 WinRM。两版当前均不会因 SSH 失败自动切换到原生终端。先查明故障，确认 TCP 无法建立且另有终端授权后才选终端。被拒、主动断开、身份不符或密钥变化时停止。普通 EOF 只说明连接已断开。

经 A 到 B 时，`--id`、`--expect-platform` 和 `--expect-hostname` 在连接认证后核对 A。`--remote-host` 或 `--ssh-host` 指定 A 能访问的 B。明确传入 B 的 `--ssh-user`、Shell 和端口，另向 B 核对主机密钥或应用证书。`--relay` 只改变到 A 的线路。历史字段 `command_transport=ssh-relay` 代表 SSH 方式，实际线路看 `ssh_route`、`direct`、`transport` 和 `tunnel`。

## 账号与认证

- 两版均可借用当前环境的桌面登录。独立版优先使用 `account login` 保存的登录，`account status --json` 核对 `source` 和登录名。独立版退出后仍可能借用桌面登录。`device list` 使用已有登录。`--account-user USER` 只用于单次连接命令，结束时限时请求撤销新签发的令牌。中断或服务异常时留意 stderr 的清理警告。强制结束进程时依赖服务端过期策略。
- 服务端支持稳定账号标识时按标识匹配桌面设备凭据，旧服务端按规范登录名区分。显示名不能证明归属。会话和映射固定创建时的登录，换号或注销后新建。独立版建连时可在进程内短暂复用同一令牌的账号检查结果，每条新会话命令和新映射接入还会复核。并发接入可共用尚未完成的核验。
- 分开保管 GeodomDesk 账号、设备密码、安全码、系统管理员和 SSH 凭据。优先使用无回显提示。`--non-interactive` 配合受控进程环境，按需提供 `GEODOMDESK_ACCOUNT_PASSWORD`、`GEODOMDESK_DEVICE_PASSWORD`、`GEODOMDESK_DEVICE_CODE`、`GEODOMDESK_ADMIN_PASSWORD`、`GEODOMDESK_SSH_PASSWORD`。内置 SSH 的私钥口令用 `GEODOMDESK_SSH_KEY_PASSPHRASE`。随包版可用本机 SSH agent。
- `--ssh-known-hosts` 选择信任文件，`--ssh-strict-host-key` 要求已有可信记录。独立版支持 `--ssh-host-fingerprint`。直连目标未要求严格模式时可保存首次密钥。下游服务应事先核对可信身份，不删除冲突记录或绕开检查。Windows 后台终端的独立管理员授权见[使用说明](standalone-cli.md)。

## 复用连接和控制请求

单次执行用 `exec --json`。连续操作保留同一 `session` 的 stdin、stdout、stderr，持续排空两路输出。读到 `ready` 后逐行写入并刷新，等收到对应 `id` 的结果再继续。

```jsonl
{"id":"first","script":"hostname"}
{"id":"status","op":"status"}
{"id":"check","script_file":"./check.sh","timeout":60}
{"id":"done","op":"exit"}
```

每条脚本独立运行，需要共享目录和变量的步骤放进同一脚本。`script` 与 `script_file` 二选一。文件是发起端普通文件，管道输入改用 `exec --script -`。SSH 会话固定启动时选定的 Shell。每次只运行一条命令，最多另排 16 条。活跃和排队请求的非空 ID 不能重复。默认失败后清空队列，`--continue-on-error` 仅适用于彼此独立的命令，连接故障仍取消未发送项。

| 控制 | 行为 |
| --- | --- |
| `status` | 查询本地状态、连接编号、在途请求和排队数 |
| `"connection":"fresh"` | 命令轮到执行时替换连接，不抢占在途请求 |
| `cancel`、`close` | 停止当前等待，释放连接并清空队列，保留进程 |
| `reconnect` | 取消等待并清空队列，再认证。等新的 `ready` 后继续 |
| `exit` | 中断当前等待并退出。希望已接受的队列执行完时关闭 stdin |

控制行只接受 `op` 和可选的新 `id`。`reused_connection` 和 `connection_id` 可确认是否复用。换新连接后的首条结果附带 `connection`。带明确关闭原因的终端连接结束时会话退出，复用映射收到对端关闭通知后停止接入。取消只确认本地处理，不能据此判定远端进程已停。

## 结果与恢复

按请求 ID 关联结果。检查 `ok`、`exit_code`、`error` 以及 Base64 解码后的 `stdout` 和 `stderr`。`id` 用于关联，不能跨请求防止重复写入。需要时使用业务任务号或前置条件。会话发生过失败或拒绝时最终返回 1。特殊退出码以 JSON 为准，独立版进程对 0 到 255 之外的值返回 1。

| 观察结果 | 下一步 |
| --- | --- |
| `not_started` | 该请求尚未派发。先修正目标、参数或链路。`retry_safe=true` 不能授权重复认证、改路或绕过拒绝 |
| `finished` | 收到终态。非零退出或远端超时也可返回此状态，按 `remote_exit` 或 `remote_error` 检查部分生效的操作 |
| `unknown`、丢失回执、输出断流 | 先只读核对进程、文件、任务号或业务状态，禁止直接重放。输出失败后 CLI 不向可能残缺的 JSON 行追加回执 |
| `busy`、`duplicate_id` | 等待在途结果或查 `status`，不要换 ID 重交相同业务 |
| `fatal=true` | 关闭输入并等待进程退出。`connection_lost=true` 时先查原因，明确拒绝或主动断开后停止 |

按 `phase` 定位故障。`account_auth` 检查账号，`connect` 检查连接，`authentication` 检查设备审批或凭据，`forward_target` 检查入口到服务的地址、监听与防火墙，`ssh` 检查 SSH 服务、主机密钥和系统登录。`target`、`security` 或 `capability` 要求先核对目标和权限。`prepare`、`upload`、`start`、`execution`、`output` 等执行阶段应结合 `execution_state` 判断。

`--connect-timeout` 默认 60 秒，`--timeout` 默认 15 秒，两者均为 1 到 300 秒。连接预算不足 10 秒只拨一次，10 到 14 秒最多两次，15 秒以上最多三次。仅重试登录前的临时连接故障。等待设备审批时保持原请求，不因拨号时间片结束重复提交。旧终端仅在确认脚本未上传、未要求审批且未绑定显式凭据的瞬时准备故障下可重建一次。`setup_errors` 保留建连历史，恢复时最多保留最近六项。

脚本限 UTF-8、64 KiB。新协议每路输出限 256 KiB，旧终端合并后限 256 KiB。原生结构化执行和随包 Bash 在执行预算外另留最多 25 秒接收结果与清理。旧终端启动、上传、启动确认和执行分别计时。Windows 旧控制台每行上传 192 字符，每 8 条输出确认一次。大输出和实时流优先使用显式 TCP 映射。随包 Bash 的管道排空计入时限，脚本主动 `exit 124` 仍保留退出码。

## 通用 TCP 映射

```text
geodomdesk-cli tunnel run --id DEVICE_ID --remote-port 22 -- ssh -o StrictHostKeyChecking=yes -o HostKeyAlias=TRUSTED_ALIAS -p "{port}" USER@127.0.0.1 hostname
geodomdesk-cli tunnel open --id DEVICE_ID --remote-host SERVICE_HOST --remote-port PORT
geodomdesk-cli tunnel list --id DEVICE_ID
geodomdesk-cli tunnel close --id DEVICE_ID --tunnel-id UUID
```

`run` 跟随本机前台工具退出并释放其映射。`open` 只监听发起端回环地址，默认选择空闲端口。保持 stdin 打开，在 `tunnel_ready` 中读取 `local_port` 和 `tunnel_id`。用 `{"op":"status"}` 查看，用 `{"op":"close"}` 或输入 EOF 释放。核对原 UUID、应用连接和端口已释放，保留手工与其他任务的映射。

`multiplexed=true` 表示使用 GeodomDesk 加密复用帧，最多 256 路。原始转发每条连接独立，最多 16 路，空闲预连接保留约 5 秒。认证连接的加密状态不保证后续原始数据加密。`application_verified=false` 时须由工具验证 TLS、SSH 等目标协议。`private_stream=true` 表示独立版内置 SSH 的数据流留在进程内。依赖半关闭的应用需单独验证适配。

列表和关闭仅管理同环境的 CLI 映射，按 UUID 向所有者核验。控制口连接最多等待 3 秒，客户端应答预算 1.5 秒，所有者处理单次请求预算 1 秒。已接受的关闭会继续执行，等监听、数据通道和注册记录释放后确认。应答超时时按原 UUID 复查，必要时只重发同一关闭请求。`already_closed` 表示注册已不存在或所有者已失效。所有者异常退出时不保证远端任务停止。

## 验证范围

回归覆盖两版帮助与选路、账号切换、审批、中断、主机密钥变化、Unicode、边界输出、真实应用握手、连接复用、重建和关闭。完整客户端需在相同用户和配置目录下核对 TCP 页面、CLI 状态、应用 EOF 和手工映射不受影响。平台包与真实授权环境的验收单独记录。
