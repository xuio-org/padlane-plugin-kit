# egui-baseview, trimmed and patched

From https://github.com/BillyDM/egui-baseview at ec70c3fe6b2f070dcacbc22924431edbe24bd1c0, MIT.
Only the OpenGL part is here. It is a copy because these changes are not upstream; each is marked `PATCH` in the source:

- Cmd is egui's `command` on the Mac.
- egui's zoom factor works, and `ViewportCommand::InnerSize` also changes the size that is drawn.
- Files can be dropped on the window.
- A pass runs only when there was input or when egui asked for one. `mark_unchanged` paints only what differs.
- A panic while drawing stops this window with a message, not the DAW.
