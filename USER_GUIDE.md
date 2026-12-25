# GeodomDesk 使用说明

GeodomDesk 基于 RustDesk 定制。连接服务和更新通道由安装包固定配置，普通使用无需填写服务器、公钥或管理员 API 令牌。

Windows 10 / 11 与 Windows Server 2016+ x64 使用 **Windows 标准版**（随主线持续更新）。Win7 SP1 / Win8 / 8.1 / Windows Server 2008 R2–2012 R2 x64 请下载已停止自动更新的独立归档 **Windows 旧系统兼容版**。远程脚本选择 Windows PowerShell，TCP 隧道按目标端的服务地址和端口配置。

## 连接与账号

启动客户端后，使用设备 ID 发起连接。被控端需要按其权限设置确认连接，或由控制端输入被控端的远程访问密码。客户端不预置统一访问密码。

服务端开启双公司登录后，直接输入姓名和密码。先验证极点智库，再按需验证极点科技。两边的姓名和密码都相同时，默认登录极点智库。

输入 `智库：张三` 或 `科技：张三` 只验证指定公司。英文冒号和原来的全称前缀也可用。登录后显示“张三（智库）”或“张三（科技）”。CLI 的 `--account-user` 和独立版 `account login --user` 使用相同写法。

两家公司的设备归属、地址簿、最近访问和保存的设备凭据各自独立。切换公司时先退出当前账号，再用公司前缀登录。登录状态由客户端管理。请勿分享会话令牌或把它当作远程访问密码。

## 命令行远程终端

在 Windows 被控端，新权限申请会弹到前台。核对申请人、设备 ID 和连接类型，再选择「接受」或「取消」。处理一条后，面板会转到下一条待确认的申请。

已授权的终端共用一个任务栏窗口。最小化后仍可执行命令。要终止其中一路，从任务栏或托盘打开「连接管理器」，选中对应标签并点击「断开连接」。

Windows 安装目录和 Ubuntu 安装包都提供 `geodomdesk-cli`。按所选通道开启目标终端或 TCP 转发权限后，用设备 ID 执行脚本。

```text
geodomdesk-cli exec --id DEVICE_ID --shell bash --script check.sh
geodomdesk-cli.exe exec --id DEVICE_ID --shell powershell --script check.ps1
geodomdesk-cli.exe exec --id DEVICE_ID --shell pwsh --script check.ps1 --admin-user "DOMAIN\Administrator" --ask-device-password
geodomdesk-cli.exe exec --id DEVICE_ID --prelogin-user Administrator --command "whoami"
```

新版 `exec --shell bash` 和 `session --shell bash` 默认通过 CLI 管理的 TCP 中继使用 SSH，目标需开启 SSH 服务并允许 TCP 转发，发起端需有 OpenSSH Client。SSH 用户默认取目标 username，可用 `--ssh-user LOGIN` 指定；跳板机中继场景可用 `--ssh-host HOST` 指定远端 SSH 主机（默认 `127.0.0.1`）；密码用 `--ask-ssh-password` 无回显输入或受控环境提供 `GEODOMDESK_SSH_PASSWORD`，私钥用 `--ssh-identity PATH`。这些凭据与 GeodomDesk 账号、设备密码分别验证。

`--transport terminal` 显式使用原终端方式；SSH 启动失败不自动降级或重放。Windows PowerShell/pwsh 保持终端方式；没有指定默认 Shell 的 session 也保持终端方式，以支持逐条选择 Shell。

根据目标系统选用 Bash、Windows PowerShell 或 PowerShell 7。`--script -` 从标准输入读取脚本，`--relay` 指定中继，`--timeout` 设置远端执行时限（默认 15 秒）。`exec --help` 显示完整参数。新协议分别返回标准输出和错误输出，进程返回远端退出码。

- GeodomDesk 账号默认沿用发起端的登录状态。无界面时可用 `--account-user` 登录，令牌仅供本次调用使用。账号若需要二次验证，请先在客户端完成登录。
- 设备密码默认沿用已保存的连接密码。可用 `--ask-device-password` 无回显输入，或者设置 `GEODOMDESK_DEVICE_PASSWORD`。目标设备要求二次验证时，使用 `GEODOMDESK_DEVICE_CODE` 提供当次验证码。
- Windows 开机停在登录界面时，已安装并运行 GeodomDesk 服务、已开放终端且允许密码访问的设备可直接执行命令。需要设备密码和目标机 Windows 管理员密码。命令在后台服务中执行，不会解锁桌面。
- 用 `--admin-user USER` 直接验证管理员。用 `--prelogin-user USER` 先尝试连接普通终端，仅在系统报告无人登录时验证管理员。两种参数用于 `exec` 时默认选择 Windows PowerShell。账号可填本机用户名、`.\用户名` 或 `域名\用户名`。
- 交互式 PowerShell 命令遇到无人登录时会询问管理员账号，按回车可取消。JSON 输出、重定向、从标准输入读脚本或非交互运行时请显式选择参数。设备验证失败不会触发管理员登录。
- 自动化可使用 `--non-interactive`，由运行环境注入 `GEODOMDESK_ACCOUNT_PASSWORD` 和 `GEODOMDESK_ADMIN_PASSWORD` 等对应凭据。脚本从标准输入读取时，凭据仍通过终端或环境变量提供。

