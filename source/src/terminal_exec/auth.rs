use crate::{
    client::{self, Interface},
    trusted_devices::client::Session,
    ui_interface,
};
use hbb_common::{
    anyhow::{anyhow, Context},
    bail,
    config::LocalConfig,
    tokio, ResultType, Stream,
};
use std::{env, io::Write, time::Duration};

const ACCOUNT_PASSWORD: &str = "GEODOMDESK_ACCOUNT_PASSWORD";
const DEVICE_PASSWORD: &str = "GEODOMDESK_DEVICE_PASSWORD";
const ADMIN_PASSWORD: &str = "GEODOMDESK_ADMIN_PASSWORD";
const DEVICE_CODE: &str = "GEODOMDESK_DEVICE_CODE";

#[derive(Clone)]
pub(super) struct Credentials {
    pub(super) username: String,
    pub(super) password: String,
}

pub(super) fn environment_password(name: &str) -> ResultType<Option<String>> {
    match env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(env::VarError::NotUnicode(_)) => bail!("{name} must be valid Unicode"),
    }
}

pub(super) fn prompt_password(name: &str, prompt: &str, non_interactive: bool) -> ResultType<String> {
    if non_interactive {
        bail!("Set {name} for non-interactive use");
    }
    rpassword::prompt_password(prompt).with_context(|| format!("Cannot read password, set {name}"))
}

fn credentials(
    username: String,
    variable: &str,
    prompt: &str,
    non_interactive: bool,
) -> ResultType<Credentials> {
    let username = username.trim();
    if username.is_empty() || username.chars().any(char::is_control) {
        bail!("Invalid login username");
    }
    let password = match environment_password(variable)? {
        Some(password) => password,
        None => prompt_password(variable, prompt, non_interactive)?,
    };
    Ok(Credentials {
        username: username.to_owned(),
        password,
    })
}

pub(super) fn device_password(ask: bool, non_interactive: bool) -> ResultType<String> {
    match environment_password(DEVICE_PASSWORD)? {
        Some(password) => Ok(password),
        None if ask => {
            prompt_password(DEVICE_PASSWORD, "Device access password: ", non_interactive)
        }
        None => Ok(String::new()),
    }
}

pub(super) fn device_code() -> ResultType<String> {
    environment_password(DEVICE_CODE)?
        .filter(|code| !code.is_empty())
        .with_context(|| {
            format!("The target requires two-factor authentication, set {DEVICE_CODE}")
        })
}

// Older Windows peers split the logon name at '\' and otherwise use
// the entire unqualified name as the domain as well as the username.
pub(super) fn windows_admin_name(raw: &str) -> ResultType<String> {
    let name = raw.trim();
    let (domain, user) = name.split_once('\\').unwrap_or((".", name));
    if domain.trim().is_empty()
        || user.trim().is_empty()
        || user.contains('\\')
        || name.chars().any(char::is_control)
        || (!name.contains('\\') && name.contains('@'))
    {
        bail!(r"Use a local Windows administrator name or DOMAIN\user");
    }
    Ok(format!(r"{domain}\{user}"))
}

pub(super) fn admin_credentials(
    username: String,
    non_interactive: bool,
) -> ResultType<Credentials> {
    let admin = credentials(
        username,
        ADMIN_PASSWORD,
        "Windows administrator password: ",
        non_interactive,
    )?;
    if admin.password.is_empty() {
        bail!("A Windows administrator password is required");
    }
    Ok(admin)
}

// A peer's request must never cause an implicit read of ADMIN_PASSWORD.
pub(super) fn prompt_prelogin_admin(id: &str) -> ResultType<Option<Credentials>> {
    write!(
        std::io::stderr(),
        "No Windows user signed in on {id:?}. Run this command with administrator privileges?\n\
         Windows administrator name (Enter to cancel): "
    )?;
    std::io::stderr().flush()?;
    let mut name = String::new();
    std::io::stdin().read_line(&mut name)?;
    if name.trim().is_empty() {
        return Ok(None);
    }
    let username = windows_admin_name(&name)?;
    let password = prompt_password(ADMIN_PASSWORD, "Windows administrator password: ", false)?;
    if password.is_empty() {
        return Ok(None);
    }
    Ok(Some(Credentials { username, password }))
}

