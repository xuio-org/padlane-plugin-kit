//! The demo plugin of the contract (section 10) as a VST3. The plugin itself is in `demo.rs`.
mod demo;
padlane_plugin::export_vst3!(demo::Demo);
