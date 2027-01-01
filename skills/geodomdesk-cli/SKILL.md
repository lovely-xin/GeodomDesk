---
name: geodomdesk-cli
description: "用 GeodomDesk 随包版或独立 CLI 在已授权设备上执行命令、传输文件、管理 TCP 隧道与中转。用独立 GeodomLink 管理互信、协作状态与本机映射。"
---

# GeodomDesk CLI

GeodomLink 使用同包 `geodomlink-cli`，按[协作指南](references/geodomlink.md)处理。以下步骤用于 GeodomDesk。

1. **核对目标。** 首次或换版本时查 `--version`、`--help`，区分[随包版和独立版](references/cli-discovery.md)。按用户指定的设备操作，目标不明时先确认。以 `--` 开头的 ID 用 `--id=VALUE` 传入，帮助中支持 `--query=TEXT` 时可用 `--query=VALUE` 查找。查找时用桌面或独立版已有登录执行 `device list --recent --online --json`，按需加 `--query` 和 `--limit`。重名或截断时扩大范围，核对完整 ID、平台和主机名，传入 `--expect-platform`、`--expect-hostname`。
2. **优先 TCP。** Windows、Linux 和中转都优先使用已授权的 TCP 隧道。已知服务可用时直接握手。单个工具用 `tunnel run`，多轮、文件或大输出用 `tunnel open`。支持时显式使用 `--transport ssh`。逐跳确认入口、网关和最终服务，见[TCP 与中转](references/tcp-tunnels.md)和[Windows](references/windows-powershell.md)。
3. **先查原因。** 条件不明时用 `doctor --remote-port` 和已有授权做最少的只读检查，分清转发权限、监听、握手与系统登录。确认 TCP 不可用且用户允许、终端另获授权后才选 `--transport terminal`。`--relay` 仅改变线路。CLI 确实无法完成且用户授权时才用电脑操作。
4. **分清身份。** [账号、设备和应用权限](references/embedded-ssh.md)分别核对。复用有效信任，只询问阻塞项。凭据用无回显提示或受控环境输入。等待审批时保留原请求。拒绝、主动断开、身份或密钥不符时停止。
5. **复用和恢复。** 同一目标、账号、权限和通道复用健康连接。关联步骤合成脚本，独立请求用 `session` 加唯一 ID。依[回执和故障阶段](references/session-recovery.md)处理。结果未知或输出断流时先只读核对，禁止盲目重放。
6. **验证并清理。** 核对应用握手、真实输出和退出码。先退出应用，再逆序释放本次拥有的通道。要等已接收的任务完成，关闭 stdin 并读完回执。`exit` 中断并退出，`close` 中断并保留进程，两者都会清空队列。显式隧道用 `{"op":"close"}` 或原 UUID 关闭。[核对清理结果](references/verification.md)，简报实际路径、目标和未确认事项。
