use hbb_common::{
    anyhow::{anyhow, Context},
    bail,
    config::{Config, Socks5Server},
    proxy::{Proxy, ProxyScheme},
    tls::{get_cached_tls_accept_invalid_cert, get_cached_tls_type, is_plain, upsert_tls_cache, TlsType},
    ResultType,
};
use reqwest::{blocking::Client as SyncClient, Client as AsyncClient};
use std::time::Duration;

const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const HTTP_READ_TIMEOUT: Duration = Duration::from_secs(30);

fn configured_proxy() -> ResultType<Option<reqwest::Proxy>> {
    let Some(config) = Config::get_socks() else {
        return Ok(None);
    };
    let proxy = Proxy::from_conf(&config, None).map_err(|_| anyhow!("Invalid HTTP proxy configuration"))?;
    let address = match &proxy.intercept {
        ProxyScheme::Http { host, .. } => format!("http://{host}"),
        ProxyScheme::Https { host, .. } => format!("https://{host}"),
        ProxyScheme::Socks5 { addr, .. } => format!("socks5://{addr}"),
    };
    let mut client_proxy = reqwest::Proxy::all(address).context("Cannot configure the HTTP proxy")?;
    if let Some(auth) = proxy.intercept.maybe_auth() {
        if !auth.username().is_empty() && !auth.password().is_empty() {
            client_proxy = client_proxy.basic_auth(auth.username(), auth.password());
        }
    }
    Ok(Some(client_proxy))
}

macro_rules! build_http_client {
    ($builder:expr, $tls_type:expr) => {{
        let mut builder = $builder.no_proxy().connect_timeout(HTTP_CONNECT_TIMEOUT)
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= 10 {
                    return attempt.error("Too many redirects");
                }
                if attempt.previous().last().is_some_and(|url| url.scheme() == "https")
                    && attempt.url().scheme() != "https"
                {
                    return attempt.error("HTTPS cannot redirect to an unencrypted URL");
                }
                attempt.follow()
            }));
        builder = match $tls_type {
            TlsType::Plain => builder,
            TlsType::NativeTls => builder.use_native_tls(),
            TlsType::Rustls => {
                #[cfg(any(target_os = "android", target_os = "ios"))]
                {
                    let config = hbb_common::verifier::client_config(false)?;
                    builder.use_preconfigured_tls(config)
                }
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                builder.use_rustls_tls()
            }
        };
        if let Some(proxy) = configured_proxy()? {
            builder = builder.proxy(proxy);
        }
        Ok(builder.build()?)
    }};
}

fn create_http_client(tls_type: TlsType) -> ResultType<SyncClient> {
    // The blocking client uses this timeout for each network wait, including
    // reads from the response, so long downloads can keep making progress.
    build_http_client!(SyncClient::builder().timeout(HTTP_READ_TIMEOUT), tls_type)
}

pub fn create_http_client_async(tls_type: TlsType) -> ResultType<AsyncClient> {
    build_http_client!(AsyncClient::builder().read_timeout(HTTP_READ_TIMEOUT), tls_type)
}

pub fn get_url_for_tls<'a>(url: &'a str, proxy_conf: &'a Option<Socks5Server>) -> &'a str {
    if is_plain(url) {
        if let Some(conf) = proxy_conf {
            if conf.proxy.starts_with("https://") {
                return &conf.proxy;
            }
        }
    }
    url
}

fn verified_backend(tls_url: &str) -> Option<TlsType> {
    if is_plain(tls_url) {
        return Some(TlsType::Plain);
    }
    get_cached_tls_type(tls_url)
        .filter(|_| get_cached_tls_accept_invalid_cert(tls_url) == Some(false))
}

pub(crate) fn alternate_tls_backend(backend: TlsType) -> Option<TlsType> {
    match backend {
        TlsType::Rustls => Some(TlsType::NativeTls),
        TlsType::NativeTls => Some(TlsType::Rustls),
        TlsType::Plain => None,
    }
}

fn is_local_http(url_parts: &url::Url) -> bool {
    url_parts.scheme() == "http"
        && url_parts.host_str().is_some_and(|host| {
            host.eq_ignore_ascii_case("localhost")
                || host
                    .trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .ok()
                    .is_some_and(|ip| ip.is_loopback())
        })
}

pub(crate) fn tls_backend_retry(error: &reqwest::Error) -> bool {
    error.is_connect() && !error.is_timeout()
}

