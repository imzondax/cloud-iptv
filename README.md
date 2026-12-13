# Cloud IPTV

IPTV player built with Flutter. Windows is the tested platform, Linux builds
are available but less tested, and Android and iOS are in development.
Downloads are on the [releases page](https://github.com/imzondax/cloud-iptv/releases/latest). Flutter,
`media_kit` (libmpv), drift (SQLite) and Riverpod. Supports M3U playlists,
Xtream Codes and XMLTV guides.

## Setup

    flutter pub get
    dart run build_runner build --delete-conflicting-outputs
    flutter run

Linux also needs `libmpv-dev` and `libsecret-1-dev`. Building on Windows needs
Developer Mode (`start ms-settings:developers`) and Visual Studio with the C++
workload and its optional C++ ATL component, which the keychain plugin uses.

## Windows packaging

`scripts\build_windows_installer.bat` builds the release and produces
`build\installer\CloudIPTV_Setup.exe`. It needs Inno Setup 6
(`winget install JRSoftware.InnoSetup`), or set `ISCC` to its compiler path.

For an MSIX package: `dart run msix:create`, which writes
`build\windows\x64\runner\Release\CloudIPTV.msix`. Without a certificate it is
signed with a self-signed test certificate, so set `certificate_path` and
`certificate_password` under `msix_config` for real deployments.

## Rust version

`rust/` is a rewrite of the app in Rust, for Windows. `rust\build_installer.bat`
builds it and produces `build\installer\CloudIPTV_Rust_Setup.exe`. It needs
Inno Setup 6 and `libmpv-2.dll`, taken from the Flutter build or copied into
`rust\target\release` by hand. Run its tests with `cargo test` in `rust/`.

## Tests

    flutter test
    flutter test integration_test/player_test.dart -d windows

The second drives the real libmpv against a local server, covering playback,
retry, failover, stalls and dropped connections. It takes about 2 minutes.

## Layout

    lib/models     entities shared by every backend (also the drift row classes)
    lib/services   M3U and XMLTV parsers, Xtream client, database, sync
    lib/providers  Riverpod state
    lib/player     libmpv tuning, retry and failover, video widget
    lib/ui         screens

## Builds

Before each build, run `python scripts/new_build.py "What changed"`. It raises
the build number and adds the note to [CHANGELOG.md](CHANGELOG.md). Commit and
push both.

## Website

The site at https://imzondax.github.io/cloud-iptv/ is served from `docs/`.

## Content

Cloud IPTV is only a player. It includes no channels or video, and you add
sources you have the right to use.

## License

Public domain under [The Unlicense](LICENSE): do anything you want with this
code. The third-party files listed under Credits keep their own licenses.

## Credits

- This product uses the TMDB API but is not endorsed or certified by TMDB.
- Inter and Space Grotesk are licensed under the SIL Open Font License; see
  `assets/fonts/`.
- Windows builds include libmpv and FFmpeg, licensed under the GNU LGPL v3.
  Sources are linked from each release.
- `integration_test/fixtures/sample.ts` is an excerpt of Big Buck Bunny,
  (c) Blender Foundation, licensed under CC BY 3.0, https://peach.blender.org.
