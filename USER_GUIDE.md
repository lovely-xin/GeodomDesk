# GeodomDesk 使用说明

## 安装

从[官网下载页](https://www.qcjcpt.com/downloads/geodomdesk/)选择匹配的安装包。客户端已配置连接服务、公钥和更新通道，普通用户无需填写服务器参数。

| 系统 | 选择 |
| --- | --- |
| Windows 10、11 或 Windows Server 2016 及以上，x64 | Windows 标准版，随主线更新 |
| Windows 7 SP1、8、8.1 或 Windows Server 2008 R2 至 2012 R2，x64 | Windows 旧系统兼容版 1.5.3-r14101，独立归档，已停止自动更新 |
| Ubuntu amd64 | Ubuntu 安装包，见[桌面权限](#ubuntu) |
| Android 5.1 及以上，ARM64 | Android 安装包，见[被控权限](#android-被控权限) |

Windows 标准版安装后，可在更新提示中查看变更并确认校验和安装。Windows 便携版、Ubuntu 和 Android 会打开下载页，按系统提示安装对应软件包。升级前请保存工作，重启服务会中断连接。

“稍后再说”只关闭当前提示。“此版本不再提醒”关闭本机对该版本的提醒，仍可手动检查更新。两项操作都不影响后台自动更新。Windows 安装版默认开启自动更新，可在“设置 → 常规 → 其他”中关闭。

Windows 标准版首次安装时可选目录，覆盖安装沿用原目录。使用 EXE 时，临时目录和安装目录所在的分区都要支持文件权限，例如 NTFS。若要更换位置，请先备份安装目录中的个人文件，再卸载并重新安装。MSI 安装请继续使用 MSI 升级。

用 EXE 覆盖安装或更新时，安装程序会先准备好文件，再停止正在运行的服务。如果新版服务启动失败，会尝试恢复旧文件并重启原服务。若提示回滚未完成，请保留安装目录下的 `.geodomdesk-update`，暂停重试，交由管理员核对被占用或改动的文件。该目录可能包含恢复所需的原文件。

批量部署 EXE 版时，`--update` 只更新程序。要同时调整打印机或防火墙，请用覆盖安装命令，例如 `--silent-install printer=1 FIREWALLRULES=1`。这两个选项可单独指定，`1` 启用，`0` 停用，省略则保留原值。覆盖安装保留已有快捷方式，原本停止的服务仍保持停止。

两种命令都要等待安装包退出。退出码非零时，先确认已装版本和服务状态，再检查安装日志。打印机或防火墙设置失败时，主程序可能已经更新。

## 第一次连接

1. 双方打开客户端。若提示登录，先完成账号验证。被控端确认本机已就绪，将设备 ID 告知获准连接的人。
2. 在控制端输入对方的设备 ID，选择所需的连接方式。请先核对目标，尤其是同名设备和刚更换 ID 的设备。
3. 被控端核对申请人、设备 ID 和连接类型后接受，或由控制端按提示输入该设备的远程访问密码。客户端没有预设的统一访问密码。账号密码用于登录，设备密码用于连接。
4. 结束时断开当前会话。被控端也可从连接管理器选择对应连接并断开。独立的终端和 TCP 隧道需单独检查和关闭。

### 选择公司

若服务端启用了双公司登录，可直接输入姓名和密码。先验证极点智库，再按需验证极点科技。两边的姓名和密码都相同时，默认登录极点智库。

使用 `智库：张三` 或 `科技：张三` 只验证指定公司。英文冒号和公司全称前缀也可用。登录后显示“张三（智库）”或“张三（科技）”。CLI 的 `--account-user` 和独立版 `account login --user` 使用相同写法。切换公司前退出当前账号，再用公司前缀登录。

<a id="data-and-permissions"></a>
## 数据与权限

屏幕、键鼠、剪贴板、文件和打印等权限由被控端控制。只向可信的人开放所需功能。客户端会在本机保存设备记录、个人设置和登录状态。服务端按配置管理账号验证与连接记录。分享截图或日志前先移除设备资料、密码和令牌。

### 最近访问与地址簿

- 两家公司的设备归属、地址簿、最近访问和已保存的设备凭据各自独立。登录支持同步的服务后，设备记录、连接偏好和已保存的访问凭据可在同一账号下同步。
- 本机在自己的最近访问和收藏列表中隐藏，其他设备仍能看到相应记录。删除最近访问不会删除手动添加的地址簿条目。只需移除设备凭据时，在设备菜单中选择“清除已保存的密码”。
- 同步中断时先保留现有记录。离线移除设备或清除密码后，联网并确认已同步。若出现本地保存失败或退出失败提示，按提示重试。若只完成本机退出，服务器上的会话可能仍然有效。

### 导入 RustDesk 设备记录

Windows 和 Ubuntu 的新配置首次启动时，会从同一系统用户的 RustDesk 导入服务器公钥匹配的设备记录、收藏、备注及已保存的连接密码。也可在“设置 → 常规 → 数据迁移”手动导入。

已有记录只补齐空的连接密码，保留其他字段和已有密码。主动清除的密码需重新输入并选择记住。导入会跳过缺失或不匹配公钥的记录和无法解密的密码。本机无人值守密码、服务器设置、登录令牌和信任凭据不会导入。迁移时保留本机损坏的记录，计入“跳过”。如果无法写入迁移状态，先检查配置目录的权限和可用空间，再重启。中断的迁移只在原设备目录下继续，收藏保存后才标记完成。

### 更改和恢复 ID

桌面端打开“设置 → 安全 → ID”。“更改 ID”用于指定自定义 ID，“恢复”用于切回本机自动分配的默认 ID。确认目标 ID 后，服务器会检查是否可用。已被占用时不会切换。原密码和个人设置保留，后续连接请使用新 ID。

## 文件传输

从设备菜单选择“传输文件”，核对两侧目录和传输方向。上传时对方接收文件，下载时本机接收文件。建议双方都更新，旧版接收端可能把同名的 `.download` 文件当作临时文件。

目标已有文件或需要重新开始中断的传输时，先核对文件名再决定是否覆盖。要保留两个版本，可跳过该项，改用其他目录。普通目录支持断点续传时，请保留未完成的文件及其配套信息。接收到 Android 系统文档选择器选定的目录时，中断后需要重传。从这类目录发送时，若无法续传，请重新发送。

## 截取远端画面

在桌面端连接支持截屏的设备后，从远控工具栏选择“控制操作 → 截屏”。选择“另存为”可将 PNG 图片保存到本机，也可选择“复制到剪贴板”。写入失败时，可直接换一个文件夹重试。

多屏合并显示时，请先切换到单个屏幕。若所选屏幕已不可用，请重新选择屏幕后再截屏。若提示更换编解码器，可在“显示设置 → 编解码”中选择其他可用选项。

## 各平台设置

<a id="ubuntu"></a>
### Ubuntu 桌面权限

在需要被控的用户桌面会话中启动客户端，允许屏幕共享和远程输入。X11 与 Wayland 在登录界面和捕获权限上有差异。当前会话不支持捕获或控制时，可登录 Ubuntu on Xorg 后重试。

### Android 被控权限

打开“共享屏幕”，点“启动服务”，按系统提示允许录屏。要让对方操作手机，请开启“输入控制”并在系统无障碍设置中启用 GeodomDesk。点击、拖动等手势需要 Android 7.0 及以上。音频录制和语音通话需要 Android 11 及以上。

锁屏、重启或从系统面板停止录屏后，先查看“共享屏幕”。如果服务仍在运行且“屏幕录制”已关闭，请打开它并确认系统授权。此操作不会中断文件传输。需要结束所有传入连接时点“停止服务”。从最近任务中划掉应用只会关闭本机发起的连接。

如需开机启动，请打开“设置 → 增强功能 → 开机自启动”，按提示取消电池优化限制并允许悬浮窗。部分手机还需在系统设置中允许自启动和后台运行。重启后，系统可能要求再次确认录屏。

### Windows 远程桌面（RDP）

在设备菜单选择 RDP，默认连接对端的 3389 端口。服务使用其他端口时先打开 RDP 设置修改。连接建立后，在 Windows 远程桌面窗口输入目标系统的账号和密码。GeodomDesk 不再代填旧版保存的 RDP 凭据，也不会改写 Windows 凭据管理器中的其他连接。

### Windows 打印

打印机传出功能需要 Windows 10 或更高版本。安装客户端后，在支持的 Windows 系统中打开“设置 → 打印机”安装组件。收到任务后选择默认打印机、指定打印机或忽略。仅在确认设备和文档来源可信时开启自动打印。

## 常见问题

| 现象 | 处理 |
| --- | --- |
| 提示登录或设备列表不符合预期 | 核对当前公司和账号。网络恢复后刷新列表，查询失败时显示的可能是上次结果。 |
| 连接一直等待 | 确认对端在线且能看到审批申请。等待期间保留原连接。若对方拒绝，请先与对方确认。 |
| 可以看画面，不能操作 | 先关闭控制端的“浏览模式”。打开“显示我的光标”会启用此模式。再检查被控端键鼠权限、Android 无障碍服务或 Ubuntu 桌面会话。 |
| 画面拖延、模糊或黑屏 | 打开“显示质量监测”，核对帧率和限制原因。先尝试原始比例或调低画质。Ubuntu 驱动异常时可尝试“始终使用软件渲染”，详见[性能与诊断](docs/video-performance.md)。 |

新配置默认关闭 TCP 打洞，可在设置中手动开启。TCP 中继仍可使用。

## 命令行远程终端

### 选择工具和通道

Windows 和 Ubuntu 安装包都带 `geodomdesk-cli`。随包版要与主程序放在一起。独立版另行解压，`--help` 中有 `embedded SSH over TCP` 和 `account login`。GeodomLink 是单独的协作工具，使用 `geodomlink-cli` 管理互信和本机状态映射，不执行远端脚本。

查询最近访问前，先在同一系统用户下登录桌面客户端，或使用独立版的 `account login`。核对授权和完整设备 ID。Windows、Linux 和经入口设备访问下游服务时，优先使用已授权的 TCP 隧道。已知服务可用时直接验证应用连接。条件不明时分别检查发起端、入口设备、转发权限、服务地址和端口。下例假设已有可信的 SSH 主机记录。

```text
geodomdesk-cli device list --recent --online --json
geodomdesk-cli doctor --id DEVICE_ID --expect-hostname HOST --remote-port 22 --pretty
geodomdesk-cli tunnel run --id DEVICE_ID --expect-hostname HOST --remote-port 22 -- ssh -o StrictHostKeyChecking=yes -o HostKeyAlias=TRUSTED_ALIAS -p "{port}" OS_USER@127.0.0.1 hostname
```

`doctor --remote-port` 只检查 TCP 转发。仍需验证应用身份与实际结果。经 A 到 B 时，`--id`、`--expect-platform`、`--expect-hostname` 核对 A，`--remote-host` 或 `--ssh-host` 选择 B，向 B 核验主机密钥或证书。`--relay` 只改变到 A 的线路。

| 用途 | 随包版 | 独立版 |
| --- | --- | --- |
| Bash 经 SSH | 本机 OpenSSH 加回环映射 | 内置 SSH 加进程内通道 |
| PowerShell 经 TCP | `tunnel run` 或 `tunnel open` 配合本机 OpenSSH 或已启用的 WinRM | 还可指定 `--transport ssh --shell powershell` 或 `pwsh` |
| 账号 | 同环境的桌面登录，连接命令也可用 `--account-user USER` 单次登录 | 还支持 `account login/status/logout`。优先使用独立登录 |

默认 `auto` 在两版的 Bash 命令中选择 SSH。独立版的 PowerShell 指定 SSH 参数时也选择 SSH。PowerShell 无 SSH 参数、未选默认 Shell 的 `session` 和普通 `probe` 默认走原生终端。需要 TCP 时显式选择 SSH 或隧道。当前版本 SSH 失败后不会自动换路。先查明原因，确认 TCP 不可用且获独立授权后，才另行选择 `--transport terminal`。凭据被拒、主机密钥变化、身份不符或对端主动断开时停止。

### 执行脚本

下例第一条适用于两版，第二条使用独立版。目标设备应允许 TCP 转发，目标服务应已配置 SSH。SSH 用户、设备密码与 GeodomDesk 账号分别验证。无回显输入可用 `--ask-ssh-password`、`--ask-device-password`，密钥文件用 `--ssh-identity`。自动化时使用受控环境和 `--non-interactive`。

下面的 `--ssh-strict-host-key` 要求已有与设备别名匹配的主机密钥。`exec` 默认查 `cli-ssh-known_hosts`，系统 OpenSSH 按主机名保存的记录无法直接匹配。独立版首次连接可用[管理员提供的主机指纹](docs/standalone-cli.md#中转到下游设备)核验目标。

```text
geodomdesk-cli exec --id DEVICE_ID --expect-platform Linux --expect-hostname HOST --transport ssh --ssh-user OS_USER --ssh-strict-host-key --shell bash --script check.sh --json
geodomdesk-cli exec --id DEVICE_ID --expect-platform Windows --expect-hostname HOST --transport ssh --ssh-user OS_USER --ssh-strict-host-key --shell powershell --script check.ps1 --json
```

`--command TEXT`、`--script FILE` 和 `--script -` 任选一项。脚本用 UTF-8，最多 64 KiB。`--timeout` 默认 15 秒，`--connect-timeout` 默认 60 秒，两者范围均为 1 到 300 秒。新协议每路输出最多 256 KiB，旧终端合并输出最多 256 KiB。大输出、文件传输和流式处理用显式映射和原生工具。

### 会话复用和回收

连续操作可将 `exec` 换为 `session`，去掉脚本参数与 `--json`。保持标准输入打开，读到 `ready` 后逐行发送 JSON，等到对应结果再继续。每条脚本独立运行，需要共享目录和变量的步骤写在同一脚本中。

```jsonl
{"id":"host","script":"hostname"}
{"id":"identity","script":"whoami"}
{"id":"done","op":"exit"}
```

`status` 查询本地状态，`"connection":"fresh"` 为该条新请求重建连接。`cancel` 和 `close` 中断当前等待并清空队列，进程仍可接收新请求。`reconnect` 还会立即重建连接。`exit` 直接结束，关闭标准输入会等待已接受的请求处理完毕。取消只能确认本地操作。收到 `unknown`、中断或缺失回执时先只读核对远端状态，切勿重放可能已生效的操作。对 `finished` 仍要查 `ok`、`exit_code` 和 Base64 解码后的输出。

需要复用显式隧道时用 `tunnel open --id DEVICE_ID --remote-port PORT`。保持输入打开，根据 `tunnel_ready` 的端口完成应用握手。退出应用后发送 `{"op":"close"}` 或用 `tunnel close --id DEVICE_ID --tunnel-id UUID` 关闭本次映射，核对 `tunnel list` 和本地端口。手工映射保持独立。

`tunnel list` 省略 `--id` 时列出当前用户的全部 CLI 隧道。`tunnel close` 省略它时按隧道 UUID 关闭。传入 `--id` 时须提供非空设备号。以两个连字符开头的设备号用等号传入，如 `--id=--desk01`。

### Windows 被控端

新权限申请会弹到前台。核对申请人、设备 ID 和连接类型，再选择「接受」或「取消」。已授权终端共用一个任务栏窗口。要终止一路，从任务栏或托盘打开「连接管理器」，选中对应标签并点击「断开连接」。

若确需原生终端，且获准在无人登录时使用管理员身份，目标需安装并运行服务、开启终端和密码访问。`exec --transport terminal --prelogin-user USER` 先尝试普通终端，仅在明确无人登录时再验证管理员。`--admin-user USER` 直接申请管理员终端。两者互斥，需设备密码和 Windows 管理员密码，不会解锁桌面。设备验证失败时不要切换管理员。

更多参数见 [CLI 连接与故障恢复](docs/cli-reliability.md)和[独立 CLI 使用说明](docs/standalone-cli.md)。

## 源代码与许可

GeodomDesk 基于 RustDesk 开发。定制源码和构建流程见[项目说明](README.md)，许可全文见 [LICENSE](LICENSE)。
