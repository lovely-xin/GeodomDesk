use super::{auth, cli, output, stage};
use hbb_common::{
    anyhow::Context,
    bail,
    config::{AbPeer, Config},
    tokio, ResultType,
};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

const PAGE_SIZE: usize = 100;
const MAX_PAGES: usize = 100_000;
type Device = HashMap<&'static str, String>;

#[derive(Deserialize)]
struct RecentPage {
    data: Vec<AbPeer>,
    total: usize,
    snapshot: Option<String>,
}

#[derive(Default)]
struct RecentPages {
    rows: Vec<AbPeer>,
    seen: HashSet<String>,
    version: Option<(usize, Option<String>)>,
    restarted: bool,
}

impl RecentPages {
    fn next_page(&self) -> usize {
        self.rows.len() / PAGE_SIZE + 1
    }

    fn append(&mut self, mut page: RecentPage) -> ResultType<bool> {
        // A rename or reorder can change a page without changing the total.
        // Restart once within the original deadline, never mix two snapshots.
        if let Some((total, snapshot)) = &self.version {
            if page.total != *total || &page.snapshot != snapshot {
                if self.restarted {
                    bail!("Recent device list changed while it was being read");
                }
                *self = Self {
                    restarted: true,
                    ..Default::default()
                };
                return Ok(false);
            }
        } else {
            self.version = Some((page.total, page.snapshot.take()));
        }
        validate_page(&page, self.rows.len(), &mut self.seen)?;
        self.rows.extend(page.data);
        Ok(self.rows.len() == page.total)
    }
}

#[derive(PartialEq, Eq, Debug)]
enum RecentResponse {
    Available,
    Unsupported,
    Unauthorized,
    Failed,
}

fn recent_status(status: u16) -> RecentResponse {
    match status {
        200 => RecentResponse::Available,
        404 | 405 | 501 => RecentResponse::Unsupported,
        401 | 403 => RecentResponse::Unauthorized,
        _ => RecentResponse::Failed,
    }
}

async fn cloud_recent(token: &str) -> ResultType<Option<Vec<AbPeer>>> {
    let mut pages = RecentPages::default();
    loop {
        let page = pages.next_page();
        // Older servers ignore the projection and return the legacy row shape.
        let action = format!("recent/peers?current={page}&pageSize={PAGE_SIZE}&view=devices");
        let (status, body) =
            crate::common::post_terminal_account(&action, "{}".to_owned(), Some(token)).await?;
        match recent_status(status) {
            RecentResponse::Available => {}
            RecentResponse::Unsupported if page == 1 => return Ok(None),
            RecentResponse::Unauthorized => {
                return Err(stage::wrap(
                    hbb_common::anyhow::anyhow!("GeodomDesk session expired or was rejected"),
                    "account_auth",
                    "not_started",
                ));
            }
            _ => bail!("Recent device service returned HTTP {status}"),
        }
        let response: RecentPage =
            serde_json::from_str(&body).context("Invalid recent device response")?;
        if pages.append(response)? {
            return Ok(Some(pages.rows));
        }
    }
}

fn validate_page(
    page: &RecentPage,
    offset: usize,
    seen: &mut HashSet<String>,
) -> ResultType<()> {
    let total = page.total;
    if total > PAGE_SIZE * MAX_PAGES {
        bail!("Recent device service exceeded its pagination limit");
    }
    if offset > total
        || page.data.len() != (total - offset).min(PAGE_SIZE)
        || page
            .data
            .iter()
            .any(|peer| peer.id.is_empty() || !seen.insert(peer.id.clone()))
    {
        bail!("Recent device list changed while it was being read");
    }
    Ok(())
}

