# GeodomDesk 独立 CLI

从发布页下载对应的压缩包和校验文件。先用校验文件核对压缩包的 SHA-256，再解压。包内的 `SHA256SUMS` 用于核对 CLI 程序和技能文件。

| 运行环境 | 压缩包后缀 | 校验文件后缀 | 在解压目录查看帮助 |
| --- | --- | --- | --- |
| Windows PowerShell | `.zip` | `.zip.sha256` | `.\geodomdesk-cli.exe --help` |
| Ubuntu | `.tar.gz` | `.tar.gz.sha256` | `./geodomdesk-cli --help` |

帮助中应同时出现 `embedded SSH over TCP` 和 `account login`。下文将程序名简写为 `geodomdesk-cli`。运行示例时请沿用表中的程序路径，以免误用已安装的随包版。

Ubuntu 的 TAR.GZ 包保留执行权限，运行库由系统提供。被控设备或中转设备继续使用已授权的 GeodomDesk 服务。独立的 GeodomLink 使用 `geodomlink-cli` 管理协作与本机状态映射，不执行远端命令。

Codex 用户可按包内 `skills/INSTALL.md` 安装 `skills/geodomdesk-cli`。

## 账号登录

直接输入姓名时优先验证极点智库，再按需验证极点科技。用 `智库：姓名` 或 `科技：姓名` 指定公司，原来的全称前缀也可用。

```text
geodomdesk-cli account login --user USER
geodomdesk-cli account status --json
geodomdesk-cli device list --recent --online --json
```

登录时在无回显提示中输入账号密码。CLI 将令牌加密保存在当前用户的配置目录，绑定当前账号服务。重新登录时会尝试撤销同一服务的旧令牌。

`account status --json` 的 `source` 显示当前登录来源，`cli` 表示独立登录，`desktop` 表示复用桌面登录。设备列表使用这份登录。终端和 TCP 隧道仅在确认与桌面账号一致时复用本地设备凭据。

临时换号时给连接命令加 `--account-user USER`。令牌只供当前进程使用，退出时请求撤销新签发的令牌，强制结束进程时依赖服务端过期策略。切换账号后请重新建立会话或映射。

## 执行命令

先从最近访问记录核对设备 ID、在线状态和设备身份。一次性执行用 `exec`，在同一目标上连续执行用 `session`。选择 `bash`、`powershell` 或 `pwsh`，脚本可用 `--command`、`--script FILE` 或 `--script -` 提供。

```text
geodomdesk-cli exec --id DEVICE_ID --expect-hostname HOSTNAME --transport ssh --ssh-user OS_USER --ssh-strict-host-key --shell bash --command hostname --json
geodomdesk-cli exec --id DEVICE_ID --expect-platform Windows --expect-hostname HOSTNAME --transport ssh --ssh-user OS_USER --ssh-strict-host-key --shell powershell --command hostname --json
```

