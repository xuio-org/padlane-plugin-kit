# baseview, trimmed and patched

From https://github.com/RustAudio/baseview at 9a0b42c09d712777b2edb4c5e0cb6baf21e988f0, MIT OR Apache-2.0.
Only the macOS part is here. It is a copy because these changes are not upstream; each is marked `PATCH` in the source:

- The frame timer follows the display, and slows down to 2 Hz while the window can't be seen.
- Input gets a frame at once instead of at the next tick.
- A panic doesn't get into a system callback, where it would end the DAW.
- A window that can't open is an error, not a panic.
- Closing frees the OpenGL view and its context.
- No message goes to a view that has no window.
