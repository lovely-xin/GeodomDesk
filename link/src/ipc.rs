//! Authenticated, bounded local control channel. Only the interactive process can
//! listen, issue an invitation, approve trust, revoke it or manage external CLI entries.
use crate::{
    agent::{self, error, problem},
    identity::{self, Invite},
    native,
    state::{Node, Phase, Signal},
    store,
    transport::{read_frame, write_frame},
};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    io::{BufRead, IsTerminal, Write},
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    runtime::{Builder, Runtime},
    sync::Semaphore,
    time::timeout,
};

const COMMAND_LIMIT: usize = 8192;
const RESPONSE_LIMIT: usize = 512 * 1024;
const RULE: &str = "此操作需要现场用户在程序中确认";

fn interface_info() -> Value {
    let (ips, names) = identity::interfaces();
    json!({"ok":true,"ips":ips,"names":names})
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Snapshot,
    Poll {
        revision: u64,
    },
    Devices {
        query: String,
        online: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        ready: bool,
        limit: usize,
    },
    Inspect {
        id: String,
        #[serde(default)]
        session: Option<String>,
        #[serde(default)]
        wait_seconds: u16,
    },
    WaitSignal {
        id: String,
        session: String,
        value: Signal,
        wait_seconds: u16,
    },
    Interfaces,
    Refresh,
    NativeList,
    Listen {
        ip: Ipv4Addr,
        port: u16,
        #[serde(default)]
        reopen: bool,
        #[serde(default)]
        trusted_only: bool,
    },
    CancelInvite,
    RenewInvite,
    Pause,
    Rename {
        name: String,
    },
    Join {
        code: String,
        remember: bool,
    },
    Decide {
        id: String,
        session: String,
        choice: Choice,
    },
    Signal {
        id: String,
        session: String,
        value: Signal,
    },
    Revoke {
        id: String,
    },
    Reconnect {
        id: String,
        #[serde(default)]
        wait_seconds: u16,
    },
    Disconnect {
        id: String,
        session: String,
    },
    Map {
        id: String,
        session: String,
        port: u16,
    },
    Unmap {
        id: String,
        session: String,
        port: u16,
        #[serde(default)]
        mapping_id: Option<String>,
    },
    NativeClose {
        mapping: native::Mapping,
    },
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Choice {
    Trust,
    Once,
    Reject,
}
#[derive(Deserialize, Serialize)]
struct Local {
    #[serde(default)]
    schema: u8,
    #[serde(default)]
    ready_filter: bool,
    #[serde(default)]
    wait_signal: bool,
    port: u16,
    token: String,
}
#[derive(Deserialize, Serialize)]
struct Envelope {
    token: String,
    action: Action,
}

fn wait_seconds(action: &Action) -> u16 {
    match action {
        Action::WaitSignal { wait_seconds, .. }
        | Action::Reconnect { wait_seconds, .. }
        | Action::Inspect { wait_seconds, .. } => *wait_seconds,
        _ => 0,
    }
}
async fn disconnected(io: &TcpStream) {
    // Peek consumes no data. A second request on this single-use stream is invalid.
    let _ = io.peek(&mut [0u8; 1]).await;
}

impl Node {
    pub async fn act(&self, action: Action, ui: bool) -> Result<Value> {
        match action {
            Action::Snapshot if ui => {
                return Ok(self
                    .state()
                    .desktop_snapshot(None, self.refresh_slot.available_permits() == 0))
            }
            Action::Poll { revision } => {
                ensure!(ui, RULE);
                return Ok(self
                    .state()
                    .desktop_snapshot(Some(revision), self.refresh_slot.available_permits() == 0));
            }
            Action::Snapshot => {
                let mut data = self.state().snapshot(false);
                data["refreshing"] = json!(self.refresh_slot.available_permits() == 0);
                return Ok(data);
            }
            Action::Devices {
                query,
                online,
                ready,
                limit,
            } => return self.devices(&query, online, ready, limit),
            Action::Interfaces => return Ok(interface_info()),
            Action::Refresh => {
                let Ok(permit) = self.refresh_slot.clone().try_acquire_owned() else {
                    return Ok(json!({"ok":true,"refreshing":true,"reused":true}));
                };
                let node = self.clone();
                let work = tokio::spawn(async move {
                    let _slot = permit;
                    node.refresh_presence().await;
                });
                let refreshing = if ui {
                    true
                } else {
                    match timeout(Duration::from_secs(9), work).await {
                        Ok(result) => {
                            result?;
                            false
                        }
                        Err(_) => true,
                    }
                };
                return Ok(json!({"ok":true,"refreshing":refreshing,"reused":false}));
            }
            Action::Inspect {
                id,
                session,
                wait_seconds,
            } => {
                return self
                    .observe(&id, session.as_deref(), wait_seconds, false)
                    .await
            }
            Action::WaitSignal {
                id,
                session,
                value,
                wait_seconds,
            } => {
                return self.wait_signal(&id, &session, value, wait_seconds).await;
            }
            Action::Reconnect { id, wait_seconds } => {
                return self.observe(&id, None, wait_seconds, true).await
            }
            Action::Disconnect { id, session } => {
                self.state().end(&id, &session, Phase::Closed)?;
                return Ok(
                    json!({"ok":true,"id":id,"session":session,"phase":"closed","ready":false,"next":"stop"}),
                );
            }
            Action::Map { id, session, port } => return self.map_status(&id, &session, port).await,
            Action::Unmap {
                id,
                session,
                port,
                mapping_id,
            } => return self.unmap(&id, &session, port, mapping_id.as_deref()).await,
            Action::NativeList => return tokio::task::spawn_blocking(native::list).await?,
            Action::Signal { id, session, value } => {
                let mut s = self.state();
                let l = s.session_mut(&id, &session)?;
                l.expire();
                l.require_ready()?;
                if l.sent != value {
                    l.sent = value;
                    l.changed.notify_one();
                }
                return Ok(
                    json!({"ok":true,"id":id,"session":session,"sent":value,"delivery":"local","next":"check_status"}),
                );
            }
            _ if !ui => bail!(RULE),
            Action::Listen {
                ip,
                port,
                reopen,
                trusted_only,
            } => {
                let address = SocketAddrV4::new(ip, port);
                if trusted_only {
                    {
                        let s = self.state();
                        ensure!(
                            s.me.peers().len() > s.pending_revocations.len(),
                            "还没有可接入的互信设备，请先创建邀请"
                        );
                    }
                    self.bind_interface(address).await?;
                } else {
                    self.listen(address).await?;
                }
                let mut s = self.state();
                let addr = s.host.as_ref().context("已暂停接入")?.addr;
                if let Err(e) = s.me.set_reopen(reopen.then_some(addr)) {
                    s.pause();
                    return Err(e.context("保存本机接入设置失败，请检查用户目录"));
                }
                s.status.clear();
            }
            Action::RenewInvite => self.refresh_offer()?,
            Action::CancelInvite => {
                let mut s = self.state();
                let host = s.host.as_mut().context("本机已暂停接入")?;
                host.offer = None;
            }
            Action::Pause => {
                let mut s = self.state();
                s.pause();
                s.me.set_reopen(None)
                    .context("已暂停，无法保存下次启动偏好，请检查用户目录")?;
                s.status.clear();
            }
            Action::Rename { name } => {
                let mut s = self.state();
                let name = name.trim();
                if name != s.me.name() {
                    s.me.rename(name)?;
                    // The host includes its name in the next authoritative reply.
                    for link in s.links.values().filter(|l| !l.outbound && l.phase.active()) {
                        link.changed.notify_one();
                    }
                }
            }
            Action::Join { code, remember } => {
                let link = self.start_link(Some(Invite::parse(&code)?), None, remember)?;
                return Ok(
                    json!({"ok":true, "next":"check_status","session":link.session,"id":link.id,"reused":link.reused}),
                );
            }
            Action::Decide {
                id,
                session,
                choice,
            } => match choice {
                Choice::Reject => self.state().end(&id, &session, Phase::Rejected)?,
                Choice::Once | Choice::Trust => {
                    self.state()
                        .approve(&id, &session, matches!(choice, Choice::Trust))?
                }
            },
            Action::Revoke { id } => self.state().revoke(&id)?,
            Action::NativeClose { mapping } => {
                return tokio::task::spawn_blocking(move || native::close(mapping)).await?
            }
        }
        let state = self.state();
        if state.me.sync_pending {
            return Ok(json!({"ok":true,"notice":state.notice(),"sync_pending":true}));
        }
        Ok(json!({"ok":true}))
    }

    async fn local_call(&self, mut io: TcpStream, key: Arc<String>) -> Result<()> {
        let request: Envelope =
            timeout(Duration::from_secs(2), read_frame(&mut io, COMMAND_LIMIT)).await??;
        ensure!(&request.token == key.as_ref(), "会话已变化");
        let request_wait = wait_seconds(&request.action) > 0;
        let response = tokio::select! {
            res = self.act(request.action, false) => res.unwrap_or_else(error),
            // A disconnected waiter must not hold a long-wait slot. Commands are
            // single-use and the regular client does not half-close its socket.
            _ = disconnected(&io), if request_wait => return Ok(()),
        };
        timeout(
            Duration::from_secs(2),
            write_frame(&mut io, &response, RESPONSE_LIMIT),
        )
        .await??;
        Ok(())
    }

    async fn control(&self, dir: &Path) -> Result<()> {
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let local = Local {
            schema: agent::SCHEMA,
            ready_filter: true,
            wait_signal: true,
            port: port.local_addr()?.port(),
            token: identity::token(),
        };
        store::write(&dir.join("running.bin"), &local)?;
        let key = Arc::new(local.token);
        let handle = self.clone();
        let cap = Arc::new(Semaphore::new(24));
        tokio::spawn(async move {
            loop {
                let Ok((io, _)) = port.accept().await else {
                    // A single aborted connect must not disable all subsequent CLI requests.
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                let Ok(permit) = cap.clone().try_acquire_owned() else {
                    continue;
                };
                let node = handle.clone();
                let token = key.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    let _ = timeout(
                        Duration::from_secs(u64::from(agent::MAX_WAIT) + 15),
                        node.local_call(io, token),
                    )
                    .await;
                });
            }
        });
        let handle = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                handle.state().tick();
            }
        });
        Ok(())
    }
}

