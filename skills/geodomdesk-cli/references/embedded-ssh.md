# SSH、账号和主机信任

- **选路。** 已确认 SSH 可用且要求走隧道时，选择 `--transport ssh`。独立版可在私有受管 TCP 隧道内直接执行。随包版的 Bash SSH 依赖发起端 OpenSSH。Windows 随包版按 [Windows PowerShell](windows-powershell.md) 建显式映射。需要流式传输、长任务或大输出时，使用 [显式 TCP 映射](tcp-tunnels.md)。
- **默认模式。** 当前两版的 `auto` 在 Bash 中选 SSH。独立版的 PowerShell 有 SSH 参数时也选 SSH。PowerShell 无 SSH 参数和未指定默认 Shell 的会话默认走原生终端。当前版本 SSH 失败不会换路，旧版以实测通道为准。需要走 TCP 隧道时显式指定 `--transport ssh` 或使用 `tunnel open`，检查实际通道、目标身份、退出码和输出。账号拒绝、主机密钥变化和执行状态未知时先定位原因。
- **账号。** 独立版用 `account login --user USER` 持久登录。`account logout` 清除并请求撤销独立 CLI 的登录令牌。桌面会话仍有效时，后续调用可以复用它。用 `account status --json` 核对账号来源。旧版缺少该命令时，仅在已获设备授权的情况下用 `probe --id DEVICE_ID` 核验。普通 `probe` 会发起终端认证，可能需要对端审批。连接命令用 `--account-user` 临时登录，退出时尝试撤销本次新令牌。独立版建连检查在进程内短暂复用，发送新会话命令和接纳新映射连接时仍复核。切换登录后新建连接。
- **同名账号。** 服务端支持多公司登录时，可用 `服务端约定的中文公司名：姓名` 指定公司。操作前核对当前身份。切换公司后重新选择该账号的设备并建立连接，不复用上一账号的凭据、会话或隧道。
- **目标 SSH。** 按需指定 `--ssh-user`、`--ssh-port`、`--ssh-identity`，或用 `--ask-ssh-password`。独立版的加密私钥使用无回显提示，非交互时由受控环境提供 `GEODOMDESK_SSH_KEY_PASSPHRASE`。随包版通过本机 OpenSSH 的密钥与 agent 机制解锁。GeodomDesk 账号、设备密码、SSH 密码和私钥口令分别核对。
- **主机信任。** CLI 默认在 `cli-ssh-known_hosts` 中查找自动生成的主机密钥别名。严格校验找不到匹配项时，先核对目标指纹或信任文件。首次核验时保留 `--ssh-host` 的原用法，省略和显式指定回环地址对应不同记录。
- **经 A 到 B。** 使用独立 CLI 内置 SSH 时，`--id` 和预期主机信息用于 A，显式指定 `--ssh-host B` 时同时传 `--ssh-user` 和 `--shell`。用已核验的 `--ssh-host-fingerprint` 或 `--ssh-known-hosts` 核对 B。密钥变化时先通过可信渠道复核。

独立版内部 SSH 隧道的 `private_stream: true` 表示数据流留在 CLI 进程内。结束 `session` 后，用 `tunnel list` 核对所属记录已释放。
