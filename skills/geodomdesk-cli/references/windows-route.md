# Windows 入口和多跳核对

先确认谁是入口，谁是最终目标。已有可靠的连接信息时直接验证目标，免去重复采集。

```mermaid
flowchart LR
    Agent[发起端] -->|已授权的 TCP 隧道| A[入口 A]
    A -->|现有受管路径| B[网关 B]
    B -->|目标系统认证| C[目标 C]
    C -->|输出与退出码| Agent
```

| 操作 | 判断依据 |
| --- | --- |
| 入口 A | 完整设备 ID、平台和主机名。用 A 的身份检查转发权限。 |
| 中间网关 | 逐一核对管理员已配置的路径、授权范围和记录。任一跳缺失、发生环路或身份变化时停止。 |
| 目标 C | 校验目标服务身份和系统授权，首次只读核对执行主机和账号。仅在 C 执行目标任务。 |
| 复用与清理 | 路径、账号和权限一致才复用。断开时先判断命令是否可能执行。先退出目标会话，再逆序关闭自己建立的连接。 |

## 随技能提供的检查工具

在技能目录的 [scripts/windows](../scripts/windows/Test-GeodomDeskRoute.ps1) 下使用 Windows PowerShell 5.1 或 PowerShell 7。脚本遵循本机执行策略。只检查指定设备的已知服务，不自动调用原生终端。

```powershell
# 先只核对设备。独立版可加 -CliPath 指定可信的 geodomdesk-cli.exe 绝对路径。
.\Test-GeodomDeskRoute.ps1 -DeviceId $id -ExpectedName $entry
# 已确认该 Windows 入口有 SSH 服务且获准测试时，才加服务名。
.\Test-GeodomDeskRoute.ps1 -DeviceId $id -ExpectedName $entry -Service OpenSSH
```

`-Service` 只接受本机既有的 OpenSSH 或 WinRM-HTTPS 默认入口。看到 `tcp=connected` 后继续用已批准的应用验证身份。单跳 TCP 成功、相同的计算机名、运行中的服务都不能单独确认整条链路。

现场只有桌面时，可把同目录的两个文件复制到可写目录，双击 [GeodomDesk-Check.cmd](../scripts/windows/GeodomDesk-Check.cmd)。它显示本机服务状态，保存一个 15 分钟内有效的本地 JSON 报告。报告包括主机名、时间和四项服务状态，不含凭据。报告不会自动上传。它不启动远程服务，不承担转发。按需通过已有授权渠道取得报告。

```powershell
.\Test-GeodomDeskRoute.ps1 -Route $entry,$gateway,$target -Reports $report1,$report2,$report3
```

按主机名匹配报告，传入顺序不影响核对。查看每跳 `next_step`，`reports_complete` 只描述报告齐全程度。无已批准管理入口时停在该跳，说明缺失条件。旧客户端有 TCP 转发权限时可继续访问已批准的目标服务。清理本次报告，保留原有连接和服务。