pub struct Instance {
    pub node: Node,
    rt: Runtime,
    dir: PathBuf,
    _lock: std::fs::File,
}
impl Instance {
    pub fn open(dir: PathBuf) -> Result<Self> {
        let lock = store::exclusive(&dir)?;
        // A crashed instance can leave a dead control address behind. Clear
        // it under the owner lock before reading the durable identity.
        match std::fs::remove_file(dir.join("running.bin")) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e).context("无法更新本机控制信息，请检查用户目录权限"),
        }
        let node = Node::load(&dir)?;
        let rt = Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("geodomlink")
            .enable_all()
            .build()?;
        rt.block_on(node.control(&dir))?;
        rt.block_on(node.restore_interface());
        Ok(Self {
            rt,
            node,
            dir,
            _lock: lock,
        })
    }
    pub fn dispatch(&self, action: Action) -> Result<Value> {
        self.rt.block_on(self.node.act(action, true))
    }
}
impl Drop for Instance {
    fn drop(&mut self) {
        self.node.shutdown();
        let _ = std::fs::remove_file(self.dir.join("running.bin"));
        // A normal exit is different from a lost network. Let both directions
        // exchange their existing Leave / End frames for at most one heartbeat
        // plus scheduling slack. No per-device multiplication of this budget.
        if self.node.transports.receiver_count() > 0
            && tokio::runtime::Handle::try_current().is_err()
        {
            self.rt.block_on(async {
                let _ = timeout(Duration::from_millis(1800), self.node.transports.closed()).await;
            });
        }
    }
}

