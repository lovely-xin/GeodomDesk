#!/usr/bin/env python3
"""Single source of truth for GeodomDesk client Rust regression tests."""
import argparse
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

SOURCE_DIR = Path(__file__).resolve().parents[2] / "source"

# Shared librustdesk --lib filter prefixes (Windows & Linux CI).
LIB_FILTERS = [
    "terminal_exec::",
    "server::terminal_service::",
    "ui_cm_interface::tests::",
    "auth_2fa::tests::",
    "client::audio_state_tests::",
    "client::voice_call::tests::",
    "server::audio_service::voice_tests::",
    "client::audio_format_tests::",
    "client::login_method::tests::",
    "client::clipboard_worker_exit",
    "clipboard::clipboard_listener::recoverable_",
    "clipboard_file::tests::",
    "client::connection_diagnostics::",
    "client::transport_race::",
    "client::peer_online::tests::",
    "client::native_udp_probe_tests::",
    "geodomdesk_relay_probe::imp::tests::",
    "client::webrtc_race_tests::",
    "client::retry_tests::",
    "client::ui_input::tests::",
    "ui_session_interface::round_tests::",
    "ui_session_interface::port_forward_args_require_two_valid_ports_before_listening",
    "port_forward_mux::",
    "server::connection::test::tcp_pending_manual_disconnect_has_a_one_second_grace_period",
    "server::connection::test::display_snapshot_only_refreshes_new_or_unknown_layouts",
    "receives_manual_disconnect_reason",
    "ipc::portable::tests::",
    "ipc::config_tests::",
    "ipc::test::maintenance_requires_explicit_idle_confirmation",
    "ipc::unix_credentials::tests::",
    "platform::gtk_sudo::tests::",
    "platform::linux::terminal::tests::",
    "platform::windows::installer_handoff::tests::update_",
    "platform::windows::tests::service_",
    "platform::windows::tests::sas_",
    "platform::windows::tests::default_printer_",
    "server::connection::linux_terminal::tests::",
    "server::connection::held_input::tests::",
    "server::connection::input_queue::tests::",
    "server::connection::android_input::tests::",
    "server::connection::video_output::tests::",
    "client::auto_login_tests::",
    "geodomdesk_update::tests::",
    "flutter::sessions::tests::",
    "flutter::display_target_tests::",
    "flutter::rgba_slot::tests::",
    "server::connection::test::session_scope_",
    "flutter::async_tasks::tests::",
    "ipc::ipc_auth::tests::",
    "server::portable_service::",
    "server::uinput::service::session_tests::",
    "platform::linux::desktop::tests::",
    "tray::linux::tests::",
    "port_forward::",
    "rendezvous_mediator::tests::",
    "rendezvous_mediator::direct_access_never_wraps_an_invalid_port",
    "kcp_stream::tests::",
    "server::display_service::pending_restore_publishes_only_the_latest_display_list",
    "server::input_service::modifier_tests::",
    "server::video_service::",
    "server::video_qos::",
    "client::adaptive_video::",
    "client::io_loop::",
    "client::video_queue::tests::",
    "drm_capturer_tests::",
    "common::tests::",
    "common::media_timing::",
    "hbbs_http::http_client::tests::",
    "hbbs_http::record_upload::tests::",
    "geodomdesk_recent::",
]

# Offline unit test commands for workspace sub-crates that do not need GUI/vcpkg.
SUBCRATE_COMMANDS = [
    [
        "-p", "hbb_common", "--features", "webrtc,isolated-test-config", "--lib", "--",
        "webrtc::tests", "websocket::tests", "tcp::tests", "stream::tests", "direct_reply::",
        "test::test_ipv4", "test::test_ipv6", "proxy::tests::",
        "config::tests::", "config::peer_scope::tests::", "config::permanent_password::tests::",
    ],
    ["-p", "hbb_common", "--test", "cli_config_snapshot", "--test", "recent_peer_directory",
     "--test", "recent_account_actions", "--test", "proxy_transport", "--test", "websocket_proxy"],
    ["-p", "base", "--lib", "--", "fs::"],
    ["-p", "rustdesk-portable-packer", "--bin", "rustdesk-portable-packer"],
    ["-p", "kcp-sys", "--lib"],
]


def resolve_cargo():
    cargo = shutil.which("cargo")
    if cargo:
        return cargo
    exe = "cargo.exe" if sys.platform == "win32" else "cargo"
    candidate = Path.home() / ".cargo/bin" / exe
    return str(candidate) if candidate.is_file() else "cargo"


def run_step(cmd, cwd):
    print("+", " ".join(cmd), flush=True)
    with tempfile.TemporaryDirectory(prefix="geodomdesk-test-") as root:
        env = dict(os.environ, GEODOMDESK_TEST_CONFIG=str(Path(root).resolve()))
        subprocess.run(cmd, cwd=cwd, check=True, env=env)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, default=SOURCE_DIR)
    parser.add_argument("--features", default="",
                        help="Comma/space-separated Cargo features for librustdesk")
    parser.add_argument("--release", action="store_true",
                        help="Run tests in --release profile")
    parser.add_argument("--offline", action="store_true",
                        help="Pass --offline to cargo")
    parser.add_argument("--include-audio-resampler", action="store_true",
                        help="Include Windows audio_resampler::allocation_tests::")
    parser.add_argument("--subcrates-only", action="store_true",
                        help="Run only hbb_common/base/portable/kcp-sys offline tests")
    parser.add_argument("--skip-subcrates", action="store_true",
                        help="Skip workspace sub-crate tests")
    args = parser.parse_args(argv)

    source = args.source.resolve()
    cargo = resolve_cargo()
    base_flags = [cargo, "test", "--locked"]
    if args.release:
        base_flags.append("--release")
    if args.offline:
        base_flags.append("--offline")

    if not args.subcrates_only:
        filters = list(LIB_FILTERS)
        if args.include_audio_resampler:
            filters.append("audio_resampler::allocation_tests::")
        cmd = list(base_flags)
        # The application tests link hbb_common as a dependency, without cfg(test).
        cmd.extend(["--features", f"{args.features.strip()} hbb_common/isolated-test-config".strip()])
        cmd.extend(["--lib", "--", *filters])
        run_step(cmd, source)
        features = set(args.features.replace(",", " ").split())
        media_filters = ["codec::negotiation_tests::", "record::tests::", "android_frame::tests::"]
        if sys.platform == "win32":
            media_filters.append("readback_tests::")
        if sys.platform.startswith("linux"):
            media_filters.append("camera::linux_primary_camera_keeps_the_enumerated_name_and_device_together")
            if "drm" in features:
                media_filters.append("drmtap_dl::tests::")
        if "hwcodec" in features:
            media_filters.append("hwcodec::rgb_tests::")
        media_features = sorted(features & {"drm", "hwcodec", "linux-pkg-config"})
        run_step([*base_flags, "-p", "scrap", "--features", ",".join(media_features),
                  "--lib", "--", *media_filters], source)
        if sys.platform == "win32":
            run_step([*base_flags, "-p", "clipboard", "--lib"], source)
        elif sys.platform.startswith("linux") and "unix-file-copy-paste" in features:
            run_step([*base_flags, "-p", "clipboard", "--features", "unix-file-copy-paste",
                      "--lib"], source)

    if not args.skip_subcrates:
        for extra in SUBCRATE_COMMANDS:
            run_step([*base_flags, *extra], source)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
