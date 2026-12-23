# GP Connect for COSMIC

Independent Linux frontend for [yuezk’s gpclient](https://github.com/yuezk/GlobalProtect-openconnect), written in Rust with libcosmic and its Iced re-export.

![Disconnected](docs/disconnected.png) ![Connected example](docs/connected.png)

![Embedded terminal](docs/terminal.png) ![Gateway selection](docs/gateways.png)

[Options](docs/options.png) · [Wide layout](docs/wide.png)

These are headless renders of the window contents with example data.

## Run

Use a recent stable Rust toolchain, [libcosmic build prerequisites](https://github.com/pop-os/libcosmic), gpclient 3.8.0 and sudo. The app looks for gpclient in /usr/bin and /usr/local/bin. Run as your desktop user.

```sh
cargo run --locked
```

1. Enter a portal hostname or switch to Gateway for a direct connection. Leave **Choose after sign-in** selected to see the portal’s gateways. **Auto select** tries gateways in priority order. You can still enter a custom gateway in Options.
2. Click Connect and complete the prompts in the embedded terminal. Type when prompted and press Enter. The terminal forwards keystrokes to a Linux PTY using the nix crate. The command controls echo, so the sudo password normally shows no characters. Click Cancel to hang up the terminal. Browser-based authentication may still open a separate window. The VPN runs in the background after authentication.
3. When the portal offers multiple gateways, choose one from the dropdown to continue. Use Next and Previous for longer lists. The app remembers visited entries for this portal once you select a gateway. Pick **Choose after sign-in** to refresh the list. With one gateway, gpclient proceeds automatically.
4. Use Disconnect to stop the session. Closing the app leaves the tunnel running. If necessary, run `sudo gpclient disconnect` from a terminal.

Saved lists connection attempts. Forget removes the selected profile. The app writes server, mode, gateway preference, discovered gateway names and addresses, and options to `$XDG_CONFIG_HOME/globalprotect-cosmic/profiles.json` (default under ~/.config). The app does not save terminal input or output to disk. The terminal supports line-oriented prompts and basic control keys. It does not emulate a full-screen terminal or support clipboard paste.

## Window and system tray

The default window is 380 × 540 logical pixels. Its size limits are 280 × 240 and 760 × 640. The desktop compositor controls tiling and fullscreen behavior.

Enable **Options → Show in system tray** to register an icon with the COSMIC Status Area applet. The preference defaults to off and is saved in `show-tray` beside the profiles file. When the tray is available, closing the window keeps GP Connect running. Use the icon or **Show GP Connect** to reopen it. The menu shows the current state and offers Connect or Disconnect with prompts in the main window. **Quit GP Connect** leaves an established background tunnel running.

If registration fails, closing the window quits normally. If the tray disappears while the window is hidden, the app requests a new window.

## Scope and verification

- The [upstream showcase](https://github.com/yuezk/GlobalProtect-openconnect/blob/main/docs/images/gp-connect-showcase-light.png) informed the two home states. The shields are original SVGs. Saved servers and options use separate COSMIC views. Upstream licensing and proprietary GUI internals are outside this implementation.
- Local desktop entry gpgui.desktop identifies GP Connect. REA inspect-elf-dependencies evidence `ev_53e81d6855f32aa0b256083eed866493a99d6e4496096ed89ae70cf0d2f95ce6` identifies the installed gpgui-nsh ELF and its declared dependencies only. The CLI contract comes from local gpclient 3.8.0 connect and disconnect help.
- Status checks the Linux TUN interface gpcosmic0 for IFF_UP once per second. This does not verify reachability. The timer measures time observed by this window. The selector reads the [gpclient 3.8 interactive prompt](https://github.com/yuezk/GlobalProtect-openconnect/blob/main/apps/gpclient/src/connect/mod.rs). If the prompt format changes, use the embedded terminal to select a gateway. On restart the most recent profile supplies the labels. Use one instance and one gpclient session at a time because disconnect uses the shared default PID lock.
- Run `cargo test --locked` for address validation, argument construction, PTY input, cancellation, tray actions, window restoration and headless rendering at five viewport sizes. Run `cargo clippy --locked --all-targets -- -D warnings` for lint checks. Interactive authentication, routing and disconnect still need testing with an authorized VPN.