async fn send(local: Local, action: Action) -> Result<Value> {
    let mut io = TcpStream::connect((Ipv4Addr::LOCALHOST, local.port))
        .await
        .map_err(|_| {
            problem(
                "app_unavailable",
                "check_status",
                "本机控制通道不可用，请检查 GeodomLink 是否正在运行",
            )
        })?;
    write_frame(
        &mut io,
        &Envelope {
            token: local.token,
            action,
        },
        COMMAND_LIMIT,
    )
    .await?;
    let value: Value = read_frame(&mut io, RESPONSE_LIMIT).await.map_err(|_| {
        problem(
            "response_unknown",
            "check_status",
            "本机响应中断，请先核对会话状态",
        )
    })?;
    if value["ok"] != true {
        return Err(agent::reply_error(value));
    }
    Ok(value)
}

fn parse_port(s: &str) -> Result<u16> {
    s.parse::<u16>()
        .ok()
        .filter(|&p| s.len() <= 5 && s.bytes().all(|b| b.is_ascii_digit()) && (p == 0 || p >= 1024))
        .ok_or_else(|| {
            problem(
                "invalid_port",
                "check_arguments",
                "端口应为 1024 至 65535，自动分配填 0",
            )
        })
}
const HELP: &str = "GeodomLink 本机控制台
  devices [--query 名称或标识] [--online | --ready] [--limit 数量，默认 12]
  --online 列出在线设备，--ready 只列出可以复用的就绪会话。仅读取本机目录。
  status [设备ID] [--session 会话ID] [--wait-ready 秒]
  reconnect <设备ID> [--wait-ready 秒]
  refresh | tunnels | interfaces
  signal <设备ID> <会话ID> <available|need_help|received|finished|none>
  wait-signal <设备ID> <会话ID> <状态> [秒，默认 8]   等待对方当前状态匹配
  disconnect <设备ID> <会话ID>
  map <设备ID> <会话ID> [本地端口，默认 0]   仅映射协作状态
  unmap <设备ID> <会话ID> <本地端口> [--mapping-id 映射ID]
  console       在本机交互控制台运行
  --version     查看版本
