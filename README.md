# Padlane plugin kit

Write VST3 plugins for macOS in Rust and control them from Padlane. Work in progress, nothing here is stable yet.

| Crate | Content |
|---|---|
| `padlane-model` | values, manifest, state |
| `padlane-link` | connection to Padlane Host |
| `padlane-plugin` | VST3 shell, parameters, bar clock, hand-over to the audio thread |
| `padlane-plugin-test` | test host |

To write a plugin, copy `templates/plugin` and read its `README.md`. `examples/gain` is the smallest one, `examples/demo` has one of everything.

`contract/` holds the rules between a plugin and Padlane Host, with test conversations that both sides replay.

Licence: MIT or Apache-2.0, as you like.
