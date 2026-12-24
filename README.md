# GP Connect for COSMIC

[![CI](https://github.com/gumbarros/GlobalProtectCosmic/actions/workflows/ci.yml/badge.svg)](https://github.com/gumbarros/GlobalProtectCosmic/actions/workflows/ci.yml)

A GlobalProtect VPN app for the COSMIC desktop, written in Rust with [libcosmic](https://github.com/pop-os/libcosmic). It uses [OpenConnect](https://www.infradead.org/openconnect/) and the libraries from [yuezk's GlobalProtect-openconnect](https://github.com/yuezk/GlobalProtect-openconnect).

![Disconnected](docs/disconnected.png) ![Connected](docs/connected.png)

![Sign-in](docs/sign-in.png) ![Gateway selection](docs/gateways.png)

More screenshots: [options](docs/options.png), [wide layout](docs/wide.png). All of them use example data.

This project is not affiliated with or endorsed by Palo Alto Networks, System76 or the GlobalProtect-openconnect project.

## Features

- Connect through a portal or directly to a gateway
- Choose a gateway after sign-in, or try them automatically in priority order
- Sign in with a password, a one-time code or your browser
- See the gateway, transport, connection time and traffic
- Saved servers, each with its own options
- Optional system tray icon with Connect and Disconnect
- HIP reports, and an option to disable DTLS and ESP

## Install

Download the `.deb` from the [latest release](https://github.com/gumbarros/GlobalProtectCosmic/releases/latest), then install it from the folder you saved it in:

```sh
sudo apt install ./globalprotect-cosmic_*_amd64.deb
```

The package is built for amd64 on Ubuntu 26.04, the base of Pop!_OS 26.04. Older releases are not supported.

gpclient is no longer needed. Some portals only accept sign-in through an embedded window. For those, also install [GlobalProtect-openconnect](https://github.com/yuezk/GlobalProtect-openconnect#installation), which provides `gpauth`.

If you are upgrading from 0.1, disconnect the VPN first.

## Use

1. Enter the portal hostname, or switch to **Gateway** for a direct connection.
2. Click **Connect** and sign in, either in the app or in the window that opens.
3. If the portal offers several gateways, choose one from the list. **Auto select** skips this step.
4. Approve the administrator prompt, which allows the system service to start the VPN.
5. Click **Disconnect** to end the session.

Closing the app leaves the VPN running. To keep the app in the tray when you close its window, turn on **Options → Show in system tray**.

If a connection fails, `journalctl -u globalprotect-cosmic` shows what the system service did.

## How it works

The app signs in as your user. It then passes the gateway session to a small root service over D-Bus, and the service runs the tunnel. The service starts on demand, checks callers with polkit, and exits when no VPN is active.

## Stored data

Servers, options and discovered gateways are saved in `~/.config/globalprotect-cosmic/profiles.json`, or under `$XDG_CONFIG_HOME` if it is set. Passwords and codes are not saved to disk.

## Limitations

- "Connected" means that the gateway accepted the tunnel. It does not check that a particular server behind it is reachable.
- One VPN session at a time.
- Internal gateways that work without a tunnel are not supported.
- Client certificates are not supported.
- Sign-in verifies the gateway's TLS certificate, but the upstream OpenConnect wrapper (3.8.0) accepts an invalid certificate when it opens the tunnel. Version 0.1 behaved the same way through gpclient.

## Build from source

Install a recent stable Rust toolchain, the [libcosmic build dependencies](https://github.com/pop-os/libcosmic#building) and the packages listed in [setup-build.sh](.github/setup-build.sh). To build the Debian package, install [cargo-deb](https://github.com/kornelski/cargo-deb) and run `cargo deb --locked`. The app needs its system service, so install the package once before using `cargo run --locked`.

Before opening a pull request:

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --bins --examples && tests/e2e.py
```

The last command connects to a fake gateway inside private namespaces. It needs `python3-dbus`, `python3-gi` and permission to create user namespaces. Browser sign-in, ESP and DNS changes still need testing against a VPN you are authorized to use.

## Release

Update `version` in `Cargo.toml` and `Cargo.lock`, commit, then push a matching tag such as `v0.2.0`. GitHub Actions builds the package and publishes it to GitHub Releases.

## License

[GPL-3.0](LICENSE). Versions before 0.2.0 were released under the MIT license. `assets/vpnc-script` comes from the [vpnc-scripts](https://gitlab.com/openconnect/vpnc-scripts) project under GPL-2.0-or-later, and OpenConnect is licensed under LGPL-2.1.