普通命令默认输出 JSON。设备 ID 需完整。配对和授权在现场界面确认。
查询单台设备或重连可等待就绪 1–90 秒。超时后保留原会话，检查返回的 phase、session 和 next。";

fn bad_args() -> anyhow::Error {
    problem(
        "invalid_arguments",
        "check_arguments",
        "参数不匹配，请查看 --help",
    )
}

fn target(raw: &str) -> Result<String> {
    agent::validate_target(raw)?;
    Ok(raw.to_ascii_lowercase())
}

fn duration_arg(raw: &str) -> Result<u16> {
    let seconds = raw.parse().unwrap_or(0);
    agent::validate_duration(seconds)?;
    Ok(seconds)
}

fn signal_arg(value: &str) -> Result<Signal> {
    serde_json::from_value(json!(value)).map_err(|_| {
        problem(
            "invalid_signal",
            "check_arguments",
            "未知协作状态，请查看 --help",
        )
    })
}

fn parse_action(args: &[&str]) -> Result<Action> {
    Ok(match args {
        ["status"] => Action::Snapshot,
        ["devices", flags @ ..] => {
            let mut iter = flags.iter().copied();
            let mut query = None;
            let mut online = false;
            let mut ready = false;
            let mut limit = None;
            while let Some(flag) = iter.next() {
                match flag {
                    "--query" if query.is_none() => {
                        let value = iter
                            .next()
                            .filter(|v| !v.trim().is_empty() && !v.starts_with("--"))
                            .ok_or_else(bad_args)?;
                        query = Some(value.to_owned())
                    }
                    "--online" if !online && !ready => online = true,
                    "--ready" if !ready && !online => ready = true,
                    "--limit" if limit.is_none() => {
                        limit = Some(
                            iter.next()
                                .and_then(|v| v.parse().ok())
                                .ok_or_else(bad_args)?,
                        )
                    }
                    _ => return Err(bad_args()),
                }
            }
            let query = query.unwrap_or_default();
            let limit = limit.unwrap_or(12);
            agent::validate_filter(&query, limit)?;
            Action::Devices {
                query,
                online,
                ready,
                limit,
            }
        }
        [op @ ("status" | "reconnect"), raw, flags @ ..] => {
            let id = target(raw)?;
            let mut wait_seconds = 0;
            let mut session = None;
            for pair in flags.chunks(2) {
                match pair {
                    ["--wait-ready", value] if wait_seconds == 0 => {
                        wait_seconds = duration_arg(value)?;
                    }
                    ["--session", value]
                        if *op == "status" && session.is_none() && !value.is_empty() =>
                    {
                        session = Some(value.to_string())
                    }
                    _ => return Err(bad_args()),
                }
            }
            if *op == "status" {
                Action::Inspect {
                    id,
                    session,
                    wait_seconds,
                }
            } else {
                Action::Reconnect { id, wait_seconds }
            }
        }
        ["interfaces"] => Action::Interfaces,
        ["refresh"] => Action::Refresh,
        ["tunnels"] => Action::NativeList,
        ["signal", id, s, value] => Action::Signal {
            id: target(id)?,
            session: s.to_string(),
            value: signal_arg(value)?,
        },
        ["wait-signal", id, session, value, opts @ ..] if !session.is_empty() => {
            Action::WaitSignal {
                id: target(id)?,
                session: session.to_string(),
                value: signal_arg(value)?,
                wait_seconds: match opts {
                    [] => 8,
                    [seconds] => duration_arg(seconds)?,
                    _ => return Err(bad_args()),
                },
            }
        }
        ["disconnect", id, s] => Action::Disconnect {
            id: target(id)?,
            session: s.to_string(),
        },
        ["map", id, s] => Action::Map {
            id: target(id)?,
            session: s.to_string(),
            port: 0,
        },
        ["map", id, s, p] => Action::Map {
            id: target(id)?,
            session: s.to_string(),
            port: parse_port(p)?,
        },
        ["unmap", id, s, p, flags @ ..] => Action::Unmap {
            id: target(id)?,
            session: s.to_string(),
            port: match parse_port(p)? {
                0 => {
                    return Err(problem(
                        "invalid_port",
                        "check_arguments",
                        "解除映射需要实际的本地端口",
                    ))
                }
                port => port,
            },
            mapping_id: match flags {
                [] => None,
                ["--mapping-id", v] if !v.is_empty() => Some(v.to_string()),
                _ => return Err(bad_args()),
            },
        },
        _ => return Err(bad_args()),
    })
}

