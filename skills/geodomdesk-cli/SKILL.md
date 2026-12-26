---
name: geodomdesk-cli
description: "使用 GeodomDesk CLI 操作已授权的设备。区分随包版和独立版，优先经 TCP 隧道执行命令、传输文件或经中转设备访问服务，核对结果并释放连接。使用独立 GeodomLink 时管理互信设备、协作状态与本机映射。"
---

# GeodomDesk CLI

独立 GeodomLink 按[协作指南](references/geodomlink.md)操作。单独使用时直接调用该程序包中的 `geodomlink-cli`。以下流程用于 GeodomDesk。

1. **确定目标。** 用 `--version`、`--help` 区分随包版和独立版，能力不变时复用结果。按用户指定的设备操作。未指定时从获准的在线设备选取，用 `device list --recent --online --json` 按需加 `--query` 和 `--limit`。核对完整 ID、平台和主机名，传入 `--expect-platform`、`--expect-hostname`。重名或 `truncated=true` 时扩大结果范围。缓存只作候选。
2. **先选 TCP。** Windows、Linux 和中转优先使用 TCP 隧道。已知服务可用时直接握手。单个程序用 `tunnel run`，多轮、文件和大输出用 `tunnel open` 配合原生工具。支持内置 SSH 的版本可用 `--transport ssh`。跨机器时分别确认入口设备、每个受管网关与最终执行主机，见[TCP 隧道和中转](references/tcp-tunnels.md)。
3. **先诊断再回落。** 入口不明时，用已有授权做最少的只读检查。用 `doctor --remote-port` 定位 TCP 故障，核对转发权限、地址、监听和协议。确认 TCP 不可用且回落获准后才改用 `--transport terminal`。用户指定不用原生终端时保持禁用。`--relay` 只改变 GeodomDesk 连接线路。CLI 确实无法完成且用户授权时才用电脑操作。
4. **分清权限。** 区分 GeodomDesk 登录、设备授权、转发权限和目标系统登录。优先复用有效信任，只询问当前阻塞项。密码通过无回显提示或受控凭据环境输入。等待审批时保留原请求。出现拒绝、主动断开、目标或主机密钥不符时停止。
5. **合并多轮操作。** 同一目标、账号、权限和路径下复用健康连接。有关联的步骤合成一次 `--script`，独立请求用 `session` 加唯一 ID。出错时按[会话恢复规则](references/session-recovery.md)区分等待、修正、重试和核对。执行结果未知时先只读核对，禁止盲目重放。
6. **验证并回收。** 以目标应用握手、真实输出和退出码确认结果。先退出应用，再按逆序关闭本次拥有的通道。`session` 用 `{"op":"exit"}` 或 stdin EOF 退出，`close` 仅断开。显式隧道用 `{"op":"close"}` 或本次 UUID 关闭，核对列表和端口。报告实际路径、目标、断点和清理结果。

## 按需查阅

- [CLI 发现和版本区别](references/cli-discovery.md)
- [SSH、账号和主机信任](references/embedded-ssh.md)
- [TCP 隧道、原生工具和中转](references/tcp-tunnels.md)
- [Windows PowerShell、WinRM 和无人登录时的管理员认证](references/windows-powershell.md)
- [会话控制和故障恢复](references/session-recovery.md)
- [实测和清理验证](references/verification.md)
