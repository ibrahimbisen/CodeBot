# Remote desktop: pointer and input messages

This page is for developers of a screen host (`ScreenPort` in `crates/host/src/remote_screen.rs`).
The gateway (`crates/host/src/remote_screen/input.rs`) and the viewer page
(`crates/host/src/remote_screen/viewer_input.js`) speak these messages on the stream socket. All
messages are JSON text.

## How the two sides agree

1. The viewer sends `hello` with `"input": 2` and `"pointer": true`. An old viewer sends neither,
   and gets none of the messages below: its video keeps the pointer.
2. The gateway answers with `{ "type": "input", "version": 2, "platform", "pointer", "moveBy",
   "buttons", "wheelSteps", "pinch", "secureAttention" }`. It sends this message again when
   `pointer` changes. An old host sends no such message, and the viewer then sends only the old
   input.
3. The gateway drops each input that the host did not announce. A screen host never gets an input
   that its `input_abilities()` does not name.

| Field of `input` | Values | Meaning |
|---|---|---|
| `platform` | `darwin`, `win32`, `linux` | The system of the host. |
| `pointer` | `viewer`, `video` | `viewer`: the video has no pointer and the viewer draws it. |
| `moveBy` | true, false | The host takes relative moves. |
| `buttons` | names | `left`, `middle`, `right`, and `back`, `forward` when the host takes them. |
| `wheelSteps` | true, false | The host takes whole wheel steps. |
| `pinch` | `gesture`, `wheel`, null | `gesture`: the host takes `pinch`. `wheel`: the viewer sends Control and the wheel. |
| `secureAttention` | true, false | The host can show the Ctrl+Alt+Del screen. |

## What a screen host must supply

| `ScreenPort` part | For |
|---|---|
| `input_abilities()` | Which of the inputs below `input()` can play. All are off by default. |
| `pointer(display_id)` | The pointer now: visible or not, the position as a fraction of the display, a shape number that changes with each new shape, and the shape. The gateway reads it each 8 ms while a viewer draws the pointer. |
| `VideoOptions::show_pointer` | False: leave the pointer out of this video stream. Each viewer has its own value. |

A shape is `PointerShape`: a picture (`rgba`, 4 bytes for each pixel, alpha not multiplied in, at
most 256 by 256 pixels), its hot spot, and `display_width`, the width of the display in the same
pixels. It can have a `name` in place of the picture, or with it: a CSS cursor word such as
`default`, `text`, `pointer`, `ew-resize`, `ns-resize`, `nwse-resize`, `nesw-resize`, `move`,
`crosshair`, `not-allowed`, `wait`. The viewer then uses its own sharp system pointer.

## Host to viewer

- `{ "type": "pointerShape", "id", "width", "height", "hotX", "hotY", "displayWidth", "rgba" }`,
  `rgba` in base64, or `{ "type": "pointerShape", "id", "name" }`.
- `{ "type": "pointerAt", "x", "y", "state", "shape" }`. `state` is `shown`, `hidden` (a program hid
  the pointer) or `away` (the pointer is on another display).

## Viewer to host: new input

All new input uses the types `pointer` and `key`, so the viewer proxy keeps it on the input lane.

| Input | When |
|---|---|
| `{ "type": "pointer", "action": "moveBy", "deltaX", "deltaY", "modifiers" }` | The pointer is locked in the viewer. Whole numbers. The gateway adds waiting moves together. |
| `action` `down` or `up` with `"button": "back"` or `"forward"` | The fourth and fifth mouse button. |
| `action` `wheel` with `"stepX"`, `"stepY"` | A wheel with notches turned by whole steps. `deltaX` and `deltaY` in pixels are there too. Without the steps the scroll is smooth. |
| `{ "type": "pointer", "action": "pinch", "phase", "scale", "x", "y" }` | `phase` is `start`, `change` or `end`. `scale` is the size change since the message before (1.1 is 10 % larger). |
| `{ "type": "key", "action": "secureAttention" }` | The user chose Ctrl+Alt+Del in the menu. |

More than one button can be down at the same time: the viewer sends a `down` for each.

## Keys from a Mac viewer to a host that is not a Mac

With "Use Mac shortcuts" on (the default), the viewer sends each Command key as
`ControlLeft` or `ControlRight` and sets the Control bit of `modifiers`, not the Meta bit. With the
switch off, it sends a Command key as `MetaRight` (the Windows key) with the Meta bit. The Windows
key of the menu is `MetaRight` too. The viewer never sends `MetaLeft` to such a host. Option goes
as Alt. When Option makes a dead key or a character that is not ASCII, `key` is the plain character
of that key.

## Test

`scripts/remote-desktop-input-e2e.mjs` runs the real gateway with a fake screen
(`crates/host/examples/remote_input_host.rs`) and the real viewer page in headless WebKit:

```sh
cargo build -p codebot-host --example remote_input_host
node scripts/remote-desktop-input-e2e.mjs --legacy-ref codebot/main
```

`--legacy-ref` also loads the viewer page of that commit, to check that an old viewer still works
with the new host. A viewer that has `viewer_input.js` (from v0.81.8) must pass all the checks. The
report is `.codebot-build/remote-desktop-input-e2e/report.json`.
