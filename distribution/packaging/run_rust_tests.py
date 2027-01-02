#!/usr/bin/env python3
"""Single source of truth for GeodomDesk client Rust regression tests."""
import argparse
import contextlib
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

SOURCE_DIR = Path(__file__).resolve().parents[2] / "source"

# Shared librustdesk --lib filter prefixes (Windows & Linux CI).
LIB_FILTERS = [
    "terminal_exec::",
    "server::terminal_service::",
    "ui_cm_interface::tests::",
    "auth_2fa::tests::",
    "core_main::tests::",
    "keyboard::tests::",
    "client::audio_state_tests::",
    "client::voice_call::tests::",
    "server::audio_service::voice_tests::",
    "client::audio_format_tests::",
    "client::login_method::tests::",
    "client::clipboard_worker_exit",
    "clipboard::clipboard_listener::recoverable_",
    "clipboard::writes::tests::",
    "clipboard::proto::legacy_clipboard_delivery_",
    "clipboard::proto::tests::",
    "clipboard::rgba_tests::",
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
    "server::connection::test::virtual_display_results_are_opt_in_and_refer_to_the_request",
    "server::connection::test::cm_startup_",
    "server::connection::test::file_transfer_detects_lost_manager",
    "receives_manual_disconnect_reason",
    "server::connection::test::service_stop_",
    "ipc::cm::tests::",
    "privacy_mode::tests::",
    "ipc::ipc_drm::",
    "ipc::portable::tests::",
    "client::audio_queue::tests::",
    "ipc::test::maintenance_requires_explicit_idle_confirmation",
    "ipc::unix_credentials::tests::",
    "platform::gtk_sudo::tests::",
    "platform::linux::terminal::tests::",
    "platform::linux::xrandr_tests::",
    "virtual_display_manager::",
    "platform::windows::update::",
    "platform::windows::tests::service_",
    "platform::windows::tests::logon_name_",
    "platform::windows::tests::sas_",
    "platform::windows::tests::default_printer_",
    "server::connection::linux_terminal::tests::",
    "server::connection::held_input::tests::",
    "server::connection::input_queue::tests::",
    "server::connection::android_input::tests::",
    "server::connection::display_control::tests::",
    "server::connection::video_output::tests::",
    "client::auto_login_tests::",
    "geodomdesk_update::tests::",
    "updater::",
    "flutter::sessions::tests::",
    "flutter_ffi::cli_tunnel_record_probe_tests::",
    "flutter::display_target_tests::",
    "flutter::rgba_slot::tests::",
    "server::connection::test::session_scope_",
    "flutter::async_tasks::tests::",
    "ipc::ipc_auth::tests::",
    "server::portable_service::",
    "server::uinput::service::session_tests::",
    "platform::linux::desktop::tests::",
    "tray::linux::tests::",
    "tray::first_tray_click_opens_immediately_and_only_repeats_are_filtered",
    "port_forward::",
    "rendezvous_mediator::tests::",
    "rendezvous_mediator::direct_access_never_wraps_an_invalid_port",
    "kcp_stream::tests::",
    "server::wayland::tests::",
    "server::display_service::",
    "server::service::pending_viewers_",
    "server::input_service::modifier_tests::",
    "server::input_service::cursor_shape_tests::",
    "server::input_service::peer_abs_sample_tests::",
    "server::input_service::cursor_sampler_tests::",
    "whiteboard::client::whiteboard_lifecycle_tests::",
    "server::video_service::",
    "av1_page::tests::",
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
        "webrtc::tests", "websocket::tests", "tcp::tests", "stream::tests",
        "bytes_codec::tests::", "compress::tests::",
        "socket_client::tests::test_nat64_prefix_discovery_and_embedding",
        "test::test_custom_id",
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


@contextlib.contextmanager
def preserve_timing_report(cwd):
    # Cargo 1.85 names reports to the second. Only save a copy on an actual collision.
    directory = cwd / os.environ.get("CARGO_TARGET_DIR", "target") / "cargo-timings"
    stamp = time.strftime("%Y%m%dT%H%M%SZ", time.gmtime())
    report = directory / f"cargo-timing-{stamp}.html"
    previous = None
    try:
        if report.is_file() and not report.is_symlink():
            previous = report.read_bytes()
    except OSError as error:
        print(f"Warning: could not read Cargo timing report: {error}", file=sys.stderr)
    try:
        yield
    finally:
        if previous is not None:
            try:
                if report.read_bytes() != previous:
                    with (directory / f"{report.stem}-{time.time_ns()}.html").open("xb") as backup:
                        backup.write(previous)
            except OSError as error:
                print(f"Warning: could not preserve Cargo timing report: {error}", file=sys.stderr)


def run_step(cmd, cwd):
    print("+", " ".join(cmd), flush=True)
    with tempfile.TemporaryDirectory(prefix="geodomdesk-test-") as root:
        env = dict(os.environ, GEODOMDESK_TEST_CONFIG=str(Path(root).resolve()))
        with preserve_timing_report(cwd) if "--timings" in cmd else contextlib.nullcontext():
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
    parser.add_argument("--timings", action="store_true",
                        help="Write Cargo compilation reports under the target directory")
    parser.add_argument("--include-audio-resampler", action="store_true",
                        help="Include Windows audio_resampler::allocation_tests::")
    subcrates = parser.add_mutually_exclusive_group()
    subcrates.add_argument("--subcrates-only", action="store_true",
                           help="Run only hbb_common/base/portable/kcp-sys offline tests")
    subcrates.add_argument("--skip-subcrates", action="store_true",
                           help="Skip workspace sub-crate tests")
    args = parser.parse_args(argv)

    source = args.source.resolve()
    cargo = resolve_cargo()
    base_flags = [cargo, "test", "--locked"]
    if args.release:
        base_flags.append("--release")
    if args.offline:
        base_flags.append("--offline")
    if args.timings:
        base_flags.append("--timings")

    if not args.subcrates_only:
        filters = list(LIB_FILTERS)
        if args.include_audio_resampler:
            filters.append("audio_resampler::allocation_tests::")
        cmd = list(base_flags)
        # The application tests link hbb_common as a dependency, without cfg(test).
        cmd.extend(["--features", f"{args.features.strip()} hbb_common/isolated-test-config".strip()])
        cmd.extend(["--lib", "--"])
        run_step([*cmd, *filters], source)
        # This test owns the service settings and, on Windows, its IPC listener.
        # Give it a fresh process and its own configuration directory.
        run_step([*cmd, "--exact",
                  "trusted_devices::tests::password_and_configuration_revocation_gate_real_persisted_grants"],
                 source)
        features = set(args.features.replace(",", " ").split())
        media_filters = ["codec::negotiation_tests::", "record::tests::", "android_frame::tests::"]
        if sys.platform == "win32":
            media_filters.append("readback_tests::")
        if sys.platform.startswith("linux"):
            media_filters.append("camera::linux_primary_camera_keeps_the_enumerated_name_and_device_together")
            if "drm" in features:
                media_filters.extend(["drmtap_dl::tests::", "wayland::pipewire::"])
        if "hwcodec" in features:
            media_filters.append("hwcodec::rgb_tests::")
        media_features = features & {"drm", "hwcodec", "linux-pkg-config"}
        if sys.platform == "win32" and {"hwcodec", "vram"} <= features:
            media_features.add("vram")
            media_filters.append("hwcodec::tests::")
        media_features.add("hbb_common/isolated-test-config")
        run_step([*base_flags, "-p", "scrap", "--features", ",".join(sorted(media_features)),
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
