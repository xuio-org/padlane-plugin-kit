# Plugin link: contract (proto 0)

The rules between a plugin and Padlane Host. Both sides are tested against this file, the two schemas and the transcripts next to it.
If code and contract disagree, the contract wins. If the contract is wrong, change it here first, then both sides.

| File | Content |
|---|---|
| `manifest.schema.json` | JSON Schema of a manifest |
| `messages.schema.json` | JSON Schema of every line on the socket |
| `demo.manifest.json` | manifest of the demo plugin that all transcripts use |
| `transcripts/*.jsonl` | conversations that both sides replay (section 9) |
| `check.py` | checks all of the above without any library: `python3 -I check.py` |

"Must" is tested. "SDK" is the plugin side of the link, "Host" is Padlane Host.

## 1. Transport

- Unix stream socket `~/Library/Application Support/Padlane/plugins.sock`. The Host is the server. Folder 0700, socket 0600. Both sides check that the other runs as the same user. `PADLANE_PLUGINS_SOCK` overrides the path (tests only).
- One JSON object per line, UTF-8, ended by `\n`. At most 1 MB per line from the Host, 4 MB from the plugin (a whole state with several waves is one line). A state over 4 MB: the answer is the error `too_large`. A longer line is dropped and reported, reading goes on at the next newline.
- One connection per process and plugin binary. It carries all instances of that plugin. Every message has `instance`.
- The SDK connects when the first instance is **activated** by its host, never while plugins are scanned. It retries after 100 ms, doubling to 2 s. While the socket file is missing, a retry is one `stat`.
- Unknown fields are ignored. An unknown `ev` is ignored and noted. An unknown `op` gets the error `unknown_op`.
- Messages are handled in the order they arrive. Only `manifest`, `hold`, `stream`, `unstream` and `set_label` don't wait for a command that still runs, so a release is never late.
- Numbers are JSON numbers, integers stay below 2^53 (`atNs` may pass it after 104 days without a restart; the few ns of rounding don't matter). NaN and infinity are never sent.

## 2. Names, types, values

**Names** of values, triggers, holds, commands, events, streams, arguments and fields: `[a-z][A-Za-z0-9]{0,47}`.
Values, triggers and holds share one namespace. Reserved there: `connected`, `version`, `track`, `label`, `offline`, `why`, `rev`.

| Type | Keys | JSON value | Default if none is given |
|---|---|---|---|
| `bool` | | `true` / `false` | `false` |
| `int` | `min`, `max`, `step`, `unit` | whole number | `min`, or 0 without `min` |
| `number` | `min`, `max`, `step`, `unit`, `curve` (`linear` or `log`; `log` needs `min` > 0) | number | `min`, or 0 without `min` |
| `text` | `maxLen` (1 to 1024 characters) | string | `""` |
| `choice` | `options` (1 to 128 different strings) | one of the options | the first option |
| `color` | | `"#RRGGBB"` | `"#000000"` |
| `list` | `of` (a type), `maxLen` (1 to 4096) | array | `[]` |
| `object` | `fields` (name → type) | object with every field | the defaults of its fields |
| `wave` | `columns` (1 to 4096), `channels` (1 or 2) | see below | `null` |

- Nested at most 3 deep, counted from the value. `wave` only at the top and only under `values`.
- `int` and `number` under `values` must have `min` and `max`. Elsewhere they are optional.
- `null` is only valid for a `wave` that has nothing to show.
- One value is at most 64 KB of JSON.

**Wave:** `{"beats": 4, "columns": 1024, "data": "<base64>"}`. For each column and channel two signed bytes, lowest then highest level (-127 to 127 = -1.0 to 1.0). Order: column 0 channel 0, column 0 channel 1, column 1 channel 0, … `columns` may be smaller than the manifest says. Always read-only. Sent whole.

**Keys of a value:** the type keys, plus `default`, `label`, `doc`, `automate` (it is a parameter in Live; only `bool`, `int`, `number`, `choice`), `readOnly` (only the plugin changes it; not together with `automate`), `save` (default `true`; `false` = not stored in the set).

**Triggers** (`label`, `doc`, `automate`) act once per press. **Holds** (`label`, `doc`, `automate`) are on as long as somebody holds them. A hold also appears in the state as a read-only `bool` under its name.

## 3. Manifest

See `demo.manifest.json`. `manifest` is 1. `kind` is a reverse-domain id (`[a-z0-9]+(\.[a-z0-9-]+)+`, at most 100 characters) that never changes. `class` is `effect` or `instrument`.

- Limits: 256 KB, 512 values + triggers + holds, 128 commands, 64 events, 16 streams.
- **`sha`** in `hello` is the SHA-256 (hex) of the manifest exactly as the plugin sends it (the bytes of the JSON object). For the Host it is only a key: "do I know this one?". The Host never recalculates it, so the two sides don't have to write numbers and key order the same way.
- A manifest that breaks a rule: `welcome` with `refused` and every problem in `why`.
- **Compatible change** = something was added, a range became wider, a list or text became longer, an option was added, or only texts changed. Everything else is **breaking**.
- **A value with `automate` is stricter:** Live stores its automation as 0 to 1. So any change of `min`, `max`, `step`, `curve` or of the options (their number or order too) changes how existing songs sound and is **breaking**. Leave the old value as it is and add a new one.

**Commands:** `class` (`read`, `play`, `edit`, `file`), `args` and `reply` (name → type), `doc`. An argument is optional unless it has `"required": true`. The meaning of the classes: `read` changes nothing; `play` is for performing; `edit` changes what is saved; `file` touches files.

**Events:** `fields` (name → type). **Streams:** a type, or `{"type": "anchor", "unit": "beats" | "seconds" | "ratio", "fields": {…}}`, or `{"type": "bins", "len": 256, "min": -90, "max": 0, "unit": "dB"}` (`len` 1 to 1024; `min` and `max` are required, `min` < `max`; `unit` as for a number), plus `hz` (the fastest useful rate, 1 to 60, default 30). `bins` exists only as a stream. The SDK sends `number`, `anchor` and `bins` streams and refuses a manifest with another stream type; the Host accepts any type.

## 4. Hello and welcome

```
plugin → hello      proto, kind, name, version, sha, instance, duplicate, caps, label, track, sampleRate, maxBlock, offline
host   → manifest   only if (kind, sha) is new to the Host        plugin → ok with manifest
host   → welcome    status active | waiting | refused, why        no answer
```

- `hello` comes once per instance on every new connection, before anything else about that instance.
- `instance` is a lower-case UUID saved in the plugin's state. If a second instance with the same id appears in the same process (Live duplicated the device), it takes a new one and says `"duplicate": true` once.
- If the same id says hello on another connection, the newest wins. The older one gets `welcome` with `refused`.
- An instance keeps the id it said hello with, also when a preset or an undo step is loaded into it.
- `label` is the name the user gave this instance, or `null`. `track` is `{name, index, colour}` as far as the host application tells it, or `null`.
- `welcome` may come again at any time with another status (the person approved the plugin). Until `active`, the Host sends nothing but `manifest` and `welcome`, and the plugin sends nothing but `hello`, `ok`/`error`, `info`, `track`, `bye`.
- A `proto` the Host doesn't know: `refused`, and `why` says which side has to be updated.
- `caps` name optional parts: `state-1`, `commands-1`, `events-1`, `streams-1`, `logs-1`, `beat-1` (section 5, "On a beat"). The first five are present in every SDK.
- `bye` when an instance is removed. A lost connection is the same for the Host as `bye` for all its instances, except that the reason is "connection lost".
- `info` reports changes of `label`, `sampleRate`, `maxBlock`, `offline`. `track` reports a changed track.

## 5. Requests

Every request has `id` (positive, unique per connection) and gets **exactly one** answer, `ok` or `error`, unless the connection breaks. `welcome` is no request. The Host waits 5 s; then its caller gets `timeout` and a late answer is ignored.

| `op` | Fields | `ok` carries |
|---|---|---|
| `manifest` | | `manifest` |
| `subscribe` | `maxHz` (1 to 60, default 30) | `rev`, `values`, `text`: the whole state |
| `unsubscribe` | | |
| `get_state` | | `rev`, `values`, `text` |
| `set` | `values`, `gesture` (optional: `begin`, `change`, `end`), `beat` (optional) | `rev`, `values` (what was really taken), `text` |
| `trigger` | `name`, `beat` (optional) | `rev` |
| `hold` | `name`, `on`, `by`, `beat` (optional) | `rev` |
| `call` | `command`, `args` | `rev`, `data` |
| `stream` | `name`, `hz` | `hz` (the real rate) |
| `unstream` | `name` | |
| `set_label` | `label` (text up to 64, or `null`) | |

Error: `{"ev":"error","id":n,"instance":…,"code":…,"msg":…}`. `msg` is a sentence for people.
Codes: `bad_json`, `unknown_op`, `unknown_instance`, `unknown_name`, `bad_args`, `range`, `read_only`, `offline`, `busy`, `too_large`, `denied`, `panic`, and the plugin's own as `x_<name>`. Added by the Host for its callers: `disconnected`, `timeout`, `not_active`.

The Host checks names, types and ranges against the manifest before it sends. The SDK checks again.

**On a beat.** `beat` is a position of the song in beats (quarter notes, as the host application counts them). The request is sent ahead and acts on the first sample at or after that position. The Host sends `beat` only to a plugin with the cap `beat-1`.
- The answer comes when the request is accepted, not when it acts. `values` in the answer to `set` are what will be taken; `rev` says nothing about when. The state, `rev` and the delta follow when it acts, so the Host shows the value only then.
- **At once** (with the next block, in the order sent) if the position has passed, if the song stands still or stops, or if somebody moves the position past it or back by more than a beat. A jump back would otherwise keep a release waiting for minutes.
- **In a loop**, a `beat` at or past the loop's end is the place counted on from the loop's start, the next time the song gets there: with a loop from 0 to 4, 4.25 is 0.25 after the jump. A tempo change moves what waits along with the song.
- **Dropped:** everything that waits when the connection breaks, when offline rendering starts, or with a `welcome` of another status than `active`. A release without `beat` drops what still waits for the same `name` and `by`. There is no other way to take something back, so the Host sends only shortly ahead.
- `set` with `beat` takes only `bool`, `int`, `number` and `choice`, and no `gesture`; anything else is `bad_args`, and nothing of it is taken. A parameter reaches Live as an output change on its sample.
- At most 64 wait per instance (each value of a `set` counts); then the answer is `busy`. If that happens to a release, the Host sends it again without `beat`.

## 6. State

- `rev` counts up whenever a value changes. It is per instance and has no meaning after a new `hello`.
- **Delta:** `{"ev":"delta","base":b,"rev":r,"set":{…},"text":{…}}`, only while subscribed, at most `maxHz` per second. It carries the newest value of everything that changed since `base`. `base` is the `rev` of the last delta or of the last whole state. If `base` isn't what the Host has, the Host sends `get_state` and drops deltas until the answer.
- **`text`** holds the display text of every `int` and `number` value in `values` or `set` ("50 %"). The plugin makes it; the Host never formats units. Not sent for other types.
- **`set`** applies all its values together or none: one wrong value and nothing changes. The audio thread may see the new values one after the other within a block.
  - Outside `min`/`max`: moved to the nearest allowed value, and to the nearest `step`. That is no error.
  - Wrong type: `bad_args`. Unknown option, text or list too long, broken colour: `range`. `readOnly`, wave, trigger or hold: `read_only`. Unknown: `unknown_name`.
- The answer to `set` shows what was taken. The same change also comes in the next delta. The Host may show the answer at once, but keeps its own `rev` until the delta.
- **Edits:** the state contains the effect of a request as soon as the Host's `rev` is at least the `rev` in the answer.
- **`gesture`** groups a movement, so that Live records it as one. Without it, a `set` is a complete gesture. A `change` or `end` without `begin` opens one. An open gesture ends by itself after 10 s without a message, when the connection breaks, or when offline rendering starts.

## 7. Triggers, holds, commands, events, streams

**Hold.** `by` says who holds: a text up to 64 characters that is unique per finger (`"tablet-3:touch-7"`). The hold is on while at least one `by` or a parameter in Live holds it. Pressing twice with the same `by`, or releasing an unknown `by`, is `ok` and changes nothing.
- The **Host** releases when the finger lifts, the touch is cancelled, the tablet disconnects, the page changes, or another instance is picked.
- A release is always sent, also when the Host refuses other requests with `busy`.
- The **SDK** releases everything that came through the connection when it breaks, when offline rendering starts, and for an instance that gets a `welcome` with another status than `active`. Presses the audio thread hasn't seen yet are dropped at the start of offline rendering. These holds don't come back by themselves.

**Call.** A longer job answers at once and sends an event when it is done. If the command panics, the answer is `panic`, and the plugin goes on.

**Event:** `{"ev":"event","name":…,"data":{…}}`. At most 50 per second and instance; more are dropped, and `log` says how many. Not repeated after a reconnect.

**Stream:** `{"ev":"stream","name":…,"v":…}`. Only between `stream` and `unstream`, at most `hz` per second, only the newest value counts. The first one comes right after the answer. `stream` on a running stream changes the rate. Streams end with the connection.

**Anchor:** `v` = `{"pos":0.5,"perSec":2,"atNs":…,"running":true,"length":4,"fields":{…},"next":{…}}`.
- At `atNs` the position was `pos`, and it moves by `perSec` per second while `running`. With `length`, the position counts modulo `length`.
- `atNs` is mach absolute time in nanoseconds (`CLOCK_UPTIME_RAW`), the same clock on both sides. It is the time at which the sound **leaves the plugin**, not when the message was made.
- `fields` are declared in the manifest and hold until the next anchor.
- `next` = `{"atNs":…,"pos":…,"fields":{…}}` is a change that is already certain. From its `atNs` on it replaces `pos`, `atNs` and `fields`; `perSec`, `running` and `length` stay.
- A new anchor is sent when it would differ from what the last one predicts by more than 2 ms, when `running`, `fields` or `next` change, and at least every 2 s.

**Bins:** `v` is the base64 (with padding) of exactly `len` bytes, one per bin: 0 = `min`, 255 = `max`, evenly in between. A spectrum has its lowest band first, an oscilloscope (`min` -1, `max` 1) its oldest point. Another length or broken base64: the SDK doesn't send it and logs it once, the Host drops it and notes it once. Any other change than a higher `hz`, a `unit` or a `doc` is breaking.

**Log:** `{"ev":"log","level":"info"|"warn"|"error","msg":…,"code":…}`, at most 20 per second.

**Too much to send.** From 1 MB waiting on, streams go first, then events; deltas are merged; answers are never dropped. If 8 MB are waiting, the SDK closes the connection and starts again.

## 8. Offline rendering

While Live exports or freezes, the SDK reports `info` with `offline: true`. Then `set`, `trigger`, `hold` with `on: true` and commands of the classes `play`, `edit` and `file` get the error `offline`, and streams pause. Reading, `hold` with `on: false` and automation in the Live set go on working. With `offline: false` streams continue.

## 9. Transcripts

One JSON object per line.

| Line | Meaning |
|---|---|
| `{"dir":"#","note":…}` | first line: what the case shows, and `sides`: who replays it (`["plugin","host"]`) |
| `{"dir":">","msg":{…}}` | Host → plugin |
| `{"dir":"<","msg":{…}}` | plugin → Host |
| `{"dir":"!","side":…,"do":…}` | something the test does; a side that isn't named skips the line |

- `any_order: [ … ]` instead of `msg`: these messages in any order.
- `"auto": true` on a `>` line: the Host sends this by itself. Without it, the test asks the Host to send it.
- Replaying the plugin, the test sends the `>` lines and compares the `<` lines. Replaying the Host, it is the other way round.
- Compared is only what the line contains; more fields are allowed. Objects under `values`, `set`, `text`, `data` and `fields` too.
- `"skip": ["delta"]` on a `<` line: messages with these `ev` may come before it.
- Between two lines nothing else may come, except `log`. The plugin side subscribes only when the transcript does.

**Placeholders:** `"$uuid1"` (bound at first use), `"$rev"` (any `rev`, at least as large as the last), `"$last"` (the `rev` of the last delta or whole state), `"$num"`, `"$str"`, `"$any"`, `"$sha"`, `"$manifest"` (the demo manifest), `"$now"` (mach time in ns, ± 50 ms). Request ids are bound to the ids the Host really uses.

**Steps** (`do`):

| Step | Side | Does |
|---|---|---|
| `spawn` `as`, `track`, `label` | plugin | creates and activates a demo instance |
| `remove` `as` | plugin | removes it |
| `duplicate` `of`, `as` | plugin | loads the state of one instance into a second one |
| `param` `as`, `name`, `v` | plugin | Live moves the parameter (real value; triggers and holds 1 or 0) |
| `offline` `as`, `on` | plugin | offline rendering starts or ends |
| `transport` `as`, `playing`, `bpm`, `beats` | plugin | what the demo's host reports from now on |
| `expect` `as`, `name`, `v` | plugin | the audio thread sees this value within 100 ms |
| `disconnect` | both | the connection breaks; the plugin's side comes back by itself |
| `sleep` `ms`, `quiet` `ms` | both | wait; with `quiet` no line may come |
| `approve` `kind`, `ok` | host | the person approves or refuses |
| `approved` `kind` | host | was approved earlier |
| `show` `plugins` | host | the `plugins` part of the show file |
| `watch` `source`, `unwatch` `source` | host | a page starts or stops reading a source |
| `press` / `lift` `plugin`, `name`, `by` | host | a finger on a control with `trigger` or `hold` |
| `tablet_gone` `by` | host | the tablet of this finger disconnects |
| `pick` `plugin`, `label` | host | another instance is chosen |
| `source` `source`, `path`, `v` | host | the source shows this value within 1 s |
| `call` `id`, `command`, `args` / `set` `id`, `values` | host | somebody in Padlane asks for this; the test only looks at the result |
| `result` `id`, `ok` or `code` | host | the caller of request `id` got this |

## 10. The demo plugin

A stereo effect that passes audio through. Kind `org.example.demo`. The SDK's test suite contains it. Behaviour behind its manifest:

- `depth`, `rate`, `slot`, `swing`, `name`: plain values. `engage`: a `bool` that isn't saved.
- trigger `roll`: adds 1 to `rolls` (read-only) and sends the event `rolled {index: rolls}`.
- hold `fill`: nothing but its own state.
- command `paint {steps, slice}` (`edit`): writes `slice` to every index in `steps` of the list `pattern` (16 entries, -1 = empty). Answers `{changed: n}` = the number of steps that got a different slice. An empty `steps`: error `x_empty`.
- command `freeze {on}` (`play`): sets `frozen` (read-only).
- command `peek` (`read`): answers `{rolls}`.
- command `boom` (`read`): panics.
- command `capture` (`play`): fills the wave `loop` with 8 columns, beats 4.
- stream `level`: the peak of the last block. Stream `playhead`: an anchor in beats over a loop of 4 beats, fields `slot` and `pass`; `next` is present in the last beat of the loop.
- streams `spectrum` (256 bands, -90 to 0 dB) and `scope` (256 points, -1 to 1): what passes through. In silence every byte of `spectrum` is 0 and every byte of `scope` is 128.