pub(crate) async fn send_verified_http(
    url: &str,
    request: impl Fn(AsyncClient) -> reqwest::RequestBuilder,
) -> ResultType<reqwest::Response> {
    let url_parts = url::Url::parse(url)?;
    if url_parts.scheme() != "https" && !is_local_http(&url_parts) {
        bail!("The account API requires HTTPS or encrypted rendezvous");
    }
    let proxy = Config::get_socks();
    let tls_url = get_url_for_tls(url, &proxy);
    let backend = verified_backend(tls_url).unwrap_or(TlsType::Rustls);
    let (backend, response) = match request(create_http_client_async(backend)?).send().await {
        Ok(response) => (backend, response),
        Err(error) if tls_backend_retry(&error) => match alternate_tls_backend(backend) {
            Some(fallback) => {
                let response = request(create_http_client_async(fallback)?).send().await?;
                (fallback, response)
            }
            None => return Err(error.into()),
        },
        Err(error) => return Err(error.into()),
    };
    upsert_tls_cache(tls_url, backend, false);
    Ok(response)
}

pub fn create_http_client_with_url(url: &str) -> ResultType<SyncClient> {
    let proxy = Config::get_socks();
    let tls_url = get_url_for_tls(url, &proxy);
    if let Some(backend) = verified_backend(tls_url) {
        return create_http_client(backend);
    }
    let client = create_http_client(TlsType::Rustls)?;
    match client.head(url).send() {
        Ok(_) => upsert_tls_cache(tls_url, TlsType::Rustls, false),
        Err(error) if tls_backend_retry(&error) => {
            let alternative = create_http_client(TlsType::NativeTls)?;
            if alternative.head(url).send().is_ok() {
                upsert_tls_cache(tls_url, TlsType::NativeTls, false);
                return Ok(alternative);
            }
        }
        Err(_) => {}
    }
    Ok(client)
}

fn require_https(url: &str) -> ResultType<()> {
    if url::Url::parse(url)?.scheme() != "https" {
        bail!("Strict HTTP client requires HTTPS");
    }
    Ok(())
}

pub fn create_http_client_with_url_strict(url: &str) -> ResultType<SyncClient> {
    require_https(url)?;
    create_http_client_with_url(url)
}

pub async fn create_http_client_async_with_url_strict(url: &str) -> ResultType<AsyncClient> {
    require_https(url)?;
    let proxy = Config::get_socks();
    let tls_url = get_url_for_tls(url, &proxy);
    if let Some(backend) = verified_backend(tls_url) {
        return create_http_client_async(backend);
    }
    let client = create_http_client_async(TlsType::Rustls)?;
    match client.head(url).send().await {
        Ok(_) => upsert_tls_cache(tls_url, TlsType::Rustls, false),
        Err(error) if tls_backend_retry(&error) => {
            let alternative = create_http_client_async(TlsType::NativeTls)?;
            if alternative.head(url).send().await.is_ok() {
                upsert_tls_cache(tls_url, TlsType::NativeTls, false);
                return Ok(alternative);
            }
        }
        Err(_) => {}
    }
    Ok(client)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alternate_tls_backend_flips_verified_backends_only() {
        assert!(matches!(
            alternate_tls_backend(TlsType::Rustls),
            Some(TlsType::NativeTls)
        ));
        assert!(matches!(
            alternate_tls_backend(TlsType::NativeTls),
            Some(TlsType::Rustls)
        ));
        assert!(alternate_tls_backend(TlsType::Plain).is_none());
    }

    #[test]
    fn is_local_http_allows_localhost_and_loopback_ips_only() {
        for allowed in [
            "http://localhost/api/login",
            "http://LOCALHOST:21114/api/login",
            "http://127.0.0.1:21114/api/login",
            "http://[::1]:21114/api/login",
        ] {
            let parsed = url::Url::parse(allowed).unwrap();
            assert!(is_local_http(&parsed), "expected local http: {allowed}");
        }
        for rejected in [
            "https://localhost/api/login",
            "http://localhost.example.com/api/login",
            "http://example.com/api/login",
            "http://192.168.1.10/api/login",
        ] {
            let parsed = url::Url::parse(rejected).unwrap();
            assert!(!is_local_http(&parsed), "expected rejected: {rejected}");
        }
    }
}
