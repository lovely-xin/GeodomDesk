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

#[derive(Clone, Copy)]
enum Redirects {
    Manual,
    SameOrigin,
    Download,
}

impl Redirects {
    fn allows(self, from: &url::Url, to: &url::Url) -> bool {
        if !to.username().is_empty() || to.password().is_some() {
            return false;
        }
        match self {
            Self::Manual => false,
            Self::SameOrigin => from.origin() == to.origin(),
            Self::Download => to.scheme() == "https",
        }
    }

    fn policy(self) -> reqwest::redirect::Policy {
        if matches!(self, Self::Manual) {
            return reqwest::redirect::Policy::none();
        }
        reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() >= 10 {
                return attempt.error("Too many redirects");
            }
            if attempt.previous().first().is_some_and(|url| self.allows(url, attempt.url())) {
                attempt.follow()
            } else {
                attempt.error("Redirect outside the permitted origin")
            }
        })
    }
}

macro_rules! build_http_client {
    ($builder:expr, $tls_type:expr, $redirects:expr) => {{
        let mut builder = $builder
            .no_proxy()
            .connect_timeout(HTTP_CONNECT_TIMEOUT)
            .redirect($redirects.policy());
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

fn create_http_client(tls_type: TlsType, redirects: Redirects) -> ResultType<SyncClient> {
    build_http_client!(SyncClient::builder().timeout(HTTP_READ_TIMEOUT), tls_type, redirects)
}

pub fn create_http_client_async(tls_type: TlsType) -> ResultType<AsyncClient> {
    async_client(tls_type, Redirects::SameOrigin)
}

pub(crate) fn create_download_client(tls_type: TlsType) -> ResultType<AsyncClient> {
    async_client(tls_type, Redirects::Download)
}

fn async_client(tls_type: TlsType, redirects: Redirects) -> ResultType<AsyncClient> {
    build_http_client!(AsyncClient::builder().read_timeout(HTTP_READ_TIMEOUT), tls_type, redirects)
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

pub(crate) fn needs_api_proxy(url: &url::Url) -> bool {
    url.scheme() == "http" && !is_local_http(url)
}

pub(crate) async fn send_verified_http(
    url: &str,
    method: reqwest::Method,
    prepare: impl Fn(reqwest::RequestBuilder) -> reqwest::RequestBuilder,
) -> ResultType<reqwest::Response> {
    let url_parts = url::Url::parse(url)?;
    if !matches!(url_parts.scheme(), "http" | "https") || needs_api_proxy(&url_parts) {
        bail!("The account API requires HTTPS or encrypted rendezvous");
    }
    let proxy = Config::get_socks();
    let tls_url = get_url_for_tls(url, &proxy);
    let backend = verified_backend(tls_url).unwrap_or(TlsType::Rustls);
    // A 302 can mask a failed write and a 307/308 can replay it.
    let redirects = if method == reqwest::Method::GET {
        Redirects::SameOrigin
    } else {
        Redirects::Manual
    };
    let request = |tls| -> ResultType<_> {
        let client = async_client(tls, redirects)?;
        Ok(prepare(client.request(method.clone(), url)))
    };
    let (backend, response) = match request(backend)?.send().await {
        Ok(response) => (backend, response),
        Err(error) if tls_backend_retry(&error) => match alternate_tls_backend(backend) {
            Some(fallback) => {
                let response = request(fallback)?
                    .send()
                    .await
                    .map_err(reqwest::Error::without_url)?;
                (fallback, response)
            }
            None => return Err(error.without_url().into()),
        },
        Err(error) => return Err(error.without_url().into()),
    };
    upsert_tls_cache(tls_url, backend, false);
    Ok(response)
}

pub fn create_http_client_with_url(url: &str) -> ResultType<SyncClient> {
    blocking_client_for(url, Redirects::SameOrigin)
}

fn blocking_client_for(url: &str, redirects: Redirects) -> ResultType<SyncClient> {
    let proxy = Config::get_socks();
    let tls_url = get_url_for_tls(url, &proxy);
    if let Some(backend) = verified_backend(tls_url) {
        return create_http_client(backend, redirects);
    }
    let client = create_http_client(TlsType::Rustls, redirects)?;
    match client.head(url).send() {
        Ok(_) => upsert_tls_cache(tls_url, TlsType::Rustls, false),
        Err(error) if tls_backend_retry(&error) => {
            let alternative = create_http_client(TlsType::NativeTls, redirects)?;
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
    blocking_client_for(url, Redirects::Download)
}

pub async fn create_http_client_async_with_url_strict(url: &str) -> ResultType<AsyncClient> {
    require_https(url)?;
    let proxy = Config::get_socks();
    let tls_url = get_url_for_tls(url, &proxy);
    if let Some(backend) = verified_backend(tls_url) {
        return create_download_client(backend);
    }
    let client = create_download_client(TlsType::Rustls)?;
    match client.head(url).send().await {
        Ok(_) => upsert_tls_cache(tls_url, TlsType::Rustls, false),
        Err(error) if tls_backend_retry(&error) => {
            let alternative = create_download_client(TlsType::NativeTls)?;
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
    fn only_downloads_may_follow_a_redirect_to_another_origin() {
        let source = url::Url::parse("https://service.invalid/api/login").unwrap();
        let same = source.join("/v2/login").unwrap();
        let cdn = url::Url::parse("https://cdn.invalid/package").unwrap();
        assert!(Redirects::SameOrigin.allows(&source, &same));
        assert!(!Redirects::SameOrigin.allows(&source, &cdn));
        assert!(Redirects::Download.allows(&source, &cdn));
        for endpoint in ["http://service.invalid/api", "https://user@service.invalid/"] {
            let target = url::Url::parse(endpoint).unwrap();
            assert!(!Redirects::SameOrigin.allows(&source, &target));
            assert!(!Redirects::Download.allows(&source, &target));
        }
        let port = url::Url::parse("https://service.invalid:1234/api/login").unwrap();
        assert!(!Redirects::SameOrigin.allows(&source, &port));
    }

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