pub(super) async fn account_token(
    username: Option<String>,
    non_interactive: bool,
) -> ResultType<String> {
    if let Some(username) = username {
        return request_account_token(username, non_interactive, false).await;
    }
    active_account().map(|(_, token)| token)
}

/// A long-lived process must see sign-out and account switches made by a
/// separate process. Read the same sources for listing, status and dialing.
pub(super) fn active_account() -> ResultType<(&'static str, String)> {
    #[cfg(feature = "embedded-ssh")]
    if let Some((_, token)) = saved_cli_account()? {
        return Ok(("cli", token));
    }
    let token = LocalConfig::get_option_from_file("access_token");
    if !token.is_empty() {
        return Ok(("desktop", token));
    }
    if cfg!(feature = "embedded-ssh") {
        bail!("Not signed in. Run geodomdesk-cli account login --user USER");
    }
    bail!("Sign in to GeodomDesk on this desktop first")
}

async fn request_account_token(
    username: String,
    non_interactive: bool,
    remember: bool,
) -> ResultType<String> {
    let account = credentials(
        username,
        ACCOUNT_PASSWORD,
        "GeodomDesk account password: ",
        non_interactive,
    )?;
    #[cfg(feature = "embedded-ssh")]
    let existing = if remember { None } else { saved_cli_account()? };
    let body = login_body(&account, remember, ui_interface::get_login_device_info());
    let (status, response) = tokio::time::timeout(
        Duration::from_secs(20),
        crate::common::post_terminal_login(serde_json::to_string(&body)?),
    )
    .await
    .context("GeodomDesk account sign-in timed out")??;
    let token = parse_account_response(status, &response)?;
    // A server may return an existing token. Never take ownership of a
    // borrowed desktop or persistent CLI login just to clean up one command.
    if desktop_token(&token) {
        bail!("Account service reused the desktop token for a CLI login");
    }
    #[cfg(feature = "embedded-ssh")]
    if existing.is_some_and(|(_, saved)| token == saved) {
        bail!("Account service reused the saved CLI token for a temporary login");
    }
    Ok(token)
}

fn login_body(
    account: &Credentials,
    remember: bool,
    device: impl serde::Serialize,
) -> serde_json::Value {
    let mut body = serde_json::json!({
        "username": account.username,
        "password": account.password,
        "autoLogin": remember,
        "type": "account",
        "deviceInfo": device,
    });
    if !remember {
        body["session_kind"] = serde_json::json!("cli");
    }
    body
}

fn desktop_token(token: &str) -> bool {
    token == LocalConfig::get_option("access_token")
        || token == LocalConfig::get_option_from_file("access_token")
}

fn parse_account_response(status: u16, response: &str) -> ResultType<String> {
    #[derive(serde_derive::Deserialize)]
    struct Reply {
        r#type: Option<String>,
        access_token: Option<String>,
        error: Option<serde_json::Value>,
    }
    if status != 200 {
        if let Ok(reply) = serde_json::from_str::<Reply>(response) {
            if let Some(error) = reply.error {
                bail!("GeodomDesk account sign-in failed (HTTP {status}): {error}");
            }
        }
        bail!("GeodomDesk account sign-in failed (HTTP {status})");
    }
    let reply: Reply =
        serde_json::from_str(response).context("Invalid GeodomDesk sign-in response")?;
    if let Some(error) = reply.error {
        bail!("GeodomDesk account sign-in was rejected: {error}");
    }
    if reply.r#type.as_deref() != Some("access_token") {
        bail!(
            "GeodomDesk account sign-in requires additional verification, sign in in the app first"
        );
    }
    reply
        .access_token
        .filter(|token| !token.is_empty())
        .context("GeodomDesk sign-in returned no token")
}

