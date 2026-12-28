# Windows PowerShell 和 WinRM

1. **优先 TCP 隧道。** 已确认 OpenSSH 或 WinRM 已启用时，从发起端选择可用路径。独立 CLI 可用 `--transport ssh --shell powershell` 或 `pwsh`。随包 CLI 用 `tunnel run` 或 `tunnel open` 映射 SSH 端口，再用本机 OpenSSH。WinRM 使用显式映射和 PowerShell Remoting。脚本较长、大输出或传文件时优先使用显式映射和原生工具。
2. **先查明失败。** 条件不明时，用已授权的其他方式只读检查 `Get-Service sshd,WinRM`、`Get-NetTCPConnection -State Listen` 或 `winrm enumerate winrm/config/listener`，核对实际地址、端口、转发权限和认证。旧系统可用已有工具查看监听。凭据不足时，仅询问缺少的凭据或权限。
3. **确认无法建立隧道才回落。** 目标确实没有可用的 SSH/WinRM 服务或转发不可用，且 GeodomDesk 终端独立获授权时，用 `--transport terminal --shell powershell`。必须使用 `--admin-user` 完成 GeodomDesk 管理员终端认证时，选择其专用终端协议。通过 SSH 或 WinRM 的权限由相应目标账号决定。

```text
geodomdesk-cli exec --id DEVICE_ID --expect-platform Windows --expect-hostname HOSTNAME --transport ssh --ssh-user OS_USER --ssh-strict-host-key --shell powershell --command hostname --json
```

上例适用于支持 PowerShell over SSH 的独立 CLI，目标需开放 SSH 且已有可信主机记录。显式映射后用本机 OpenSSH 时，预先核对目标主机密钥，用 `HostKeyAlias` 关联实际目标。复杂脚本优先使用 `--script PATH` 或工具支持的标准输入。

WinRM 映射目标实际监听端口，确认认证和主机身份。回环端口可连之后，仍需满足 HTTPS 证书名称或 Kerberos SPN 的要求，并实际建立 PowerShell 会话。先 `Remove-PSSession`，再关闭外层隧道。

## Windows 无人登录

已确认需要 GeodomDesk 终端时，先核对目标服务已安装并运行、允许终端和密码访问，以及当前任务获准使用管理员。随包版和独立版都以本机 `--help` 为准。

- 已允许在无人登录时切换管理员的单次命令可用 `--prelogin-user USER`。先连接普通终端，仅在无人登录时重新认证一次。JSON 结果中 `connection.windows_prelogin` 为 `true` 表示本次使用了后台管理员认证。
- 已确定需要管理员或使用长会话时，直接用 `--admin-user USER`。旧版显式写 `--shell powershell` 和 `.\用户名` 或 `域名\用户名`。两个管理员参数互斥，仅用于原生终端。
- 设备密码与 Windows 密码分开验证。使用无回显提示，自动化时通过受控环境注入 `GEODOMDESK_ADMIN_PASSWORD` 和所需的设备凭据。缺少凭据时按需询问，认证被拒绝或目标身份变化时停止。

```text
geodomdesk-cli exec --id DEVICE_ID --expect-platform Windows --expect-hostname HOSTNAME --transport terminal --prelogin-user USER --command whoami
```

先用 `whoami` 确认执行身份。服务可能以 `SYSTEM` 身份执行，不会解锁桌面。不要假定能访问交互用户的配置和映射盘。