选择终端方式时，遇到只支持旧终端协议的 Windows 或 Linux 设备，CLI 会在认证后使用独立的加密终端会话执行命令。这种模式会将远端的标准输出和错误输出合并返回，并报告命令退出码。

连续命令可使用常驻会话，共用一次账号验证和一条加密连接，兼容只支持旧终端的设备：

```text
geodomdesk-cli session --id DEVICE_ID --shell powershell --non-interactive --timeout 120
```

上例使用 Windows PowerShell。Linux 目标可按连接方式选用 Bash。保持进程的标准输入打开，收到 `ready` 后逐条发送请求，每次等到结果再发送下一条。

```json
{"id":"host","script":"hostname"}
{"id":"identity","script":"whoami"}
{"id":"exit","op":"exit"}
```

先返回 `event: ready`，之后每条命令返回一行 `event: result`。`stdout`、`stderr` 使用 Base64 编码，`exit_code` 是远端退出码；旧终端的错误输出合并到 `stdout`。逐条提交并等待结果即可复用连接，命令使用独立进程，不保留上一条命令的工作目录和变量。关闭标准输入会在已提交命令执行完成后退出。分别启动的 `exec` 进程仍各自建立连接。

会话协议 `session_protocol: 2` 将连接与 CLI 进程分开管理。参数错误可修正后继续。连接、传输或执行等待失败时，CLI 丢弃旧连接、清空队列并返回 `fatal: false`，下一条新请求可重新建连。致命输入错误返回 `fatal: true` 并退出进程。启动、分批上传和执行分别计时，旧终端上传每批最多等待 15 秒进展。`timeout` 从脚本开始执行后计时，范围为 1–300 秒。脚本上限为 64 KiB，单个输出通道上限为 256 KiB，旧终端合并输出上限为 256 KiB。

### Agent 常用增强参数

```text
geodomdesk-cli.exe probe --id DEVICE_ID --non-interactive --connect-timeout 30
geodomdesk-cli.exe exec --id DEVICE_ID --shell powershell --command "Get-Location" --json --non-interactive
geodomdesk-cli session --id DEVICE_ID --shell bash --timeout 120 --non-interactive
```

`probe` 不执行用户业务脚本；`probe --transport ssh` 会启动内部 Bash 工作进程检查 SSH 通道和所需命令。默认终端 probe 只连接和认证；返回设备平台、版本、加密状态、直连/中继、传输类型及新旧终端能力。`--connect-timeout` 单独设置连接及设备认证时限（默认 60 秒，1–300 秒），与脚本执行时限分开。等待设备确认时，CLI 保持当前连接。超时、被拒绝或被对端断开后，请先确认原因再重试。`--command` 支持内联脚本，与 `--script` 二选一。旧用法保持可用。

`exec --json` 返回单行 JSON，包括成功或失败、远端退出码、Base64 编码的 stdout/stderr、耗时和连接信息；连接或参数错误也返回 JSON，诊断信息仍可能写入 stderr。`session` 始终使用 JSON Lines，无需 `--json`。会话的 `--shell` 为后续命令提供默认 Shell，终端会话可逐条覆盖，SSH 会话只接受 Bash：

```json
{"id":"inspect","script":"pwd"}
{"id":2,"script_file":"./check.sh","timeout":60}
```

`script_file` 读取发起端的 UTF-8 文件，与 `script` 二选一，不能用 `-`，以免消耗命令输入流。结果原样返回 `id` 以便关联；`elapsed_ms` 是本次请求处理耗时（旧协议包含终端准备和上传），`ok` 表示无执行错误且远端退出码为 0。`fatal: true` 后应结束会话并核对远端状态，不能直接自动重试有副作用的命令。

新配置默认关闭 TCP 打洞。需要时可在设置中手动开启。TCP 中继仍可使用。

## 导入设备记录

Windows、Ubuntu 的新配置首次启动时，自动导入同一用户 RustDesk 中服务器公钥匹配的设备记录、收藏、备注及已保存的连接密码。设置 → 常规 → 数据迁移也可手动导入。

已有记录只补齐空的连接密码，已有密码和其他字段保留。本机无人值守密码、服务器设置、登录令牌及信任凭据不会导入。缺失或不匹配公钥的记录会跳过；无法解密的保存密码也会跳过并计数。导入中断后，下次启动会继续，完成后不再自动重复导入。

## 更改和恢复 ID

桌面端设置 → 安全 → ID 中，“更改 ID”用于指定自定义 ID，“恢复”用于切回本机自动分配的默认 ID。恢复前会显示目标 ID，由服务器确认可用后才切换。

新 ID 已被其他设备占用时，操作会被拒绝。密码和其他设置保留；切换完成后，请使用新的 ID 连接该设备。

