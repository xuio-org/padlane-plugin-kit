# My Gain

A small VST3 effect for macOS, made to be changed into your own plugin: a volume knob, a button that ducks the
sound, a button that mutes it while you hold it, and a level meter.

## Start

1. Copy this folder. In `Cargo.toml`, set the path of `padlane-plugin` to where the kit is.
2. Run `cargo test`, then `./build.sh`. The plugin is in `target/bundle`.
3. Run `./build.sh --install` to copy it to `~/Library/Audio/Plug-Ins/VST3`.
4. In Live, switch on VST3 plug-ins in Settings under Plug-Ins and rescan. After every new build, quit and reopen
   Live: it keeps the old build loaded until then.

You need Rust (<https://rustup.rs>) and Apple's command line tools (`xcode-select --install`).

## Make it yours

Change the name and the id in three places: `Cargo.toml` (name), `src/lib.rs` (`Manifest::new`) and `build.sh`
(`NAME`, `ID`). Choose the id once: saved songs find the plugin by it.

`AGENTS.md` explains how a plugin is built. It is written for coding assistants and good to read for people too.

## Padlane

The plugin connects to Padlane by itself and waits until somebody approves it in Padlane Host.

## The window

The plugin has a small window with its name and the connection to Padlane. `AGENTS.md` says how to make your own.

## What does not work yet

- The signature is only good for your own Mac. To give the plugin to others, sign it with an Apple Developer ID
  and have it notarized.
