# Tacet

Microphone gate for Linux desktops with PipeWire. Shows which programs record from the microphone, blocks or mutes them per program, adds global mute, push-to-talk and push-to-mute shortcuts, and runs a noise filter in front of the microphone.

Closing the window keeps Tacet running in the tray, so blocking, shortcuts and the level lock stay active. This can be turned off in the settings; "Quit" in the tray menu ends it. Quitting unmutes every program Tacet muted; blocked programs are muted again at the next start. After a crash the next start, or `tacet --release`, does the same.

| Programs | Filter | Shortcuts |
|---|---|---|
| ![Programs](docs/programs.png) | ![Filter](docs/filter.png) | ![Shortcuts](docs/shortcuts.png) |

## Features

| | |
|---|---|
| Programs | One list with icon and name as in a task manager (desktop entries, Steam games), state and last use; programs that only hold the microphone open are marked as idle |
| Block | A blocked program is muted the moment it opens a stream and only receives silence; optional notification |
| Per-program input | Pin a program to the filtered or the raw microphone (… menu of a program) |
| Mute | Mutes every input; tray icon, middle click, shortcut or `tacet --toggle-mute` |
| Push-to-talk / push-to-mute | Global shortcuts with press and release (KDE Plasma) |
| Noise filter | DeepFilterNet or RNNoise through PipeWire's filter-chain; strength changes apply live |
| Level lock | Keeps the microphone level where it was set when programs with automatic gain control lower it |
| Notifications | First use of the microphone by a program, with a Block button |

## Requirements

- PipeWire with `pipewire-pulse`
- For the noise filter: the DeepFilterNet LADSPA plugin (`deepfilternet-ladspa` on Arch/AUR) or RNNoise (`noise-suppression-for-voice`), and PipeWire's `filter-chain.service`
- For global shortcuts: KDE Plasma (KGlobalAccel). Other desktops can bind the command line options below.

## Install

Download `tacet-linux-x86_64.tar.gz` from the [latest release](https://github.com/Benett53/Tacet/releases/latest), then:

```sh
tar xf tacet-linux-x86_64.tar.gz
./Tacet/install.sh
```

This installs into `~/.local` (`sudo ./Tacet/install.sh --system` for `/usr/local`). Running a newer `install.sh` updates in place; settings in `~/.config/tacet` are kept. Updates can also be installed from Settings > Updates; downloads are verified against a signed checksum list.

Uninstall with `~/.local/share/tacet/uninstall.sh` (add `--purge` to remove the settings). This also removes the noise filter and the shortcuts.

## Command line

```
tacet [--show programs|filter|shortcuts|settings]
tacet --background
tacet --mute | --unmute | --toggle-mute
tacet --toggle-filter
tacet --level <0-400>
tacet --quit
tacet --release   # unmute programs left muted by a crash
```

`--background` starts in the tray without opening the window (used for autostart). The control options act on the running copy.

## How it works

- Recording streams, inputs, mute and routing go through the PulseAudio protocol served by `pipewire-pulse`, which also lists native PipeWire streams.
- Blocking mutes the program's recording stream. The program keeps running and sees a working microphone that is silent.
- The noise filter is written to `~/.config/pipewire/filter-chain.conf.d/tacet-noise.conf` and becomes the input "Microphone (noise filter)". Its capture side is passive, so the plugin only runs while something records from it.
- Shortcuts are registered with KGlobalAccel and appear in System Settings > Keyboard > Shortcuts > Tacet.

## Build

```sh
cargo build --release
tools/isolated-audio.sh cargo test --test release -- --ignored   # private sound server
```

Needs Rust 1.88 or newer and the libpulse development files.

## License

MIT

Parts of this project were created with AI assistance.