<a id="ubuntu"></a>
## Ubuntu 权限与桌面

在实际需要被控的用户桌面会话中启动客户端，并按系统提示允许屏幕共享和远程输入。X11 与 Wayland 的权限和登录界面能力不同；若提示当前会话不支持捕获或控制，可尝试登录到 Ubuntu on Xorg 后重试。

优先保留硬件编解码；显卡驱动或渲染不正常时，再尝试设置中的软件渲染选项。调整图像质量、帧率和缩放可减少网络与图形负载。

## Android 权限

被控时按系统提示允许屏幕录制，远程输入还需要开启对应的无障碍服务。需要后台被控时，在设备设置中允许悬浮窗、自启动及后台运行。锁屏或重启后，通过设备状态检查客户端是否已接入。

## Windows 打印

支持的 Windows 系统安装客户端后，可在设置 → 打印机中安装打印机组件。接收打印任务时，可选择默认打印机、指定打印机或忽略任务；自动打印仅在确认设备和文档来源可信时开启。

Ubuntu 和 Android 不展示 Windows 专用的打印机驱动安装入口。

<a id="data-and-permissions"></a>
## 数据与权限

屏幕、键鼠、剪贴板、文件和打印权限由被控端设置控制。只向可信的人授予所需权限，远程访问密码应由设备使用者自行设置。

客户端会在本机保存设备记录、个人设置和登录状态。服务端的账号验证与连接记录按其配置管理。分享截图、日志或配置文件前，应检查其中的设备信息和凭据；不要公开密码或访问令牌。

## 源代码与许可

定制代码和构建流程在本仓库维护，软件沿用 RustDesk 的开源许可。参见 [LICENSE](LICENSE)。


### 新建连接与故障恢复

以下控制使用 `ready.session_protocol >= 2`。`connection: fresh` 在轮到该请求执行时替换连接。卡住时使用 `reconnect` 立即停止当前等待、清空队列并重新认证。每条控制使用新的 id 或省略 id，等待其确认后继续。

```json
{"id":"new-check","connection":"fresh","script":"pwd"}
{"id":"state","op":"status"}
{"id":"reset","op":"reconnect"}
{"id":"stop","op":"cancel"}
{"id":"release","op":"close"}
{"id":"done","op":"exit"}
```

`cancel`、`close` 都释放连接并保留 CLI 进程，下一条新请求重新连接；`exit` 在释放连接并输出 `closed` 事件后干净退出整个会话，适合无法直接关闭标准输入的自动化调用（否则关闭 stdin 结束会话）。控制操作只接受 op 和 id，附带脚本等字段会被拒绝。

默认一次执行一条，最多再排队 16 条。命令失败会取消未开始的队列，防止依赖步骤继续执行；只有相互独立的批处理才加 `--continue-on-error`。发生过失败或拒绝时会话最终返回 1，全成功返回 0。推荐逐条发送、等待结果，避免排队依赖步骤。

可使用 `--expect-platform Linux`、`--expect-hostname EXPECTED_HOST` 在每次认证后核对目标，不匹配则拒绝执行。连接编号 `connection_id` 可用于确认是否已经换新连接。重复指定目标和脚本参数、重复使用活跃/排队请求 id 都会被拒绝。

恢复时读取 `code`、`phase` 和 `execution_state`。`not_started` 表示命令未执行，修正问题后可重新提交。`finished` 表示已收到结果，按 `exit_code` 检查执行结果。`unknown` 时先用只读命令核对远端进程和业务状态，再决定后续操作。`retry_safe` 表示本次请求是否开始，id 用于关联请求与结果。

通用端口代理使用 `tunnel open --id DEVICE_ID --remote-port PORT --local-port 0`，保持 stdin 打开并读取 `tunnel_ready` 的实际端口；`tunnel list --id DEVICE_ID` 查询，`tunnel close --id DEVICE_ID --tunnel-id UUID` 关闭。仅监听本机回环地址；CLI 退出会清理自己创建的映射。同一系统、用户和配置目录中的新版客户端 TCP 隧道页面会显示 CLI 行并提供关闭按钮，手工映射保持独立。通用 TCP 数据加密由服务协议提供，默认 Bash 使用 SSH。

操作示例、超时预算和故障恢复步骤见 [CLI 实践说明](docs/cli-reliability.md)。


脚本文件路径仅接受普通文件，命名管道和设备路径会在执行前拒绝；管道输入使用 `exec --script -`，会话则发送 `script` 文本。Bash 兼容引导程序显式初始化自己的输出窗口计数器，支持开启未定义变量检查的目标环境。

新结构化执行协议会在远端执行预算之外额外等待最多 25 秒，以接收结果并处理清理；调用方的总等待上限需要包含连接、上传和该余量。控制操作仍可主动中断等待。`status` 反映本地生命周期，需要验证目标当前能否连接和认证时使用 `probe`。

Windows 旧终端把输出拆成适合 160 列终端的短记录，按窗口确认接收。使用实际 ConPTY 会话验证跨屏输出。
