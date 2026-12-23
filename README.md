# Padlane plugin kit

Write VST3 plugins for macOS in Rust and control them from Padlane. Work in progress, nothing here is stable yet.

| Crate | Content |
|---|---|
| `padlane-model` | values, manifest, state |
| `padlane-link` | connection to Padlane Host |
| `padlane-plugin` | VST3 shell, parameters, bar clock, hand-over to the audio thread |
| `padlane-plugin-ui` | the window of a plugin, with `egui` |
| `padlane-plugin-test` | test host |

To write a plugin, copy `templates/plugin` and read its `README.md`. `examples/gain` is the smallest one, `examples/demo` has one of everything.

## Code from others

The kit is MIT OR Apache-2.0. `vendor` has changed copies of two libraries for the window: `baseview` (MIT OR Apache-2.0) and `egui-baseview` (MIT). Their licences are in their folders, and `PATCHES.md` there says where they come from and what is different.

## Test a plugin without a DAW

`padlane-plugin-test` loads any VST3 plugin for macOS, plays through it and checks the result. Only `run --real-host` talks to a running Padlane Host.

    cargo run --release -p padlane-plugin-test -- stage "path/to/My Gain.vst3"

| Command | What it does |
|---|---|
| `info <plugin>` | lists plugins, parameters, latency and tail |
| `render <plugin> --out out.wav` | plays a sound (`--in`) and a script (`--script`) through it, faster than real time |
| `null a.wav b.wav` | are two sounds the same? Says where they differ first, and by how much |
| `onsets a.wav` | finds where clicks and drum hits begin |
| `compare <plugin>` | renders the same with blocks of 64, 128 and 512 samples: every hit must stay in its place |
| `endurance <plugin>` | 8 instances in real time for a minute: CPU, memory, late blocks |
| `stage <plugin>` | what a plugin must survive: 50 loads, every block size, four sample rates, NaN, random parameters, saving, Padlane Host coming and going, requests that wait for a beat |
| `picture <plugin> out.png` | what the window of the plugin looks like, light or dark (`--dark`), without showing it |
| `run <plugin>` | keeps it running until Ctrl-C, to control it through the link: set `PADLANE_PLUGINS_SOCK`, or `--real-host` for the Padlane Host on this Mac |

`plugin-test --help` lists the options. `--json` gives an answer for machines. The exit code is 0 if everything passed, 1 if something failed, 2 if it couldn't be tested. `stage` also gives notes: things that may be intended. With `--strict` they are failures.

A script says what happens at which beat. `at` counts from the start of the script and runs on while the transport is stopped:

    {"bpm": 120, "beats": 16, "steps": [
      {"at": 0,   "do": "param", "name": "Gain", "value": 0.5},
      {"at": 2,   "do": "trigger", "name": "Duck"},
      {"at": 3.5, "do": "hold", "name": "Mute", "for": 0.75},
      {"at": 4,   "do": "tempo", "bpm": 140},
      {"at": 5,   "do": "loop", "from": 4, "to": 8},
      {"at": 10,  "do": "loop", "off": true},
      {"at": 11,  "do": "seek", "to": 2},
      {"at": 12,  "do": "stop"},
      {"at": 13,  "do": "play"}
    ]}

The full format is at the top of `crates/padlane-plugin-test/src/script.rs`. In a plugin's own tests, use the library: `Host::inside(GetPluginFactory)` plays the plugin without a bundle, as the test in `templates/plugin` shows.

### Steinberg's validator

Steinberg's VST3 SDK (<https://github.com/steinbergmedia/vst3sdk>) has a test program of its own, `validator`. The kit doesn't contain it. To use it, get the SDK with its submodules, configure it with `cmake -DCMAKE_BUILD_TYPE=Release -DSMTG_ENABLE_VSTGUI_SUPPORT=OFF -DSMTG_ENABLE_VST3_PLUGIN_EXAMPLES=OFF`, build only the target `validator`, and run `validator "path/to/My Gain.vst3"`, with `-e` for many more tests. The plugin needn't be installed. The examples and the template pass all tests of SDK 3.8.1.

Some of its remarks are about choices of the kit. Plugins are stereo and calculate with 32 bits, so it lists every other format as not supported. There is no bypass parameter: the switch of the DAW does that. Silent output is not marked as silent, which VST3 allows. Instruments get notes, but no controllers, so there is no MIDI mapping.

`contract/` holds the rules between a plugin and Padlane Host, with test conversations that both sides replay.

Licence: MIT or Apache-2.0, as you like.