pub(super) async fn send_admin_login(
    interface: &impl Interface,
    admin: Credentials,
    trust: &mut Session,
    stream: &mut Stream,
) -> ResultType<()> {
    let login = interface.get_lch();
    if !login
        .read()
        .map_err(|_| anyhow!("Login state unavailable"))?
        .has_terminal_device_password()
    {
        bail!("Administrator terminal login requires a device access password, use --ask-device-password or set {DEVICE_PASSWORD}");
    }
    client::handle_login_from_ui(
        login,
        admin.username,
        admin.password,
        String::new(),
        false,
        trust,
        stream,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::{account_digest, parse_account_response, session_account};

    #[test]
    fn a_session_rejects_logout_or_switching_accounts() {
        let original = account_digest("first-account-fixture");
        assert!(session_account(Ok("first-account-fixture".into()), original).is_ok());
        for token in [
            Ok("second-account-fixture".into()),
            Err(hbb_common::anyhow::anyhow!("signed out")),
        ] {
            let error = session_account(token, original).unwrap_err();
            let (_, phase, state) = super::super::stage::describe(&error);
            assert_eq!(phase, "account_auth");
            assert_eq!(state, "not_started");
        }
    }

    #[test]
    fn only_single_invocations_request_temporary_sessions() {
        let account = super::Credentials { username: "fixture".into(), password: String::new() };
        let temporary = super::login_body(&account, false, ());
        let persistent = super::login_body(&account, true, ());
        assert_eq!(temporary["session_kind"], "cli");
        assert_eq!(temporary["autoLogin"], false);
        assert!(persistent.get("session_kind").is_none());
        assert_eq!(persistent["autoLogin"], true);
    }

    #[test]
    fn account_login_accepts_only_a_successful_token_response() {
        let valid = r#"{"type":"access_token","access_token":"test-token"}"#;
        assert_eq!(parse_account_response(200, valid).unwrap(), "test-token");
        assert!(parse_account_response(401, valid).is_err());
        assert!(
            parse_account_response(200, r#"{"type":"tfa_check","access_token":"test-token"}"#)
                .is_err()
        );
        assert!(parse_account_response(
            200,
            r#"{"type":"access_token","access_token":"test-token","error":"invalid"}"#
        )
        .is_err());
        assert!(
            parse_account_response(200, r#"{"type":"access_token","access_token":""}"#).is_err()
        );
    }
}

#[derive(Clone)]
struct VerifiedProfile {
    // The internal account key is stable across renames. Never send it as a username.
    owner: String,
    login: String,
}

struct VerifiedAccount {
    digest: [u8; 32],
    verified_at: std::time::Instant,
    profile: VerifiedProfile,
}

static ACCOUNT_CACHE: std::sync::OnceLock<std::sync::Mutex<Option<VerifiedAccount>>> =
    std::sync::OnceLock::new();

pub(super) fn account_digest(token: &str) -> [u8; 32] {
    hbb_common::sodiumoxide::crypto::hash::sha256::hash(token.as_bytes()).0
}

pub(super) fn session_account(token: ResultType<String>, expected: [u8; 32]) -> ResultType<String> {
    let token = token.and_then(|token| {
        if account_digest(&token) != expected {
            bail!("GeodomDesk account changed. Start a new CLI session");
        }
        Ok(token)
    });
    token.map_err(|error| super::stage::wrap(error, "account_auth", "not_started"))
}

#[cfg(feature = "embedded-ssh")]
pub(super) async fn verify_ssh_account(token: &str) -> ResultType<()> {
    check_account(token, true).await.map(|_| ())
}

#[cfg(feature = "embedded-ssh")]
pub(super) async fn verify_active_session(token: &str) -> ResultType<()> {
    check_account(token, false).await.map(|_| ())
}

async fn check_account(token: &str, cache_allowed: bool) -> ResultType<VerifiedProfile> {
    if token.is_empty() || token.bytes().any(|byte| !byte.is_ascii_graphic()) {
        return Err(super::stage::wrap(
            anyhow!("GeodomDesk session is missing or invalid. Run account login"),
            "account_auth",
            "not_started",
        ));
    }
    let digest = account_digest(token);
    let cache = ACCOUNT_CACHE.get_or_init(|| std::sync::Mutex::new(None));
    if cache_allowed {
        let guard = cache.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some(cached) = guard.as_ref() {
            if cached.digest == digest && cached.verified_at.elapsed() < Duration::from_secs(60) {
                return Ok(cached.profile.clone());
            }
        }
    }
    let checked = async {
        let (status, body) = tokio::time::timeout(
            Duration::from_secs(10),
            crate::common::post_terminal_account("currentUser", "{}".into(), Some(token)),
        )
        .await
        .context("GeodomDesk account verification timed out")??;
        verified_profile(status, &body)
    }
    .await;
    let mut guard = cache.lock().unwrap_or_else(|poison| poison.into_inner());
    match checked {
        Ok(profile) => {
            *guard = Some(VerifiedAccount {
                digest,
                verified_at: std::time::Instant::now(),
                profile: profile.clone(),
            });
            Ok(profile)
        }
        Err(error) => {
            if guard.as_ref().is_some_and(|cached| cached.digest == digest) {
                *guard = None;
            }
            Err(account_error(error))
        }
    }
}

// A CLI login may belong to another company even on the same desktop.
pub(super) async fn separate_identity(token: &str) -> Option<String> {
    let desktop = LocalConfig::get_option("access_token");
    if !token.is_empty() && token == desktop {
        return None;
    }
    // A profile lookup must not consume the whole terminal/tunnel connection budget.
    let profile = match tokio::time::timeout(Duration::from_secs(2), check_account(token, true)).await {
        Ok(Ok(profile)) => profile,
        _ => {
            hbb_common::log::warn!("CLI account unavailable, using only explicit device credentials");
            return Some(String::new());
        }
    };
    if !desktop.is_empty()
        && LocalConfig::get_option("access_token") == desktop
        && crate::geodomdesk_recent::signed_in_account().as_deref() == Some(profile.owner.as_str())
    {
        None
    } else {
        Some(profile.login)
    }
}

#[cfg(feature = "embedded-ssh")]
pub(super) async fn verified_recent_owner(token: &str) -> ResultType<String> {
    check_account(token, false).await.map(|profile| profile.owner)
}

fn verified_profile(status: u16, body: &str) -> ResultType<VerifiedProfile> {
    let profile = fetch_profile(status, body)?;
    Ok(VerifiedProfile {
        owner: LocalConfig::account_key(body).context("Invalid account identity")?,
        login: profile["name"].as_str().context("Missing account name")?.to_owned(),
    })
}

fn fetch_profile(status: u16, body: &str) -> ResultType<serde_json::Value> {
    if status == 401 || status == 403 {
        bail!("GeodomDesk session expired or rejected (HTTP {status}). Run account login again");
    }
    if status != 200 {
        bail!("GeodomDesk account service returned HTTP {status}; retry later or check server connectivity");
    }
    let value: serde_json::Value =
        serde_json::from_str(body).context("Invalid GeodomDesk account verification response")?;
    if value.get("error").is_some()
        || !value["name"]
            .as_str()
            .is_some_and(|name| !name.trim().is_empty())
    {
        bail!("GeodomDesk account was rejected. Run account login again");
    }
    Ok(value)
}

#[cfg(feature = "embedded-ssh")]
fn account_label(name: &str, display_name: &str) -> String {
    let (login, company) = match name.strip_prefix("极点科技：") {
        Some(login) => (login, "科技"),
        None => (name, "智库"),
    };
    let label = if display_name.is_empty() || display_name == name {
        login
    } else {
        display_name
    };
    format!("{label}（{company}）")
}

#[cfg(feature = "embedded-ssh")]
const ACCOUNT_USAGE: &str = "\
Usage: geodomdesk-cli account login [--user USER] [--non-interactive]
       geodomdesk-cli account status [--json] [--pretty]
       geodomdesk-cli account whoami [--json] [--pretty]
       geodomdesk-cli account logout

Subcommands:
  login    Sign in and save an encrypted CLI token for this account server
  status   Verify the active saved CLI or desktop token and print account details
  logout   Revoke and remove the saved standalone CLI token";

#[cfg(feature = "embedded-ssh")]
const ACCOUNT_LOGIN_USAGE: &str = "\
Usage: geodomdesk-cli account login [--user USER] [--non-interactive]

Options:
  --user USER         GeodomDesk account username (prompted interactively if omitted)
  --non-interactive   Read password from GEODOMDESK_ACCOUNT_PASSWORD; require --user
  -h, --help          Show this help message";

#[cfg(feature = "embedded-ssh")]
pub(super) async fn manage_account(mut args: impl Iterator<Item = String>) -> ResultType<i32> {
    match args.next().as_deref() {
        None | Some("--help" | "-h" | "help") => {
            super::output::line(ACCOUNT_USAGE)?;
        }
        Some("login") => {
            let mut username = None;
            let mut non_interactive = false;
            while let Some(arg) = args.next() {
                let (flag, inline) = match arg.split_once('=') {
                    Some((name, val)) => (name, Some(val.to_owned())),
                    None => (arg.as_str(), None),
                };
                match flag {
                    "--help" | "-h" => {
                        if inline.is_some() {
                            bail!("Option {flag} does not take a value");
                        }
                        super::output::line(ACCOUNT_LOGIN_USAGE)?;
                        return Ok(0);
                    }
                    "--user" if username.is_none() => {
                        let val = match inline {
                            Some(v) => v,
                            None => args.next().context("Missing --user value")?,
                        };
                        if val.trim().is_empty() {
                            bail!("--user must not be empty");
                        }
                        username = Some(val);
                    }
                    "--user" => bail!("Specify --user only once"),
                    "--non-interactive" => {
                        if inline.is_some() {
                            bail!("Option {flag} does not take a value");
                        }
                        non_interactive = true;
                    }
                    _ => bail!("Unknown account login option: {flag}"),
                }
            }
            let username = match username {
                Some(name) => name,
                None => {
                    use std::io::{IsTerminal, Write};
                    if non_interactive || !std::io::stdin().is_terminal() {
                        bail!("Use account login --user USER");
                    }
                    write!(std::io::stderr(), "GeodomDesk account username: ")?;
                    std::io::stderr().flush()?;
                    let mut input = String::new();
                    std::io::stdin().read_line(&mut input)?;
                    let trimmed = input.trim().to_owned();
                    if trimmed.is_empty() {
                        bail!("Use account login --user USER");
                    }
                    trimmed
                }
            };
            let token = request_account_token(username, non_interactive, true)
                .await
                .map_err(account_error)?;
            let result = async {
                verify_active_session(&token).await?;
                save_cli_account(&token).await
            }.await;
            if let Err(error) = result {
                release_temporary(&token).await;
                return Err(error);
            }
            super::output::line("GeodomDesk CLI signed in.")?;
        }
        Some("status" | "whoami") => {
            let mut json = false;
            let mut pretty = false;
            while let Some(flag) = args.next() {
                match flag.as_str() {
                    "--help" | "-h" => {
                        super::output::line(ACCOUNT_USAGE)?;
                        return Ok(0);
                    }
                    "--json" => json = true,
                    "--pretty" => {
                        json = true;
                        pretty = true;
                    }
                    _ => bail!("Unknown account status option: {flag}"),
                }
            }
            let (source, token) = active_account().map_err(account_error)?;
            let (status, body) = tokio::time::timeout(
                Duration::from_secs(10),
                crate::common::post_terminal_account("currentUser", "{}".into(), Some(&token)),
            )
            .await
            .context("GeodomDesk account verification timed out")
            .and_then(|response| response)
            .map_err(account_error)?;
            let profile = fetch_profile(status, &body).map_err(account_error)?;
            let name = profile["name"].as_str().unwrap_or_default().trim();
            let display_name = profile["display_name"].as_str().unwrap_or_default().trim();
            if json {
                let payload = serde_json::json!({
                    "ok": true,
                    "source": source,
                    "name": name,
                    "display_name": display_name,
                });
                if pretty {
                    super::output::write_pretty(payload)?;
                } else {
                    super::output::write(payload)?;
                }
            } else {
                let label = account_label(name, display_name);
                super::output::line(format_args!("Signed in as {label} via {source} session."))?;
            }
        }
        Some("logout") => {
            while let Some(flag) = args.next() {
                match flag.as_str() {
                    "--help" | "-h" => {
                        super::output::line(ACCOUNT_USAGE)?;
                        return Ok(0);
                    }
                    _ => bail!("Unknown account logout option: {flag}"),
                }
            }
            if let Some((saved, token)) = saved_cli_account()? {
                clear_cli_account(&account_path()?, &saved)?;
                if !desktop_token(&token) {
                    revoke_account(&token).await.context(
                        "CLI account cache cleared. The server did not confirm token revocation",
                    )?;
                }
            }
            if LocalConfig::get_option_from_file("access_token").is_empty() {
                super::output::line("GeodomDesk CLI signed out.")?;
            } else {
                super::output::line("GeodomDesk CLI signed out. The desktop sign-in remains available. Check account status before connecting.")?;
            }
        }
        _ => bail!("Use account login, account status, or account logout"),
    }
    Ok(0)
}

pub(super) fn account_error(error: hbb_common::anyhow::Error) -> hbb_common::anyhow::Error {
    super::stage::wrap(error, "account_auth", "not_started")
}

pub(super) async fn release_temporary(token: &str) {
    if desktop_token(token) {
        return;
    }
    #[cfg(feature = "embedded-ssh")]
    if !saved_cli_account().is_ok_and(|saved| saved.is_none_or(|(_, saved)| saved != token)) {
        super::output::notice("Cannot confirm exclusive ownership of the new CLI token, skipping revocation");
        return;
    }
    if !matches!(tokio::time::timeout(Duration::from_secs(3), revoke_account(token)).await, Ok(Ok(()))) {
        // The caller may already have committed a command. Keep its outcome.
        super::output::notice("Account service did not confirm cleanup of the new CLI token");
    }
}

async fn revoke_account(token: &str) -> ResultType<()> {
    let (status, body) = tokio::time::timeout(
        Duration::from_secs(10),
        crate::common::post_terminal_account("logout", "{}".into(), Some(token)),
    )
    .await
    .context("GeodomDesk account sign-out timed out")??;
    if status == 401 || status == 204 {
        return Ok(());
    }
    if status != 200
        || serde_json::from_str::<serde_json::Value>(&body)
            .context("Invalid GeodomDesk sign-out response")?
            .get("error")
            .is_some()
    {
        bail!("GeodomDesk account sign-out failed (HTTP {status})");
    }
    Ok(())
}

#[cfg(feature = "embedded-ssh")]
const MAX_ACCOUNT_BYTES: usize = 32 * 1024;

#[cfg(feature = "embedded-ssh")]
fn account_path() -> ResultType<std::path::PathBuf> {
    let path = hbb_common::config::Config::path("cli-account");
    if !path.is_absolute() {
        bail!("No private client configuration directory");
    }
    Ok(path)
}

#[cfg(feature = "embedded-ssh")]
fn account_authority() -> (String, String) {
    (
        ui_interface::get_api_server(),
        hbb_common::config::Config::get_option("key"),
    )
}

#[cfg(feature = "embedded-ssh")]
fn read_account(path: &std::path::Path) -> ResultType<Option<Vec<u8>>> {
    use std::io::Read;
    let info = match std::fs::symlink_metadata(path) {
        Ok(info) => info,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !info.is_file() {
        bail!("CLI account cache must be a regular file");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if info.permissions().mode() & 0o077 != 0 {
            bail!("CLI account cache permissions must be private");
        }
    }
    let mut content = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_ACCOUNT_BYTES as u64 + 1)
        .read_to_end(&mut content)?;
    if content.len() > MAX_ACCOUNT_BYTES {
        bail!("CLI account cache exceeds its size limit");
    }
    Ok(Some(content))
}

#[cfg(feature = "embedded-ssh")]
pub(super) fn saved_cli_account() -> ResultType<Option<(Vec<u8>, String)>> {
    read_cli_account(&account_path()?, &account_authority())
}

#[cfg(feature = "embedded-ssh")]
fn read_cli_account(
    path: &std::path::Path,
    expected: &(String, String),
) -> ResultType<Option<(Vec<u8>, String)>> {
    let Some(content) = read_account(path)? else {
        return Ok(None);
    };
    let decrypted = hbb_common::password_security::symmetric_crypt(&content, false)
        .map_err(|_| anyhow!("Cannot read CLI account cache. Run account login again"))?;
    let (authority, token): ((String, String), String) = serde_json::from_slice(&decrypted)
        .context("Invalid CLI account cache. Run account login again")?;
    if &authority != expected {
        return Ok(None);
    }
    Ok(Some((content, token)))
}

#[cfg(feature = "embedded-ssh")]
fn private_account_file() -> std::fs::OpenOptions {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

#[cfg(feature = "embedded-ssh")]
fn lock_account(path: &std::path::Path) -> ResultType<std::fs::File> {
    let lock = private_account_file()
        .create(true)
        .truncate(false)
        .open(path.with_extension("account.lock"))?;
    lock.try_lock().context("CLI account cache is busy")?;
    Ok(lock)
}

#[cfg(feature = "embedded-ssh")]
fn clear_cli_account(path: &std::path::Path, expected: &[u8]) -> ResultType<()> {
    let _lock = lock_account(path)?;
    if read_account(path)?.as_deref() != Some(expected) {
        bail!("The CLI login changed. Check account status before signing out");
    }
    std::fs::remove_file(path)?;
    Ok(())
}

#[cfg(feature = "embedded-ssh")]
async fn save_cli_account(token: &str) -> ResultType<()> {
    let path = account_path()?;
    let authority = account_authority();
    std::fs::create_dir_all(path.parent().context("Invalid CLI account cache path")?)?;
    let previous = {
        let _lock = lock_account(&path)?;
        let previous = read_cli_account(&path, &authority)
            .ok()
            .flatten()
            .map(|(_, prev)| prev)
            .filter(|prev| prev != token);
        write_cli_account(&path, &authority, token)?;
        previous
    };
    if let Some(previous) = previous {
        if !desktop_token(&previous) {
            if let Err(error) = revoke_account(&previous).await {
                super::output::notice(format_args!("Signed in, but the previous CLI token could not be revoked: {error:#}"));
            }
        }
    }
    Ok(())
}

#[cfg(feature = "embedded-ssh")]
fn write_cli_account(
    path: &std::path::Path,
    authority: &(String, String),
    token: &str,
) -> ResultType<()> {
    use std::io::Write;
    let content = serde_json::to_vec(&(authority, token))?;
    let protected = hbb_common::password_security::symmetric_crypt(&content, true)
        .map_err(|_| anyhow!("Cannot protect the CLI account cache"))?;
    if protected.len() > MAX_ACCOUNT_BYTES {
        bail!("CLI account cache exceeds its size limit");
    }
    let temporary = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| -> ResultType<()> {
        let mut file = private_account_file().create_new(true).open(&temporary)?;
        file.write_all(&protected)?;
        file.sync_all()?;
        drop(file);
        for attempt in 0..3 {
            match std::fs::rename(&temporary, path) {
                Ok(()) => return Ok(()),
                Err(error) => {
                    if !cfg!(windows) || attempt == 2 {
                        return Err(error.into());
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temporary);
    }
    result
}

#[cfg(all(test, feature = "embedded-ssh"))]
mod ssh_account_tests {
    use super::{read_cli_account, verified_profile, verify_ssh_account, write_cli_account};

    #[test]
    fn company_label_uses_the_verified_login() {
        assert_eq!(super::account_label("同名", "张三"), "张三（智库）");
        assert_eq!(
            super::account_label("极点科技：同名", "张三"),
            "张三（科技）"
        );
        assert_eq!(super::account_label("极点科技：同名", ""), "同名（科技）");
    }

    #[test]
    fn verified_identity_separates_account_key_from_login_and_display() {
        let profile = |name: &str, account: &str| {
            let body = serde_json::json!({"account_id":account, "name":name, "display_name":"Alias"});
            verified_profile(200, &body.to_string())
        };
        let id = "01234567-0123-4123-8123-123456789abc";
        let first = profile("original", id).unwrap();
        let renamed = profile("new", id).unwrap();
        let other = profile("original", "01234567-0123-4123-8123-123456789abd").unwrap();
        assert_eq!(first.owner, renamed.owner);
        assert_ne!(first.owner, other.owner);
        assert_ne!(first.owner, first.login);
        assert_eq!(renamed.login, "new");
        assert!(profile("original", "invalid").is_err());
        assert_eq!(verified_profile(200, r#"{"name":"legacy"}"#).unwrap().owner, "legacy");
    }

    #[test]
    fn account_cache_is_protected_replaceable_and_scoped() {
        hbb_common::sodiumoxide::init().unwrap();
        let root =
            std::env::temp_dir().join(format!("geodom-cli-account-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("account");
        let authority = (
            "https://fixture.invalid".to_owned(),
            "fixture-key".to_owned(),
        );
        let other = (authority.0.clone(), "other-key".to_owned());
        let token = "fixture-token";
        write_cli_account(&path, &authority, token).unwrap();
        let (stored, found) = read_cli_account(&path, &authority).unwrap().unwrap();
        assert_eq!(found, token);
        assert!(!stored
            .windows(token.len())
            .any(|bytes| bytes == token.as_bytes()));
        assert!(read_cli_account(&path, &other).unwrap().is_none());
        write_cli_account(&path, &authority, "replacement-token").unwrap();

        // A stale logout must leave a newer sign-in usable.
        assert!(super::clear_cli_account(&path, &stored).is_err());
        let (fresh, current) = read_cli_account(&path, &authority).unwrap().unwrap();
        assert_eq!(current, "replacement-token");
        super::clear_cli_account(&path, &fresh).unwrap();
        assert!(read_cli_account(&path, &authority).unwrap().is_none());
        std::fs::write(&path, token).unwrap();
        assert!(read_cli_account(&path, &authority).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ssh_requires_an_active_account_response() {
        assert!(verified_profile(200, r#"{"name":"test"}"#).is_ok());
        assert!(verified_profile(401, r#"{"name":"test"}"#).is_err());
        assert!(verified_profile(200, r#"{"name":"test","error":"expired"}"#).is_err());
        assert!(verified_profile(200, r#"{"name":" "}"#).is_err());
        assert!(verified_profile(200, "{}").is_err());
    }

    #[tokio::test]
    async fn absent_account_is_rejected_before_network_access() {
        for token in ["", "foo\r\nbar"] {
            let error = verify_ssh_account(token).await.unwrap_err();
            let (_, phase, state) = super::super::stage::describe(&error);
            assert_eq!((phase, state), ("account_auth", "not_started"));
        }
    }
}