pub fn cli(args: Vec<String>) -> Result<String> {
    let json_mode = args.iter().any(|s| s == "--json");
    let args: Vec<_> = args
        .iter()
        .map(String::as_str)
        .filter(|s| *s != "--json")
        .collect();
    match args.as_slice() {
        [] | ["--help"] | ["help"] if json_mode => {
            return Ok(json!({
                "ok": true, "version": crate::VERSION, "cli_schema": agent::SCHEMA,
                "help": HELP, "max_wait_seconds": agent::MAX_WAIT,
                "signals": ["available", "need_help", "received", "finished", "none"],
                "capabilities": agent::capabilities(),
            })
            .to_string())
        }
        [] | ["--help"] | ["help"] => return Ok(HELP.to_owned()),
        ["--version"] if json_mode => {
            return Ok(json!({
                "ok": true, "name": "GeodomLink", "version": crate::VERSION,
                "cli_schema": agent::SCHEMA,
            })
            .to_string())
        }
        ["--version"] => return Ok(format!("GeodomLink {}", crate::VERSION)),
        ["console"] if json_mode => {
            return Err(problem(
                "interactive_required",
                "open_app",
                "交互控制台请从本机终端直接运行 console",
            ))
        }
        ["console"] => return console(),
        _ => {}
    }
    if args.iter().any(|v| v.len() > 2048) {
        return Err(problem(
            "invalid_arguments",
            "check_arguments",
            "单个参数过长，请检查输入",
        ));
    }
    let action = parse_action(&args)?;
    if matches!(action, Action::NativeList) {
        return Ok(native::list()?.to_string());
    }
    if matches!(action, Action::Interfaces) {
        return Ok(interface_info().to_string());
    }
    let home = store::home()
        .map_err(|e| problem("profile_unavailable", "check_profile", &e.to_string()))?;
    if let Some(lock) = store::try_exclusive(&home)
        .map_err(|e| problem("profile_unavailable", "check_profile", &e.to_string()))?
    {
        drop(lock);
        return Err(problem(
            "app_not_running",
            "open_app",
            "请先打开 GeodomLink 或运行 console",
        ));
    }
    let local = store::read::<Local>(&home.join("running.bin"))
        .map_err(|_| {
            problem(
                "control_unavailable",
                "check_profile",
                "无法读取本机控制信息，请核对当前系统用户和程序状态",
            )
        })?
        .ok_or_else(|| {
            problem(
                "app_starting",
                "check_status",
                "本机程序正在启动，请稍后重试",
            )
        })?;
    if (local.schema != agent::SCHEMA && !matches!(action, Action::Snapshot))
        || (!local.wait_signal && matches!(action, Action::WaitSignal { .. }))
        || (!local.ready_filter && matches!(action, Action::Devices { ready: true, .. }))
    {
        return Err(problem(
            "app_version_mismatch",
            "open_matching_app",
            "请使用与当前 GeodomLink 窗口同一包内的 CLI",
        ));
    }
    let budget = Duration::from_secs(18 + u64::from(wait_seconds(&action)));
    let result = Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            timeout(budget, send(local, action)).await.map_err(|_| {
                problem(
                    "response_unknown",
                    "check_status",
                    "本机没有及时响应，请核对状态，不要重复提交",
                )
            })?
        })?;
    Ok(result.to_string())
}

const CONSOLE_HELP: &str = "现场协作（仅本机交互终端）
  listen <本机内网IP> [端口] [--trusted-only] [--remember]
  invite | cancel-invite | pause
  join [--once] <邀请>
  status | trust/once/reject <设备标识前8位或更多>
  rename <本机名称> | revoke <完整设备标识>
  help | quit
默认端口 41866，0 为自动。--trusted-only 只接收互信设备，不生成邀请。
--remember 在下次手动打开时恢复接入。join 默认申请长期互信，--once 只申请本次。";

