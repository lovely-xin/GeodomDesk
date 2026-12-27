#[cfg(not(target_os = "ios"))]
mod logic;

#[cfg(not(target_os = "ios"))]
mod imp {
    use super::logic::{
        build_heartbeat_probe_payload_full, build_probe_payload_full, cap_candidates,
        clamp_probe_interval, filter_reportable_failures, interleave_addrs, jittered_secs,
        next_backoff_secs, normalize_probe_target, parse_heartbeat_probes, parse_probe_response,
        summarize_samples, ProbeMeasurementBatch, ProbeStats,
    };
    use crate::common::API_LOG_INTERVAL;
    use hbb_common::{
        config::{self, Config, RELAY_PORT},
        futures::{
            stream::{self, FuturesUnordered},
            StreamExt,
        },
        log,
        tokio::{self, sync::mpsc},
    };
    use std::{
        collections::HashMap,
        net::SocketAddr,
        sync::OnceLock,
        time::{Duration, Instant},
    };

    const INITIAL_PROBE_DELAY: Duration = Duration::from_millis(1500);
    const DEFAULT_PROBE_INTERVAL_SECS: u64 = 120;
    const FAILURE_WAKE_DEBOUNCE: Duration = Duration::from_secs(5);
    const NETWORK_WAKE_DEBOUNCE: Duration = Duration::from_secs(5);
    const PROBE_DNS_TIMEOUT: Duration = Duration::from_millis(1500);
    const PROBE_TCP_TIMEOUT: Duration = Duration::from_millis(1500);
    const HAPPY_EYEBALLS_STAGGER: Duration = Duration::from_millis(100);
    const PROBE_SAMPLES: usize = 3;
    const SAMPLE_GAP: Duration = Duration::from_millis(60);
    const MAX_PROBE_CANDIDATES: usize = 16;
    const MAX_CONCURRENT_PROBES: usize = 6;

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum WakeReason {
        FailureHint(String),
        NetworkChange,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum ProbeMode {
        DirectEndpoint,
        HeartbeatFallback,
    }

    static STARTED: OnceLock<()> = OnceLock::new();
    static WAKE_TX: OnceLock<mpsc::Sender<WakeReason>> = OnceLock::new();

    pub(crate) fn start() {
        STARTED.get_or_init(|| {
            let (tx, rx) = mpsc::channel::<WakeReason>(8);
            let _ = WAKE_TX.set(tx);
            if let Err(err) = std::thread::Builder::new()
                .name("relay-probe".to_owned())
                .spawn(move || run_loop(rx))
            {
                log::debug!("Failed to spawn relay-probe thread: {err}");
            }
        });
    }

    pub(crate) fn report_relay_failure(relay_server: &str) {
        let trimmed = relay_server.trim();
        if trimmed.is_empty() {
            return;
        }
        start();
        if let Some(tx) = WAKE_TX.get() {
            let _ = tx.try_send(WakeReason::FailureHint(trimmed.to_owned()));
        }
    }

    pub(crate) fn notify_network_change() {
        if let Some(tx) = WAKE_TX.get() {
            let _ = tx.try_send(WakeReason::NetworkChange);
        }
    }

    #[tokio::main(flavor = "current_thread")]
    async fn run_loop(mut wake_rx: mpsc::Receiver<WakeReason>) {
        let mut interval_secs = DEFAULT_PROBE_INTERVAL_SECS;
        let mut backoff_secs: Option<u64> = None;
        let mut last_failure_wakes: HashMap<String, Instant> = HashMap::new();
        let mut last_network_wake: Option<Instant> = None;
        let mut last_probe_at: Option<Instant> = None;
        let mut known_ver: u64 = 0;
        let mut cached_servers: Vec<String> = Vec::new();
        let mut mode = ProbeMode::DirectEndpoint;
        let mut round: u64 = 0;
        let mut next_probe_at = Instant::now() + INITIAL_PROBE_DELAY;

        loop {
            let sleep_dur = next_probe_at.saturating_duration_since(Instant::now());
            let mut wake_reason: Option<WakeReason> = None;
            if !sleep_dur.is_zero() {
                tokio::select! {
                    _ = tokio::time::sleep(sleep_dur) => {}
                    maybe_reason = wake_rx.recv() => {
                        let Some(reason) = maybe_reason else { return; };
                        match reason {
                            WakeReason::FailureHint(failed_relay) => {
                                if last_failure_wakes
                                    .get(&failed_relay)
                                    .is_some_and(|at| at.elapsed() < FAILURE_WAKE_DEBOUNCE)
                                {
                                    continue;
                                }
                                if last_failure_wakes.len() >= 32 {
                                    last_failure_wakes.retain(|_, at| at.elapsed() < FAILURE_WAKE_DEBOUNCE);
                                }
                                last_failure_wakes.insert(failed_relay.clone(), Instant::now());
                                wake_reason = Some(WakeReason::FailureHint(failed_relay));
                            }
                            WakeReason::NetworkChange => {
                                if last_network_wake
                                    .is_some_and(|at| at.elapsed() < NETWORK_WAKE_DEBOUNCE)
                                {
                                    continue;
                                }
                                last_network_wake = Some(Instant::now());
                                backoff_secs = None;
                                if known_ver > 0 {
                                    if let Some(at) = last_probe_at {
                                        let min_gap = Duration::from_secs(
                                            super::logic::MIN_PROBE_INTERVAL_SECS,
                                        );
                                        if at.elapsed() < min_gap {
                                            mode = ProbeMode::DirectEndpoint;
                                            next_probe_at = next_probe_at.min(at + min_gap);
                                            continue;
                                        }
                                    }
                                }
                                mode = ProbeMode::DirectEndpoint;
                                wake_reason = Some(WakeReason::NetworkChange);
                            }
                        }
                    }
                }
            }

            round = round.saturating_add(1);
            let id = Config::get_id();
            if !should_run_probe() || id.is_empty() {
                let wait = jittered_secs(interval_secs, &id, round);
                next_probe_at = Instant::now() + Duration::from_secs(wait);
                continue;
            }
            let Some((direct_url, hb_url)) = api_urls() else {
                let wait = jittered_secs(interval_secs, &id, round);
                next_probe_at = Instant::now() + Duration::from_secs(wait);
                continue;
            };
            let uuid = crate::encode64(hbb_common::get_uuid());
            if uuid.is_empty() {
                let wait = jittered_secs(interval_secs, &id, round);
                next_probe_at = Instant::now() + Duration::from_secs(wait);
                continue;
            }

            let immediate_failed_relay = match &wake_reason {
                Some(WakeReason::FailureHint(relay)) => Some(relay.clone()),
                _ => None,
            };

            // On a real connect failure, immediately notify broker with `failed_now`
            // before spending time re-probing so the user's very next retry fails over in < 1s.
            let pre_batch = if let Some(ref failed_relay) = immediate_failed_relay {
                Some(ProbeMeasurementBatch {
                    failed_now: vec![failed_relay.clone()],
                    ..Default::default()
                })
            } else if !cached_servers.is_empty() && wake_reason != Some(WakeReason::NetworkChange)
            {
                let cands = cap_candidates(&cached_servers, MAX_PROBE_CANDIDATES);
                if cands.len() > 1 {
                    Some(probe_candidates(&cands).await)
                } else {
                    None
                }
            } else {
                None
            };

            if pre_batch.is_some() && !should_run_probe() {
                continue;
            }
            let outcome = match mode {
                ProbeMode::DirectEndpoint => {
                    let payload =
                        build_probe_payload_full(&id, &uuid, known_ver, pre_batch.as_ref());
                    match crate::post_request_with_status(direct_url.clone(), payload, "").await {
                        Ok((404 | 405, _)) => {
                            mode = ProbeMode::HeartbeatFallback;
                            fetch_via_heartbeat(
                                &hb_url,
                                &id,
                                &uuid,
                                known_ver,
                                pre_batch.as_ref(),
                                &mut backoff_secs,
                            )
                            .await
                        }
                        Ok((200, body)) => match parse_probe_response(&body) {
                            Some(resp) => {
                                backoff_secs = None;
                                Some((resp.ver, Some(resp.servers), resp.probe_interval_secs))
                            }
                            None => {
                                backoff_secs = Some(next_backoff_secs(backoff_secs));
                                None
                            }
                        },
                        Ok((status, _)) => {
                            let b = next_backoff_secs(backoff_secs);
                            backoff_secs = Some(b);
                            hbb_common::throttled_log!(
                                API_LOG_INTERVAL,
                                debug,
                                "Relay probe returned HTTP {}; retrying in {}s",
                                status,
                                b
                            );
                            None
                        }
                        Err(_) => {
                            let b = next_backoff_secs(backoff_secs);
                            backoff_secs = Some(b);
                            hbb_common::throttled_log!(
                                API_LOG_INTERVAL,
                                debug,
                                "Relay probe endpoint unavailable; backing off {}s",
                                b
                            );
                            None
                        }
                    }
                }
                ProbeMode::HeartbeatFallback => {
                    fetch_via_heartbeat(
                        &hb_url,
                        &id,
                        &uuid,
                        known_ver,
                        pre_batch.as_ref(),
                        &mut backoff_secs,
                    )
                    .await
                }
            };

            if let Some((ver, maybe_servers, maybe_interval)) = outcome {
                let version_changed = ver != known_ver;
                known_ver = ver;
                if let Some(servers) = maybe_servers {
                    cached_servers = servers;
                }
                if let Some(next_int) = maybe_interval {
                    interval_secs = clamp_probe_interval(next_int);
                }
                last_probe_at = Some(Instant::now());

                let need_follow_up_probe =
                    pre_batch.is_none() || version_changed || immediate_failed_relay.is_some();
                if need_follow_up_probe && should_run_probe() {
                    let cands = cap_candidates(&cached_servers, MAX_PROBE_CANDIDATES);
                    if cands.len() > 1 {
                        let measured = probe_candidates(&cands).await;
                        if !measured.rtt.is_empty() && should_run_probe() {
                            match mode {
                                ProbeMode::DirectEndpoint => {
                                    let p = build_probe_payload_full(
                                        &id,
                                        &uuid,
                                        known_ver,
                                        Some(&measured),
                                    );
                                    let _ = crate::post_request_with_status(direct_url, p, "").await;
                                }
                                ProbeMode::HeartbeatFallback => {
                                    let p = build_heartbeat_probe_payload_full(
                                        &id,
                                        &uuid,
                                        known_ver,
                                        Some(&measured),
                                    );
                                    let _ = crate::post_request_with_status(hb_url, p, "").await;
                                }
                            }
                        }
                    }
                }
            }

            let wait_secs = backoff_secs
                .unwrap_or_else(|| jittered_secs(clamp_probe_interval(interval_secs), &id, round));
            next_probe_at = Instant::now() + Duration::from_secs(wait_secs);
        }
    }

    async fn fetch_via_heartbeat(
        hb_url: &str,
        id: &str,
        uuid: &str,
        known_ver: u64,
        batch: Option<&ProbeMeasurementBatch>,
        backoff_secs: &mut Option<u64>,
    ) -> Option<(u64, Option<Vec<String>>, Option<u64>)> {
        if !should_run_probe() {
            return None;
        }
        let payload = build_heartbeat_probe_payload_full(id, uuid, known_ver, batch);
        match crate::post_request_with_status(hb_url.to_owned(), payload, "").await {
            Ok((200, body)) => match parse_heartbeat_probes(&body) {
                Some(hp) => {
                    *backoff_secs = None;
                    Some((hp.ver, hp.servers, hp.probe_interval_secs))
                }
                None => {
                    *backoff_secs = Some(next_backoff_secs(*backoff_secs));
                    None
                }
            },
            _ => {
                *backoff_secs = Some(next_backoff_secs(*backoff_secs));
                None
            }
        }
    }

    fn should_run_probe() -> bool {
        !config::option2bool("stop-service", &Config::get_option("stop-service"))
            && !Config::is_proxy()
            && !config::use_ws()
    }

    fn api_urls() -> Option<(String, String)> {
        let base = crate::common::get_api_server(
            Config::get_option("api-server"),
            Config::get_option("custom-rendezvous-server"),
        );
        if base.is_empty() || crate::is_public(&base) {
            return None;
        }
        let trimmed = base.trim_end_matches('/');
        Some((
            format!("{trimmed}/api/relay/probe"),
            format!("{trimmed}/api/heartbeat"),
        ))
    }

    async fn probe_candidates(candidates: &[String]) -> ProbeMeasurementBatch {
        let mut probes = stream::iter(candidates)
            .map(|endpoint| async move {
                let target = normalize_probe_target(endpoint, RELAY_PORT as u16);
                (endpoint, probe_tcp_target(&target).await)
            })
            .buffer_unordered(MAX_CONCURRENT_PROBES);
        let mut batch = ProbeMeasurementBatch::default();
        while let Some((endpoint, measured)) = probes.next().await {
            if !should_run_probe() {
                return ProbeMeasurementBatch::default();
            }
            if let Some(stats) = measured {
                batch.rtt.insert(endpoint.clone(), stats.rtt_ms);
                if stats.jitter_ms > 0.0 {
                    batch.jitter.insert(endpoint.clone(), stats.jitter_ms);
                }
                if stats.loss > 0.0 {
                    batch.loss.insert(endpoint.clone(), stats.loss);
                }
            } else {
                batch.failed.push(endpoint.clone());
            }
        }
        batch.failed = filter_reportable_failures(&batch.rtt, batch.failed);
        batch
    }

    // Keep staggered dials in this future. Picking a winner or cancelling the
    // batch also drops addresses still waiting for their start time.
    async fn single_tcp_sample(addrs: &[SocketAddr]) -> Option<f64> {
        let mut attempts = FuturesUnordered::new();
        for (idx, &addr) in addrs.iter().enumerate() {
            attempts.push(async move {
                if idx > 0 {
                    tokio::time::sleep(HAPPY_EYEBALLS_STAGGER.saturating_mul(idx as u32)).await;
                }
                if !should_run_probe() {
                    return None;
                }
                let started = Instant::now();
                let dial = tokio::net::TcpStream::connect(addr);
                tokio::time::timeout(PROBE_TCP_TIMEOUT, dial)
                    .await
                    .ok()?
                    .ok()?;
                let ms = (started.elapsed().as_secs_f64() * 1000.0).max(0.1);
                Some((ms * 10.0).round() / 10.0)
            });
        }
        while let Some(sample) = attempts.next().await {
            if sample.is_some() || !should_run_probe() {
                return sample;
            }
        }
        None
    }

    async fn probe_tcp_target(target: &str) -> Option<ProbeStats> {
        let addrs: Vec<SocketAddr> = if let Ok(sa) = target.parse::<SocketAddr>() {
            vec![sa]
        } else {
            if !should_run_probe() {
                return None;
            }
            let Ok(Ok(resolved)) =
                tokio::time::timeout(PROBE_DNS_TIMEOUT, tokio::net::lookup_host(target)).await
            else {
                return None;
            };
            interleave_addrs(resolved, 4)
        };
        if addrs.is_empty() {
            return None;
        }
        let mut samples = Vec::with_capacity(PROBE_SAMPLES);
        for idx in 0..PROBE_SAMPLES {
            if idx > 0 {
                tokio::time::sleep(SAMPLE_GAP).await;
            }
            samples.push(single_tcp_sample(&addrs).await);
            if !should_run_probe() {
                return None;
            }
        }
        summarize_samples(&samples)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[tokio::test]
        async fn cancelling_a_sample_drops_delayed_dials() {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let local = listener.local_addr().unwrap();
            let addrs = [local; 2];
            let mut probe = Box::pin(single_tcp_sample(&addrs));
            assert!(hbb_common::futures::poll!(&mut probe).is_pending());
            // Let the first socket connect without polling the sample to completion.
            tokio::time::timeout(PROBE_TCP_TIMEOUT, listener.accept())
                .await
                .unwrap()
                .unwrap();
            drop(probe);
            tokio::time::pause();
            tokio::time::advance(HAPPY_EYEBALLS_STAGGER).await;
            tokio::task::yield_now().await;
            assert!(tokio::time::timeout(PROBE_TCP_TIMEOUT, listener.accept())
                .await
                .is_err());
        }
    }
}

#[cfg(not(target_os = "ios"))]
pub(crate) use imp::{notify_network_change, report_relay_failure, start};