async fn recent_devices(token: &str) -> ResultType<(Vec<Device>, &'static str)> {
    let cloud = tokio::time::timeout(Duration::from_secs(15), cloud_recent(token))
        .await
        .map_err(hbb_common::anyhow::Error::from)
        .and_then(|result| result);
    let unavailable = match cloud {
        Ok(Some(peers)) => {
            return Ok((
                crate::geodomdesk_recent::cli_cloud_peers(peers, token),
                "cloud",
            ));
        }
        Ok(None) => None,
        Err(error) if error.is::<stage::Stage>() => return Err(error),
        Err(error) => Some(error),
    };
    if let Some(peers) = crate::geodomdesk_recent::cli_peers(token, None) {
        if unavailable.is_none() || !peers.is_empty() {
            return Ok((peers, "desktop_cache"));
        }
    }
    if let Some(error) = unavailable {
        // Different tokens can represent the same account. A fresh, verified
        // profile is required before consulting another login's history.
        if let Ok(owner) = tokio::time::timeout(
            Duration::from_secs(2), verified_owner(token),
        ).await {
            if let Some(owner) = owner? {
                if let Some(peers) = crate::geodomdesk_recent::cli_peers(token, Some(&owner)) {
                    if !peers.is_empty() {
                        return Ok((peers, "desktop_cache"));
                    }
                }
            }
        }
        return Err(stage::wrap(error, "recent", "not_started"));
    }
    let owner = verified_owner(token).await?;
    let peers = crate::geodomdesk_recent::cli_peers(token, owner.as_deref()).ok_or_else(|| {
        stage::wrap(
            hbb_common::anyhow::anyhow!(
                "This server does not support cloud recent devices. A matching desktop history is required."
            ),
            "recent",
            "not_started",
        )
    })?;
    Ok((peers, "desktop_cache"))
}

#[derive(Default)]
struct ListOptions {
    online: bool,
    pretty: bool,
    query: Option<String>,
    numeric_id: Option<String>,
    limit: Option<usize>,
}

impl ListOptions {
    fn parse(mut args: impl Iterator<Item = String>) -> ResultType<Option<Self>> {
        let mut options = Self::default();
        while let Some(arg) = args.next() {
            let (flag, inline) = match arg.split_once('=') {
                Some((name @ ("--query" | "--limit"), value)) => (name, Some(value.to_owned())),
                _ => (arg.as_str(), None),
            };
            match flag {
                "--recent" | "--json" | "--non-interactive" => {}
                "--online" => options.online = true,
                "--pretty" => options.pretty = true,
                "--query" if options.query.is_none() => {
                    let value = super::input::take_value(flag, inline, &mut args)
                        .context("--query requires text; use --query=TEXT for a leading -- or -h")?;
                    let value = value.trim();
                    if value.is_empty() {
                        bail!("--query requires non-empty text");
                    }
                    if value.chars().all(|c| c.is_ascii_digit() || c.is_whitespace()) {
                        options.numeric_id = Some(cli::parse_device_id(value)?.0);
                    }
                    options.query = Some(value.to_lowercase());
                }
                "--limit" if options.limit.is_none() => {
                    let n = inline
                        .or_else(|| args.next())
                        .and_then(|v| v.parse::<usize>().ok())
                        .filter(|&n| n > 0)
                        .context("--limit requires a positive integer")?;
                    options.limit = Some(n);
                }
                "--help" | "-h" => return Ok(None),
                _ => bail!("Unknown or repeated device list option: {arg}"),
            }
        }
        Ok(Some(options))
    }

    fn filter(&self, peers: &mut Vec<Device>, local_id: &str) {
        peers.retain(|peer| peer.get("id").is_some_and(|id| id != local_id) && self.matches(peer));
    }

    fn matches(&self, peer: &Device) -> bool {
        let Some(query) = &self.query else {
            return true;
        };
        if let (Some(id), Some(digits)) = (peer.get("id"), &self.numeric_id) {
            if id.contains(digits.as_str()) {
                return true;
            }
        }
        ["id", "alias", "hostname", "platform"].iter().any(|key| {
            peer.get(*key)
                .is_some_and(|v| v.to_lowercase().contains(query.as_str()))
        })
    }
}