fn interactive(args: &[&str], node: &Node) -> Result<Action> {
    let by_prefix = |p: &str| -> Result<(String, String)> {
        ensure!(
            (8..=64).contains(&p.len()) && p.bytes().all(|v| v.is_ascii_hexdigit()),
            "请输入至少 8 位设备标识"
        );
        let s = node.state();
        let mut items = s.links.iter().filter(|(k, _)| k.starts_with(p));
        let (k, l) = items.next().context("找不到设备")?;
        ensure!(items.next().is_none(), "设备标识不唯一");
        Ok((k.to_owned(), l.session.clone()))
    };
    match args {
        ["listen", ip, rest @ ..] => {
            let mut port = None;
            let mut reopen = false;
            let mut trusted_only = false;
            for arg in rest {
                match *arg {
                    "--trusted-only" if !trusted_only => trusted_only = true,
                    "--remember" if !reopen => reopen = true,
                    raw if !raw.starts_with("--") && port.is_none() => {
                        port = Some(parse_port(raw)?)
                    }
                    _ => return Err(bad_args()),
                }
            }
            Ok(Action::Listen {
                ip: ip.parse().context("请提供本机内网 IPv4 地址")?,
                port: port.unwrap_or(41866),
                reopen,
                trusted_only,
            })
        }
        ["invite"] => Ok(Action::RenewInvite),
        ["pause"] => Ok(Action::Pause),
        ["cancel-invite"] => Ok(Action::CancelInvite),
        ["rename", name @ ..] if !name.is_empty() => Ok(Action::Rename {
            name: name.join(" "),
        }),
        ["join", code] | ["join", "--once", code] => Ok(Action::Join {
            code: code.to_string(),
            remember: args.len() == 2,
        }),
        ["trust" | "once" | "reject", p @ ..] => {
            let (id, session) = by_prefix(&p.concat().to_ascii_lowercase())?;
            let choice = match args[0] {
                "trust" => Choice::Trust,
                "once" => Choice::Once,
                _ => Choice::Reject,
            };
            Ok(Action::Decide {
                id,
                session,
                choice,
            })
        }
        ["revoke", id @ ..] => Ok(Action::Revoke {
            id: target(&id.concat())?,
        }),
        _ => parse_action(args),
    }
}

fn check_console_exit(node: &Node) -> Result<()> {
    let mut state = node.state();
    if !state.closing {
        let _ = state.retry_pending_revocations();
    }
    if !state.pending_revocations.is_empty() {
        return Err(problem(
            "revocation_pending",
            "retry_revocation",
            "撤销尚未保存，退出后原互信可能再次生效。请检查配置目录，用 status 核对并用 revoke <完整设备标识> 重试。",
        ));
    }
    Ok(())
}

