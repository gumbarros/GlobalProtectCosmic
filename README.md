# GP Connect for COSMIC

[![CI](https://github.com/gumbarros/GlobalProtectCosmic/actions/workflows/ci.yml/badge.svg)](https://github.com/gumbarros/GlobalProtectCosmic/actions/workflows/ci.yml)

A GlobalProtect VPN app for the COSMIC desktop. It is an independent frontend for [yuezk's gpclient](https://github.com/yuezk/GlobalProtect-openconnect), written in Rust with [libcosmic](https://github.com/pop-os/libcosmic).

![Disconnected](docs/disconnected.png) ![Connected](docs/connected.png)

![Embedded terminal](docs/terminal.png) ![Gateway selection](docs/gateways.png)

More screenshots: [options](docs/options.png), [wide layout](docs/wide.png). All of them use example data.

This project is not affiliated with or endorsed by Palo Alto Networks, System76 or the GlobalProtect-openconnect project.

## Features

- Connect through a portal or directly to a gateway
- Choose a gateway after sign-in, or let gpclient select one automatically
- Answer sudo and sign-in prompts in a collapsible console on the main screen
- Saved servers, each with its own options
- Optional system tray icon with Connect and Disconnect
- External browser sign-in, HIP reports, and an option to disable DTLS and ESP

## Install

You need `sudo` and gpclient 3.8.0 from [GlobalProtect-openconnect](https://github.com/yuezk/GlobalProtect-openconnect#installation), installed in `/usr/bin` or `/usr/local/bin`.

Download the `.deb` from the [latest release](https://github.com/gumbarros/GlobalProtectCosmic/releases/latest), then install it from the folder you saved it in:

```sh
sudo apt install ./globalprotect-cosmic_*_amd64.deb
```

The package is built for amd64 on Ubuntu 26.04, the base of Pop!_OS 26.04. Older releases are not supported.

## Use

1. Enter the portal hostname, or switch to **Gateway** for a direct connection.
2. Click **Connect** and answer the prompts in the console that opens below the button. Click its header or press F6 to hide or show it. Passwords normally show no characters as you type. Browser sign-in may open a separate window.
3. If the portal offers several gateways, choose one from the list. **Auto select** skips this step and tries them in priority order.
4. Click **Disconnect** to end the session.

Closing the app leaves the VPN running. You can also disconnect from a terminal with `sudo gpclient disconnect`.

To keep the app in the tray when you close its window, turn on **Options → Show in system tray**.

## Stored data

Servers, options and discovered gateways are saved in `~/.config/globalprotect-cosmic/profiles.json`, or under `$XDG_CONFIG_HOME` if it is set. Terminal input and output, including passwords, are not saved to disk.

## Limitations

- "Connected" means that the `gpcosmic0` network interface is up. It does not check that the VPN network is reachable.
- The timer counts from when the app first saw the connection.
- Run one copy of the app and one gpclient session at a time.
- The gateway list depends on the prompt format of gpclient 3.8. If that format changes, choose the gateway in the embedded terminal.
- The embedded terminal handles line-based prompts only. It does not support full-screen programs or pasting.

## Build from source

Install a recent stable Rust toolchain and the [libcosmic build dependencies](https://github.com/pop-os/libcosmic#building), then run the app as your normal desktop user:

```sh
cargo run --locked
```

Before opening a pull request:

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

The tests do not cover a real VPN connection, so sign-in, routing and disconnecting need testing against a VPN you are authorized to use.

To build the Debian package, install [cargo-deb](https://github.com/kornelski/cargo-deb) and run `cargo deb --locked`.

## Release

Update `version` in `Cargo.toml` and `Cargo.lock`, commit, then push a matching tag such as `v0.1.0`. GitHub Actions builds the package and publishes it to GitHub Releases.

## License

[MIT](LICENSE)
