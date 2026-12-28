#!/usr/bin/env python3
"""Run focused native tests against GeodomDesk source modules."""
import argparse
import base64
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

from release import channel


def default_target_dir():
    configured = os.environ.get("CARGO_TARGET_DIR", "").strip()
    if configured:
        return Path(configured)
    suffix = f"-{os.getuid()}" if hasattr(os, "getuid") else ""
    return Path(tempfile.gettempdir()) / f"geodomdesk-verify-rust-target{suffix}"


def verify(source=None, update_lock=False, target_dir=None, use_cache=True):
    with tempfile.TemporaryDirectory(prefix="geodomdesk-rust-check-") as tmp:
        work = Path(tmp)
        source = source or ROOT.parent / "source"
        crate = work / "crate"
        (crate / "src/update_metadata").mkdir(parents=True)
        (crate / "fixtures").mkdir()
        (crate / "src/config").mkdir()
        (crate / "src/config/peer_file.rs").write_bytes(
            (source / "libs/hbb_common/src/config/peer_file.rs").read_bytes()
        )
        for name in [
            "src/update_metadata.rs",
            "src/geodomdesk_update.rs",
            "src/geodomdesk_auth.rs",
        ]:
            (crate / name).write_bytes((source / name).read_bytes())
        (crate / "src/geodomdesk_import_data.rs").write_bytes(
            (source / "src/geodomdesk_import/data.rs").read_bytes()
        )
        (crate / "src/geodomdesk_relay_probe_logic.rs").write_bytes(
            (source / "src/geodomdesk_relay_probe/logic.rs").read_bytes()
        )
        (crate / "src/geodomdesk_id_policy.rs").write_bytes(
            (source / "libs/hbb_common/src/geodomdesk_id_policy.rs").read_bytes()
        )
        (crate / "src/geodomdesk_clone_guard.rs").write_bytes(
            (source / "libs/hbb_common/src/geodomdesk_clone_guard.rs").read_bytes()
        )
        config_source = (source / "libs/hbb_common/src/config.rs").read_text(encoding="utf-8")
        begin = config_source.index("pub static ref OVERWRITE_SETTINGS:")
        begin = config_source.index(" = ", begin) + 3
        end = config_source.index(";\n", begin)
        fixed = config_source[begin:end]
        server = json.loads(
            (ROOT / "config/client-channel.json").read_text(encoding="utf-8")
        )["server"]
        expected_options = {
            "custom-rendezvous-server": server["host"],
            "key": server["key"],
            "websocket-port": server["websocket_port"],
            "api-server": server["api"],
            "relay-server": server["relay"],
        }
        expected = "".join(
            f"    ({json.dumps(name)}.to_owned(), {json.dumps(value)}.to_owned()),\n"
            for name, value in expected_options.items()
        )
        begin = config_source.index("fn get_or(")
        end = config_source.index("\n#[inline]\npub fn is_incoming_only", begin)
        (crate / "src/server_config_verification.rs").write_text(
            "use std::{collections::HashMap, sync::RwLock};\n"
            + "fn fixed() -> RwLock<HashMap<String, String>> { "
            + fixed
            + " }\n"
            + "fn expected() -> HashMap<String, String> { HashMap::from([\n"
            + expected
            + "]) }\n"
            + config_source[begin:end]
            + """
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn imported_server_values_cannot_override_compiled_settings() {
        let fixed = fixed();
        let defaults = RwLock::new(HashMap::new());
        let compiled = fixed.read().unwrap().clone();
        assert_eq!(compiled, expected());
        let imported = compiled.keys().map(|k| (k.clone(), "old-injected-value".to_owned())).collect();
        for (key, value) in compiled {
            assert_eq!(get_or(&fixed, &imported, &defaults, &key), Some(value));
            assert!(!is_option_can_save(&fixed, &key, &defaults, "user-edited-value"));
        }
    }
    #[test]
    fn personal_password_mode_is_not_locked_or_overwritten() {
        let fixed = fixed();
        let defaults = RwLock::new(HashMap::new());
        let personal = HashMap::from([("verification-method".to_owned(), "use-permanent-password".to_owned())]);
        assert_eq!(get_or(&fixed, &personal, &defaults, "verification-method"), Some("use-permanent-password".to_owned()));
        assert!(is_option_can_save(&fixed, "verification-method", &defaults, "use-temporary-password"));
        assert!(!fixed.read().unwrap().contains_key("password"));
    }
}
""",
            encoding="utf-8",
        )
        policy = source / "src/update_metadata/artifact.rs"
        (crate / "src/update_metadata/artifact.rs").write_bytes(policy.read_bytes())
        common = (source / "src/common.rs").read_text(encoding="utf-8")
        begin = common.index("pub(crate) fn display_version_from_release_id(")
        end = common.index("\nfn clear_software_update_url()", begin)
        parser = common[begin:end]
        client = (source / "src/client.rs").read_text(encoding="utf-8")
        begin = client.index("pub fn check_if_retry(")
        end = client.index("\n#[cfg(test)]", begin)
        retry = client[begin:end]
        (crate / "Cargo.toml").write_text(
            """[package]
name = "geodomdesk-update-verification"
version = "0.0.0"
edition = "2021"
rust-version = "1.85"

[dependencies]
anyhow = "1"
base64 = "0.22"
serde = "1"
serde_derive = "1"
serde_json = "1"
sodiumoxide = "0.2"
url = "=2.5.4"
toml = "0.5"
""",
            encoding="utf-8",
        )
        (crate / "src/lib.rs").write_text(
            """#![allow(dead_code)]
extern crate self as hbb_common;
pub use anyhow;
pub use anyhow::bail;
pub use base64;
pub use sodiumoxide;
pub use toml;
pub type ResultType<T> = anyhow::Result<T>;
fn get_version_number(s: &str) -> i64 {
    s.split('.').filter_map(|n| n.parse::<i64>().ok()).fold(0, |v, n| v * 100000 + n)
}
mod common {
    use crate::{bail, get_version_number, ResultType};
"""
            + parser
            + """
}
mod geodomdesk_update;
mod geodomdesk_auth;
mod config {
    pub mod peer_file;
}
mod geodomdesk_import_data;
#[path = "geodomdesk_relay_probe_logic.rs"]
mod geodomdesk_relay_probe_logic;
mod geodomdesk_id_policy;
mod geodomdesk_clone_guard;
mod server_config_verification;
mod update_metadata;
fn use_ws() -> bool { true }
"""
            + retry
            + """
#[cfg(test)]
mod account_retry_tests {
    use super::*;
    #[test]
    fn account_errors_never_retry_even_on_relay() {
        for message in ["Please log in before starting a remote connection", "Invalid account or password"] {
            for relay in [false, true] {
                assert!(!check_if_retry("error", "Connection Error", message, relay));
            }
        }
    }
    #[test]
    fn preserves_transport_retry_and_offline_handling() {
        assert!(check_if_retry("error", "Connection Error", "Connection reset 10054", true));
        assert!(!check_if_retry("error", "Connection Error", "Remote desktop is offline", false));
        assert!(!check_if_retry("error", "Connection Error", "Incoming only mode", false));
    }
}
""",
            encoding="utf-8",
        )
        release_id = "1.5.2-r102"
        artifacts = []
        for platform, arch, fmt in channel.TARGETS:
            name = channel.file_name(release_id, platform, fmt)
            artifacts.append(
                {
                    "platform": platform,
                    "arch": arch,
                    "format": fmt,
                    "file_name": name,
                    "url": channel.release_url(release_id) + name,
                    "size": 1234,
                    "sha256": "a" * 64,
                }
            )
        seed = bytes(range(32))
        metadata, signature = channel.signed_metadata(
            release_id, "2026-11-04T00:00:00Z", artifacts, seed
        )
        metadata_changelog, _ = channel.signed_metadata(
            release_id,
            "2026-11-04T00:00:00Z",
            artifacts,
            seed,
            changelog="- 修复问题\n- 优化性能",
        )
        fixtures = {
            "valid": json.loads(metadata),
            "valid-changelog": json.loads(metadata_changelog),
        }
        for name, field, value in [
            ("wrong-app", "app", "rustdesk"),
            ("wrong-package", "package_id", "rustdesk"),
            ("wrong-version", "version", "1.5.3"),
        ]:
            fixtures[name] = {**fixtures["valid"], field: value}
        for name, values in fixtures.items():
            data = channel.stable_json(values)
            signed = {
                **json.loads(signature),
                "signature": base64.b64encode(
                    Ed25519PrivateKey.from_private_bytes(seed).sign(
                        channel.SIGNATURE_CONTEXT + data
                    )
                ).decode(),
            }
            (crate / "fixtures" / f"{name}.json").write_bytes(data)
            (crate / "fixtures" / f"{name}.sig").write_bytes(channel.stable_json(signed))
        verifier_test = """
#[cfg(test)]
mod geodomdesk_contract_tests {
    use super::*;
    fn verify(name: &str, platform: &str, format: &str, key: [u8;32]) -> ResultType<VerifiedUpdateArtifact> {
        let metadata = std::fs::read(format!("fixtures/{name}.json"))?;
        let signature = std::fs::read(format!("fixtures/{name}.sig"))?;
        let keys = [TrustedUpdateKey { key_id: "{KEY_ID}", algorithm: "ed25519", public_key: key }];
        verify_update_metadata_with_options(&metadata, &signature, VerificationOptions {
            requirements: MetadataRequirements { expected_version: "1.5.2", expected_release_id: "1.5.2-r102",
                artifact: UpdateArtifactQuery { platform, arch: if platform == "android" { "aarch64" } else { "x86_64" }, format } },
            expected_package_id: PUBLIC_UPDATE_PACKAGE_ID,
            artifact_url_policy: ArtifactUrlPolicy::ExactPrefix("{BASE_URL}/releases/1.5.2-r102/"),
            trusted_keys: &keys,
        })
    }
    const TEST_KEY: [u8;32] = KEY_BYTES;
    #[test] fn verifies_python_windows_metadata() {
        let verified = verify("valid","windows","exe",TEST_KEY).unwrap();
        assert_eq!(verified.size, 1234);
        assert_eq!(verified.changelog, "");
    }
    #[test] fn verifies_python_metadata_with_changelog() {
        let verified = verify("valid-changelog","windows","exe",TEST_KEY).unwrap();
        assert_eq!(verified.size, 1234);
        assert_eq!(verified.changelog, "- 修复问题\n- 优化性能");
    }
    #[test] fn verifies_python_ubuntu_metadata() { assert!(verify("valid","linux","deb",TEST_KEY).is_ok()); }
    #[test] fn verifies_python_android_metadata() { assert!(verify("valid","android","apk",TEST_KEY).is_ok()); }
    #[test] fn rejects_rustdesk_app() { assert!(verify("wrong-app","windows","exe",TEST_KEY).is_err()); }
    #[test] fn rejects_rustdesk_package() { assert!(verify("wrong-package","windows","exe",TEST_KEY).is_err()); }
    #[test] fn rejects_wrong_version() { assert!(verify("wrong-version","windows","exe",TEST_KEY).is_err()); }
    #[test] fn rejects_wrong_public_key() { assert!(verify("valid","windows","exe",[0;32]).is_err()); }
    #[test] fn rejects_wrong_platform_format() { assert!(verify("valid","windows","deb",TEST_KEY).is_err()); }
}
""".replace("{KEY_ID}", channel.KEY_ID).replace("{BASE_URL}", channel.BASE_URL.rstrip("/")).replace(
            "KEY_BYTES", str(list(channel.public_key(seed)))
        )
        with (crate / "src/update_metadata.rs").open("a", encoding="utf-8") as stream:
            stream.write(verifier_test)
        cargo = shutil.which("cargo")
        if not cargo:
            candidate = Path.home() / ".cargo/bin/cargo"
            cargo = str(candidate) if candidate.is_file() else "cargo"
        lock_path = ROOT / "tests/rust/Cargo.lock"
        if lock_path.exists():
            shutil.copyfile(lock_path, crate / "Cargo.lock")
        env = {**os.environ, "CARGO_RESOLVER_INCOMPATIBLE_RUST_VERSIONS": "fallback"}
        env.setdefault("GEODOMDESK_BUILD_NUMBER", "1")
        if use_cache:
            cache_dir = Path(target_dir) if target_dir else default_target_dir()
            cache_dir.mkdir(parents=True, exist_ok=True)
            env["CARGO_TARGET_DIR"] = str(cache_dir.resolve())
        else:
            env.pop("CARGO_TARGET_DIR", None)
        subprocess.run(
            [cargo, "test", "--manifest-path", str(crate / "Cargo.toml")]
            + (["--locked"] if lock_path.exists() and not update_lock else []),
            cwd=crate,
            check=True,
            env=env,
        )
        if update_lock or not lock_path.exists():
            lock_path.parent.mkdir(exist_ok=True)
            shutil.copyfile(crate / "Cargo.lock", lock_path)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path)
    parser.add_argument("--update-lock", action="store_true")
    parser.add_argument("--target-dir", type=Path,
                        help="Persistent Cargo target directory (defaults to CARGO_TARGET_DIR or temp cache)")
    parser.add_argument("--no-cache", action="store_true",
                        help="Build dependencies fresh inside the temporary crate directory")
    args = parser.parse_args()
    verify(
        args.source.resolve() if args.source else None,
        args.update_lock,
        target_dir=args.target_dir,
        use_cache=not args.no_cache,
    )