fn console() -> Result<String> {
    ensure!(
        std::io::stdin().is_terminal() && std::io::stdout().is_terminal(),
        "请从本机交互终端进入 console"
    );
    let host = Instance::open(store::home()?)?;
    println!("{CONSOLE_HELP}\n输入 help 查看所有命令。");
    let mut lines = std::io::stdin().lock().lines();
    loop {
        print!("GeodomLink > ");
        std::io::stdout().flush()?;
        let Some(line) = lines.next() else {
            host.node.shutdown();
            check_console_exit(&host.node)?;
            break;
        };
        let line = line?;
        let parts: Vec<_> = line.split_whitespace().collect();
        if parts == ["quit"] {
            if let Err(e) = check_console_exit(&host.node) {
                println!("{}", error(e));
                continue;
            }
            break;
        }
        if parts.is_empty() {
            continue;
        }
        if matches!(parts.as_slice(), ["help" | "--help" | "?"]) {
            println!("{CONSOLE_HELP}\n{HELP}");
            continue;
        }
        let value = interactive(&parts, &host.node)
            .and_then(|op| host.dispatch(op))
            .unwrap_or_else(error);
        if value["ok"] == true && matches!(parts[0], "listen" | "invite") {
            if let Some(notice) = value["notice"].as_str() {
                eprintln!("{notice}");
            }
            let view = host.node.state().snapshot(true);
            if let Some(invite) = view["host"]["invite"].as_str() {
                println!("{invite}");
            } else {
                println!(
                    "已允许互信设备接入 {}",
                    view["host"]["addr"].as_str().unwrap_or_default()
                );
            }
        } else {
            println!("{}", serde_json::to_string_pretty(&value)?)
        }
    }
    Ok("已全部退出".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exit_retries_only_unsaved_revocations_after_storage_recovers() -> Result<()> {
        for console in [false, true] {
            let dir = tempfile::tempdir()?;
            let node = Node::load(dir.path())?;
            let mut ids = Vec::new();
            for _ in 0..3 {
                let other = tempfile::tempdir()?;
                let peer = identity::Identity::load(other.path())?;
                let record = identity::Peer {
                    name: "测试设备".into(),
                    cert: peer.certificate().into(),
                    os: "linux".into(),
                    addr: None,
                };
                node.state().me.trust(&peer.id, record)?;
                ids.push(peer.id.clone());
            }
            let path = dir.path().join("identity.bin");
            let backup = dir.path().join("saved.bin");
            std::fs::rename(&path, &backup)?;
            std::fs::create_dir(&path)?;
            for id in &ids[..2] {
                assert_eq!(
                    error(node.state().revoke(id).unwrap_err())["code"],
                    "revocation_pending"
                );
            }
            assert!(check_console_exit(&node).is_err());
            assert_eq!(node.state().pending_revocations.len(), 2);
            std::fs::remove_dir(&path)?;
            std::fs::rename(&backup, &path)?;
            let mut changed = identity::Identity::load(dir.path())?;
            let original = changed.name().to_owned();
            changed.rename("外部修改")?;
            assert!(check_console_exit(&node).is_err());
            assert_eq!(identity::Identity::load(dir.path())?.name(), "外部修改");
            changed.rename(&original)?;
            if console {
                check_console_exit(&node)?;
            }
            node.shutdown();
            let reopened = identity::Identity::load(dir.path())?;
            assert_eq!(reopened.id, node.state().me.id);
            assert_eq!(reopened.peers().len(), 1);
            assert!(reopened.peers().contains_key(&ids[2]));
        }
        Ok(())
    }

    #[test]
    fn console_help_matches_desktop_controls_and_remains_local() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let n = Node::load(dir.path())?;
        let parse = |args: &[&str]| interactive(args, &n);
        assert!(matches!(
            parse(&["listen", "127.0.0.1"])?,
            Action::Listen {
                port: 41866,
                trusted_only: false,
                reopen: false,
                ..
            }
        ));
        assert!(matches!(
            parse(&["listen", "127.0.0.1", "--remember", "0", "--trusted-only"])?,
            Action::Listen {
                port: 0,
                trusted_only: true,
                reopen: true,
                ..
            }
        ));
        assert!(parse(&["listen", "127.0.0.1", "--trusted-only", "--trusted-only"]).is_err());
        assert!(parse(&["listen", "127.0.0.1", "--unknown"]).is_err());
        assert!(parse(&["listen", "127.0.0.1", "0", "41866"]).is_err());
        assert!(matches!(
            parse(&["join", "--once", "test"])?,
            Action::Join {
                remember: false,
                ..
            }
        ));
        assert!(matches!(
            parse(&["join", "test"])?,
            Action::Join { remember: true, .. }
        ));
        assert!(matches!(parse(&["cancel-invite"])?, Action::CancelInvite));
        assert!(matches!(parse(&["rename","测试","A"])?,Action::Rename{name} if name=="测试 A"));
        let id = "A".repeat(64);
        assert!(
            matches!(parse(&["revoke",&id[..10],&id[10..]])?, Action::Revoke{id} if id=="a".repeat(64))
        );
        assert!(parse_action(&["listen", "127.0.0.1"]).is_err());
        assert!(parse_action(&["join", "--once", "test"]).is_err());
        assert!(parse_action(&["cancel-invite"]).is_err());
        Ok(())
    }
    #[test]
    fn argument_contract_and_compact_discovery() -> Result<()> {
        let id = "A".repeat(64);
        let resolved = id.to_lowercase();
        let action = parse_action(&["status", &id, "--wait-ready", "5", "--session", "known"])?;
        assert_eq!(wait_seconds(&action), 5);
        assert!(
            matches!(action,Action::Inspect{id,session:Some(ref value),..} if value=="known"&&id==resolved)
        );
        for argv in [
            vec!["status", "partial"],
            vec!["status", &id, "--wait-ready", "0"],
            vec!["status", &id, "--wait-ready", "91"],
            vec!["reconnect", &id, "--session", "wrong"],
            vec!["devices", "--query", ""],
            vec!["devices", "--limit", "0"],
            vec!["devices", "--online", "--online"],
            vec!["devices", "--online", "--ready"],
            vec!["devices", "--ready", "--ready"],
            vec!["devices", "--limit", "5000"],
            vec!["wait-signal", &id, "", "available"],
            vec!["wait-signal", &id, "known", "unknown"],
            vec!["wait-signal", &id, "known", "available", "0"],
            vec!["wait-signal", &id, "known", "available", "91"],
            vec!["wait-signal", &id, "known", "available", "5", "5"],
            vec!["signal", &id, "sid", "invalid"],
            vec!["map", &id, "sid", "65536"],
            vec!["unmap", &id, "sid", "43600", "--mapping-id"],
            vec!["trust", &id],
            vec!["map", &id, "sid", "+4100"],
            vec!["map", &id, "sid", "23"],
            vec!["map", &id, "sid", "004100"],
            vec!["unmap", &id, "sid", "0"],
        ] {
            let failure = error(
                parse_action(&argv)
                    .err()
                    .context("invalid arguments accepted")?,
            );
            assert_eq!(failure["ok"], false);
            assert!(failure["code"].is_string() && failure["next"].is_string());
        }
        let caps: Value = serde_json::from_str(&cli(vec!["--help".into(), "--json".into()])?)?;
        assert_eq!(caps["capabilities"]["terminal"], false);
        assert_eq!(caps["max_wait_seconds"], agent::MAX_WAIT);
        assert_eq!(caps["capabilities"]["session"], true);
        assert_eq!(caps["capabilities"]["devices"], true);
        assert_eq!(caps["capabilities"]["ready_filter"], true);
        assert_eq!(caps["capabilities"]["wait_signal"], true);
        assert_eq!(
            wait_seconds(&parse_action(&["wait-signal", &id, "known", "received"])?),
            8
        );
        assert!(matches!(
            parse_action(&["wait-signal", &id, "known", "none", "5"])?,
            Action::WaitSignal {
                value: Signal::None,
                wait_seconds: 5,
                ..
            }
        ));
        assert!(matches!(
            parse_action(&["devices", "--limit", "2", "--ready"])?,
            Action::Devices {
                ready: true,
                online: false,
                limit: 2,
                ..
            }
        ));
        let compatible = serde_json::to_value(parse_action(&["devices", "--online"])?)?;
        assert!(compatible.get("ready").is_none());
        Ok(())
    }

    #[test]
    fn crashed_owner_endpoint_is_not_reused_if_startup_fails() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let stub = temp.path().join("running.bin");
        let id = temp.path().join("identity.bin");
        std::fs::write(&stub, b"stale")?;
        std::fs::write(&id, b"damaged")?;
        assert!(Instance::open(temp.path().to_owned()).is_err());
        assert!(!stub.exists());
        assert_eq!(std::fs::read(id)?, b"damaged");
        assert!(store::try_exclusive(temp.path())?.is_some());
        Ok(())
    }

    #[test]
    fn abandoned_cli_wait_returns_capacity_without_waiting_for_timeout() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let app = Instance::open(temp.path().into())?;
        let local: Local = store::read(&temp.path().join("running.bin"))?.unwrap();
        let id = "2".repeat(64);
        let session = "0".repeat(32);
        {
            let mut s = app.node.state();
            let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 41866);
            let peer = crate::identity::Peer {
                name: "临时测试机".into(),
                os: "linux".into(),
                cert: String::new(),
                addr: Some(addr),
            };
            s.links.insert(
                id.clone(),
                crate::state::Link::new(peer, true, session.clone(), false, addr),
            );
        }
        app.rt.block_on(async {
            let mut io = TcpStream::connect((Ipv4Addr::LOCALHOST, local.port)).await?;
            write_frame(
                &mut io,
                &Envelope {
                    token: local.token,
                    action: Action::Inspect {
                        id,
                        session: Some(session),
                        wait_seconds: 90,
                    },
                },
                COMMAND_LIMIT,
            )
            .await?;
            let slots = &app.node.wait_slots;
            let wait_for = |n| async move {
                while slots.available_permits() != n {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            timeout(Duration::from_secs(2), wait_for(11)).await?;
            drop(io);
            timeout(Duration::from_secs(2), wait_for(12)).await?;
            Ok::<_, anyhow::Error>(())
        })?;
        Ok(())
    }

    #[test]
    fn local_calls_require_owner_and_cannot_grant() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let app = Instance::open(temp.path().into())?;
        let local =
            || -> Result<Local> { Ok(store::read(&temp.path().join("running.bin"))?.unwrap()) };
        let v = app.rt.block_on(send(local()?, Action::Snapshot))?;
        assert_eq!(v["id"], app.node.state().me.id);
        assert!(app
            .rt
            .block_on(send(
                local()?,
                Action::Listen {
                    ip: Ipv4Addr::LOCALHOST,
                    port: 0,
                    reopen: true,
                    trusted_only: false
                }
            ))
            .is_err());
        let mut stale = local()?;
        stale.token = "wrong".into();
        assert!(app.rt.block_on(send(stale, Action::Snapshot)).is_err());
        drop(app);
        assert!(!temp.path().join("running.bin").exists());
        Ok(())
    }
}