pub(super) async fn run(mut args: impl Iterator<Item = String>) -> ResultType<i32> {
    match args.next().as_deref() {
        Some("list" | "ls") => {}
        Some("--help" | "-h") => {
            cli::print_usage()?;
            return Ok(0);
        }
        _ => bail!(
            "Use device list --recent [--online] [--query TEXT] [--limit N] [--json] [--pretty]"
        ),
    }
    let Some(options) = ListOptions::parse(args)? else {
        cli::print_usage()?;
        return Ok(0);
    };
    let limit = options.limit.unwrap_or(usize::MAX);
    let (_, token) = auth::active_account().map_err(auth::account_error)?;
    let (mut peers, origin) = recent_devices(&token).await?;
    if !peers.is_empty() {
        // SyncConfig replaces process-wide settings. Only use it after the
        // account request has finished, never during a paginated read.
        let local_id = if options.online {
            cli::sync_local_service_config().await;
            Config::get_id_or(String::new())
        } else {
            match crate::ipc::get_config_async("id", 150).await {
                Ok(Some(id)) if !id.is_empty() => id,
                _ => Config::get_id_or(String::new()),
            }
        };
        options.filter(&mut peers, &local_id);
    }
    let mut unchecked = false;
    let mut online_ids = HashSet::new();
    if options.online && !peers.is_empty() {
        let lookup = tokio::time::timeout(Duration::from_secs(12), async {
            // Each presence request opens a TCP connection. Bound request size
            // as the desktop does, and stop after the requested matches.
            let mut batches = peers.chunks(crate::client::peer_online::PRESENCE_BATCH);
            while let Some(batch) = batches.next() {
                let ids: Vec<_> = batch
                    .iter()
                    .filter_map(|peer| peer.get("id").cloned())
                    .collect();
                let (available, _) = crate::client::peer_online::lookup_online_states(ids).await?;
                online_ids.extend(available);
                if online_ids.len() >= limit {
                    unchecked = batches.len() != 0;
                    break;
                }
            }
            Ok::<_, hbb_common::anyhow::Error>(())
        })
        .await
        .map_err(hbb_common::anyhow::Error::from)
        .and_then(|result| result)
        .map_err(|error| stage::wrap(error, "presence", "not_started"));
        lookup?;
    }
    let mut value = list_result(peers, options.online, &online_ids, limit, unchecked);
    value["origin"] = json!(origin);
    if options.pretty {
        output::write_pretty(value)?;
    } else {
        output::write(value)?;
    }
    Ok(0)
}

fn list_result(
    peers: Vec<Device>,
    online: bool,
    online_ids: &HashSet<String>,
    limit: usize,
    unchecked: bool,
) -> serde_json::Value {
    let mut matches = peers
        .into_iter()
        .filter_map(|peer| {
            let id = peer.get("id")?;
            let is_online = online.then(|| online_ids.contains(id));
            if is_online == Some(false) {
                return None;
            }
            Some(json!({
                "id": id,
                "alias": peer.get("alias"),
                "hostname": peer.get("hostname"),
                "platform": peer.get("platform"),
                "online": is_online,
            }))
        });
    let devices: Vec<_> = matches.by_ref().take(limit).collect();
    // A capped presence query can leave later batches unchecked. A single
    // returned row must never be taken as proof of uniqueness in that case.
    let truncated = unchecked || matches.next().is_some();
    let mut result = json!({
        "event": "device_list", "ok": true, "source": "recent",
        "truncated": truncated, "count": devices.len()
    });
    result["devices"] = serde_json::Value::Array(devices);
    result
}

#[cfg(feature = "embedded-ssh")]
async fn verified_owner(token: &str) -> ResultType<Option<String>> {
    let desktop_token = hbb_common::config::LocalConfig::get_option("access_token");
    if token == desktop_token || desktop_token.is_empty() {
        return Ok(None);
    }
    auth::verified_recent_owner(token).await.map(Some)
}