上例使用严格校验。CLI 用设备 ID、可选的目标主机和端口生成主机密钥别名，默认在 `cli-ssh-known_hosts` 中查找。系统 OpenSSH 按主机名保存的记录无法直接匹配。首次[核验主机指纹](#中转到下游设备)时，保持原命令的 `--ssh-host` 写法。省略此选项和显式填入回环地址会生成不同的记录。

Windows、Linux 和经入口访问下游的任务都优先选择已授权的 TCP。条件不明时先用 `doctor --remote-port` 检查转发，分别核对服务监听、应用握手和目标身份。凭据被拒、主机密钥变化、目标不符或主动断开时停止。

`auto` 在 Bash 和带 SSH 参数的 PowerShell 请求中选择 SSH。省略 SSH 参数的 PowerShell 和未指定默认 Shell 的 `session` 默认选择原生终端。`--transport ssh` 明确要求 SSH。当前版本 SSH 失败后不会自动换路。先查明原因，确认 TCP 无法使用且有独立终端授权后才显式选择 `--transport terminal`。

CLI 优先复用独立 CLI 的账号登录和已保存的设备凭据。需要设备密码时加 `--ask-device-password`。SSH 服务按目标操作系统账号认证，支持 `--ssh-user USER`、`--ssh-identity FILE` 和 `--ask-ssh-password`。交互密码和私钥口令在建连前无回显输入，同一 CLI 进程会复用已读入的 SSH 凭据。自动化可通过进程环境传入对应凭据并加 `--non-interactive`。将账号密码、设备密码、目标 SSH 密码和私钥口令分别保管。

### Windows 无人登录

优先检查已获准的 SSH 或 WinRM 服务。确需原生管理员终端时另行核对授权。目标机需运行已安装的 GeodomDesk 服务，开放终端且允许密码访问。后台执行不会解锁桌面，执行身份可用 `whoami` 确认。

```text
geodomdesk-cli exec --id DEVICE_ID --transport terminal --admin-user ".\Administrator" --ask-device-password --command "whoami"
geodomdesk-cli exec --id DEVICE_ID --transport terminal --prelogin-user "DOMAIN\Admin" --non-interactive --json --command "whoami"
```

第一条直接验证管理员，适合确认无人登录的设备。第二条先尝试普通终端，仅在设备明确报告无人登录时重新认证一次。两次连接必须属于同一账号和设备。成功切换后 JSON 中的 `connection.windows_prelogin` 为 `true`。已登录时不会读取管理员密码。

交互式 PowerShell 命令可在提示时输入管理员账号和密码，账号留空取消。自动化通过受控环境提供 `GEODOMDESK_ADMIN_PASSWORD` 和未保存的 `GEODOMDESK_DEVICE_PASSWORD`。长会话需要管理员时直接使用 `session --admin-user USER`。SSH 和 TCP 隧道沿用各自的认证方式。

账号名、目标名和文件名以 `--` 开头或等于 `-h` 时，请使用等号传值，例如 `--script=--check.ps1`。`--command` 后一项始终作为命令原文传入。为让调用方读到参数错误，建议把 `--json --non-interactive` 放在 `exec` 之后、命令内容之前。

## 查找设备和验证 TCP 链路

```text
geodomdesk-cli device list --recent --online --limit 5 --json
geodomdesk-cli doctor --id DEVICE_ID --remote-port 22 --expect-hostname HOSTNAME --pretty
geodomdesk-cli tunnel run --id DEVICE_ID --remote-port 22 --expect-hostname HOSTNAME -- ssh -o StrictHostKeyChecking=yes -o HostKeyAlias=TRUSTED_ALIAS -p "{port}" OS_USER@127.0.0.1
```

`device list` 优先读取当前账号的云端最近访问。仅在能确认归属的情况下使用桌面缓存，认证被拒绝时直接报错。旧服务端不支持云端列表时，不同令牌还要验证账号归属。服务故障时不同令牌不保证能复用缓存。`--query TEXT` 匹配设备 ID、别名、主机名或平台，忽略大小写，数字 ID 可带空格。以 `--` 开头的 ID 用 `--query=--desk01` 查找，数量可写为 `--limit=5`。`--online` 仅保留本次确认在线的设备，`--limit N` 在筛选后按最近访问顺序最多返回 N 台。连接前核对设备 ID、平台、主机名和授权。

列表返回 `origin`（`cloud` 或 `desktop_cache`）和实际返回量 `count`。`truncated=true` 表示还有匹配项或仍有部分候选未经在线检查。需要唯一目标时取消数量限制并核对完整 ID。

`doctor` 省略 `--remote-port` 时检查终端能力。指定端口时检查转发连接，返回阶段、实际链路和下一步。`application_verified=false` 表示仍需用相应工具核验目标应用。认证通道的加密状态不能证明后续原始转发已加密。`tunnel run` 在本机启动指定程序，并在该程序结束时回收该映射。支持完整参数 `{port}`、`{address}` 以及 `GEODOMDESK_TUNNEL_PORT`。随包版也可用此流程对接系统 OpenSSH、WinRM 或其他 TCP 工具。

## 恢复长会话与查看实时输出

- Linux 有 SSH 和 tmux 时，用上面的命令打开隧道，在远端执行 `tmux new-session -A -s NAME`。用 `Ctrl+b d` 挂起后，重建隧道即可用 `tmux attach -t NAME` 恢复。用 `tmux list-sessions` 查看，用 `tmux kill-session -t NAME` 结束本次会话。
- Windows 已启用 WinRM 时，经隧道连接预先配置的 WinRM 端点，按现有证书及账号策略认证。用 `Disconnect-PSSession` 保留会话，重连后用 `Connect-PSSession` 或 `Receive-PSSession` 恢复，完成后用 `Remove-PSSession` 删除。
- 实时输出由 `tunnel run` 启动的工具直接传出，可分别处理 stdout、stderr 和退出码。需要结构化结果时用 `exec --json`，多条短命令可复用 `session`。

## 中转到下游设备

`--id` 选择已授权的 GeodomDesk 中转设备，`--ssh-host` 和 `--ssh-port` 选择中转设备能够访问的下游 SSH 服务。中转设备负责 TCP 转发，下游服务负责操作系统账号认证和执行。命令的 `--expect-hostname` 和 `--expect-platform` 校验中转设备，SSH 主机密钥校验下游设备。

```text
geodomdesk-cli exec --id RELAY_DEVICE_ID --expect-hostname RELAY_HOSTNAME --transport ssh --ssh-host DESTINATION --ssh-port 22 --ssh-user OS_USER --ssh-host-fingerprint SHA256:TRUSTED_FINGERPRINT --ssh-identity KEY_FILE --shell bash --command 'hostname' --json
```

首次使用下游设备时，从管理员取得主机指纹并传给 `--ssh-host-fingerprint`，或提供已经配置的 `--ssh-known-hosts`。后续会话复用按中转设备、目的地址和端口保存的主机密钥。已有匹配记录时可以使用只读信任文件。首次保存新密钥时使用可写的信任目录。主机更换密钥时，先通过可信渠道核实新指纹。独立 CLI 可用 `--ssh-host-fingerprint` 验证本次连接。要让后续连接默认信任新密钥，更新信任记录。

## 常驻会话和回收

```text
geodomdesk-cli session --id DEVICE_ID --transport ssh --ssh-user OS_USER --ssh-strict-host-key --shell powershell --expect-platform Windows --expect-hostname HOSTNAME --non-interactive
```

保持同一进程的标准输入打开，收到 `ready` 后逐条发送 JSON，每次等到对应结果再继续。会话逐条执行并返回 JSON，`stdout` 和 `stderr` 为 Base64。

等待对端审批时保留原请求，避免同时再开连接。Windows 被控端会显示新申请，已授权的终端可以在任务栏运行。对端拒绝或主动断开后停止重连。

```json
{"id":"first","script":"hostname"}
{"id":"check","op":"status"}
{"id":"identity","script":"whoami"}
{"id":"exit","op":"exit"}
```

每行发送一个 JSON 对象，使用唯一的 `id`。支持带 UTF-8 BOM 的输入。字段名或类型错误时，`invalid_request` 会带回可确认的 `id`。收到 `duplicate_id` 时继续等原请求的结果。语法残缺或编号不明确时，回执可能没有 `id`。

健康连接优先复用。每条新命令发出前都会重新校验 GeodomDesk 账号。`connection: "fresh"` 或 `op: "reconnect"` 重新建立连接。启动时可用 Ctrl+C 退出凭据输入。收到 `ready` 后，`op: "cancel"` 或 `op: "close"` 可中断本地等待并释放连接，保留进程。无法据此确认远端进程已停。结果为 `execution_state: "unknown"`、输出断流或回执缺失时，先只读核对远端状态，禁止直接重放。`exit` 中断并退出，关闭 stdin 则等待已接受的队列处理完毕。恢复步骤见随包的 `skills/geodomdesk-cli/references/session-recovery.md`。

`tunnel list` 列出当前用户的 CLI 隧道，包括内置 SSH 使用的隧道。加 `--id DEVICE_ID` 可限定设备。查询和关闭时都不能给 `--id` 传空值。以两个连字符开头的设备号用等号传入，如 `--id=--desk01`。`private_stream: true` 表示 SSH 流只在 CLI 进程内使用。访问 HTTP、HTTPS、RDP 等已知服务时，使用 `tunnel open` 管理本地 TCP 端口，并用服务实际握手核验。独立 CLI 会在建立映射和接受新数据连接时核验账号。`tunnel close --id DEVICE_ID --tunnel-id UUID` 在释放监听端口和数据连接后返回关闭确认。

## 退出登录

执行 `geodomdesk-cli account logout` 清除独立登录，并检查服务端是否确认撤销。若桌面客户端仍已登录，后续命令会复用该账号。需要一并退出时，请在桌面客户端注销。

## 构建

在本仓库的 `source/` 目录中按平台安装原生库依赖，使用 Rust 1.89.0 构建。`embedded-ssh` 启用独立 CLI 的内置 SSH 和账号命令。GitHub 的 `Build standalone GeodomDesk CLI` 工作流会在 Windows 和 Ubuntu 上运行测试，解压并核验生成的包。主分支构建通过后发布带 `cli-v` 标签的独立 CLI。

```text
cd source
cargo +1.89.0 test --locked --release --features embedded-ssh --lib terminal_exec::
cargo +1.89.0 test --locked --release --features embedded-ssh --lib port_forward::
cargo +1.89.0 build --locked --release --features embedded-ssh --bin geodomdesk-cli
```
