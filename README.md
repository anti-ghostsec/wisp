# Wisp

A small web browser for Linux, built on WebKitGTK 6 and GTK 4 and written in Rust. An Android version on GeckoView lives in [`android/`](android/README.md).

## Download

Every push to `main` is built and published as the [latest release](https://github.com/anti-ghostsec/wisp/releases/latest), signed with minisign and SLH-DSA. To check one:

```sh
minisign -Vm wisp-linux-x86_64.tar.gz -P RWS1Mw19uE/JOmQzjVNTTIz4ovqKsQOkMSWd9AU3s9+ZtFdMRe3qCd1P
```

## What it does

- Private by default: cookies, cache and site data stay in memory
- HTTPS only, with post-quantum key exchange (X25519 + ML-KEM-768)
- Built-in ad and tracker blocking, and tracking parameters stripped from links
- Everything it keeps on disk (passwords, bookmarks, history) is encrypted with your Wisp password
- Bookmarks and passwords sync end-to-end encrypted through xBrowserSync
- Tabs you aren't using sleep, so it stays light on memory
- Plugins, including VidGrab for saving videos and an element blocker

[docs/DETAILS.md](docs/DETAILS.md) has the full list of defaults and settings. [PLUGINS.md](PLUGINS.md) explains how to write a plugin.

## Build

```sh
sudo apt install libwebkitgtk-6.0-dev libgtk-4-dev pkg-config
cargo build --release
./target/release/wisp [URL...]
```

## License

MIT or Apache-2.0, at your option.