#[cfg(not(feature = "embedded-ssh"))]
async fn verified_owner(_token: &str) -> ResultType<Option<String>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recent_pages_reject_missing_duplicate_or_changing_rows() {
        let mut seen = HashSet::new();
        let page: RecentPage = serde_json::from_value(json!({
            "total": 1, "data": [{"id":"123456781"}]
        }))
        .unwrap();
        assert!(validate_page(&page, 0, &mut seen).is_ok());
        assert!(validate_page(&page, 0, &mut seen).is_err());
        assert!(validate_page(&page, 2, &mut HashSet::new()).is_err());
        let partial = RecentPage {
            snapshot: None,
            total: 3,
            data: page.data,
        };
        assert!(validate_page(&partial, 0, &mut HashSet::new()).is_err());
        let empty = RecentPage {
            snapshot: None,
            total: 0,
            data: vec![],
        };
        assert!(validate_page(&empty, 0, &mut HashSet::new()).is_ok());
    }

    #[test]
    fn paging_restarts_once_on_edits_and_accepts_legacy_servers() {
        let page = |snapshot: Option<&str>, start: usize, count: usize| RecentPage {
            total: PAGE_SIZE + 1,
            snapshot: snapshot.map(str::to_owned),
            data: (start..start + count)
                .map(|n| AbPeer {
                    id: n.to_string(),
                    ..Default::default()
                })
                .collect(),
        };
        let mut pages = RecentPages::default();
        assert!(!pages.append(page(Some("v1"), 0, PAGE_SIZE)).unwrap());
        assert_eq!(pages.next_page(), 2);
        assert!(!pages.append(page(Some("v2"), PAGE_SIZE, 1)).unwrap());
        assert_eq!(pages.next_page(), 1);
        assert!(pages.rows.is_empty());
        assert!(!pages.append(page(Some("v2"), 1, PAGE_SIZE)).unwrap());
        assert!(pages.append(page(Some("v3"), 0, 1)).is_err());

        let mut legacy = RecentPages::default();
        assert!(!legacy.append(page(None, 0, PAGE_SIZE)).unwrap());
        let mut edited = page(None, PAGE_SIZE, 0);
        edited.total -= 1;
        assert!(!legacy.append(edited).unwrap());
        assert_eq!(legacy.next_page(), 1);

        for version in [Some("stable"), None] {
            let mut pages = RecentPages::default();
            assert!(!pages.append(page(version, 1, PAGE_SIZE)).unwrap());
            assert!(pages.append(page(version, 0, 1)).unwrap());
            assert_eq!(pages.rows.len(), PAGE_SIZE + 1);
        }
    }

    #[test]
    fn device_query_excludes_this_host_before_presence_and_limit() {
        let args = ["--query", "same", "--limit", "1"];
        let options = ListOptions::parse(args.into_iter().map(str::to_owned))
            .unwrap()
            .unwrap();
        let mut peers = ["123456781", "123456782"]
            .map(|id| Device::from([("id", id.to_owned()), ("hostname", "same".into())]))
            .to_vec();
        options.filter(&mut peers, "123456781");
        let result = list_result(peers, false, &HashSet::new(), 1, false);
        assert_eq!(result["devices"][0]["id"], "123456782");
        assert_eq!(result["truncated"], false);
    }

    #[test]
    fn query_filters_only_public_fields_before_presence_and_limits_afterwards() {
        let parse = |args: &[&str]| ListOptions::parse(args.iter().map(|s| s.to_string()));
        for invalid in [
            vec!["--limit", "0"],
            vec!["--limit", "-1"],
            vec!["--query", " "],
            vec!["--query", "--online"],
            vec!["--query", "-h"],
            vec!["--limit", "2", "--limit", "1"],
        ] {
            assert!(parse(&invalid).is_err());
        }
        let options = parse(&["--query", " Desk ", "--limit", "1", "--online"])
            .unwrap()
            .unwrap();
        let mut peers: Vec<_> = ["1", "2", "3"]
            .into_iter()
            .map(|id| {
                Device::from([
                    ("id", id.to_owned()),
                    ("hostname", "DESK-office".into()),
                    ("alias", "测试".into()),
                    ("username", "private".into()),
                ])
            })
            .collect();
        assert!(parse(&["--query", "测试"])
            .unwrap()
            .unwrap()
            .matches(&peers[0]));
        assert!(!parse(&["--query", "private"])
            .unwrap()
            .unwrap()
            .matches(&peers[0]));
        let all = list_result(peers.clone(), false, &HashSet::new(), usize::MAX, false);
        assert_eq!(all["count"], 3);
        assert_eq!(all["truncated"], false);
        assert_eq!(all["devices"].as_array().unwrap().len(), 3);
        assert!(all["devices"][0]["online"].is_null());
        peers.retain(|peer| options.matches(peer));
        let result = list_result(
            peers,
            options.online,
            &HashSet::from(["3".into(), "2".into()]),
            options.limit.unwrap(),
            false,
        );
        assert_eq!(result["truncated"], true);
        assert_eq!(result["count"], 1);
        assert_eq!(
            result["devices"],
            json!([{"id":"2","hostname":"DESK-office","alias":"测试","platform":null,"online":true}])
        );
    }

    #[test]
    fn device_query_accepts_literal_option_like_ids_without_consuming_flags() {
        let parse = |args: &[&str]| ListOptions::parse(args.iter().map(|s| s.to_string()));
        let opts = parse(&["--query=--desk12", "--limit=1", "--online"]).unwrap().unwrap();
        assert!(opts.online);
        assert_eq!(opts.limit, Some(1));
        assert!(opts.matches(&Device::from([("id", "--desk12".into())])));
        assert_eq!(parse(&["--query=-h"]).unwrap().unwrap().query.as_deref(), Some("-h"));
        assert!(!opts.matches(&Device::from([("id", "desk12".into())])));
        for args in [
            vec!["--query="], vec!["--limit=0"], vec!["--online=false"],
            vec!["--query=a", "--query", "b"], vec!["--limit", "1", "--limit=2"],
        ] {
            assert!(parse(&args).is_err());
        }
    }

    #[test]
    fn copied_ids_match_without_collapsing_aliases_and_report_partial_presence() {
        let matches = |query: &str, peer: &Device| {
            ListOptions::parse(["--query".to_owned(), query.to_owned()].into_iter())
                .unwrap().unwrap().matches(peer)
        };
        let peer = Device::from([("id", "123456789".into()), ("alias", "123456".into())]);
        assert!(matches("123\u{a0}456 789", &peer));
        assert!(!matches("123 789", &peer));
        let alias = Device::from([("id", "456".into()), ("alias", "123789".into())]);
        assert!(!matches("123 789", &alias));
        let ids = HashSet::from(["123456789".into()]);
        for partial in [true, false] {
            let result = list_result(vec![peer.clone()], true, &ids, 1, partial);
            assert_eq!(result["truncated"], partial);
            assert_eq!(result["count"], 1);
        }
    }

    #[test]
    fn cloud_recent_wire_rows_respect_tombstones_and_expose_only_metadata() {
        let page: RecentPage = serde_json::from_value(json!({
            "total": 2,
            "data": [
                {"id": "123456781", "alias": "Workstation", "platform": "Windows",
                 "hash": "fixture-credential", "geodom_recent": "{\"timestamp\":2}"},
                {"id": "123456782", "geodom_recent": "{\"timestamp\":3,\"removed\":true}"}
            ]
        }))
        .unwrap();
        let peers = crate::geodomdesk_recent::cli_cloud_peers(page.data, "");
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0]["id"], "123456781");
        assert_eq!(peers[0]["alias"], "Workstation");
        assert!(!peers[0].contains_key("hash"));
    }

    #[test]
    fn cloud_may_fall_back_only_when_the_server_lacks_the_endpoint() {
        assert_eq!(recent_status(200), RecentResponse::Available);
        for status in [404, 405, 501] {
            assert_eq!(recent_status(status), RecentResponse::Unsupported);
        }
        for status in [401, 403] {
            assert_eq!(recent_status(status), RecentResponse::Unauthorized);
        }
        for status in [302, 429, 500, 503] {
            assert_eq!(recent_status(status), RecentResponse::Failed);
        }
    }
}
