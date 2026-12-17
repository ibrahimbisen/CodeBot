# Dynamic Island, agent dock and browser Picture in Picture in the Tauri shell (ISLAND-DOCK)

Plan item S11: "dynamic island/dock windows (re-do with Tauri windows)" and browser Picture in Picture.

## Summary

- On by default, as in Electron (the `dynamicIsland`, `agentDock` and `browserDock` rows are TAURI).
  `CODEBOT_TAURI_OVERLAYS=0` turns it off (also `false`, `off`, `no`): then the shell does not take the channels and
  the renderer keeps the preview mock. The Electron app is not changed.
- Agent actions: the island's critical actions and the dock's sends call the core's methods of the renderer's own
  channels (`agent:send-message`, `agent:interrupt`, `agent:respond-to-prompt`, `agent:respond-to-approval`,
  `agent:tasks:start`, `agent:channels:command`) with the renderer's payload `{serverId, payload}` (`agents.rs`). They
  run live since RT-WIRE3 registered five of them (2026-12-10 run: the island's stop and send and the dock's send to
  an agent reach the core's agent service); `agent:channels:command` (the dock's send to a channel) still answers
  `error.app.notReady`, as Electron does before its services start.
- Browser dock (`browserDock`): the group is ported (`browser_dock.rs`): presentation, sender rules, frames (height
  steps of 8, late shrink after 500 ms), layout maths, the `shown` event. The shell attaches no overlay view: its
  browser is a pane of the main renderer (no native page), so the main renderer's inline dock shows, as Electron does
  for the tabs the Rust browser hosts.
- Input checks: every check of the overlay channels is the full `packages/contracts` check (`checks.rs`,
  `browser_dock.rs`, `contract.rs`), compared with the TypeScript checks over about 106 000 recorded cases.
- The pages are the existing SolidJS surfaces, unchanged: `src/renderer/src/helper.tsx` mounts
  `dynamic-island-window.tsx` and `agent-dock-window.tsx`; Picture in Picture mounts `browser-pip.tsx` and
  `browser-pip-controls.tsx`. The main window's own `DynamicIslandProvider`, `AgentDockHost` and settings tabs publish
  to Rust through the real preload groups (`window.codebot.dynamicIsland`, `.agentDock`, and the five Picture in
  Picture calls of `.browser`), bundled with the Tauri shim.
- Rust: `crates/tauri-shell/src/overlays/`. The controllers (`island.rs`, `dock.rs`, `pip.rs`) are plain state
  machines over a `Host` trait, so the Electron logic is tested without windows (`host::fake::FakeHost`).
  `tauri_host.rs` is the Host over Tauri windows. Every call runs on the main thread through one job queue
  (`Overlays::run`): a window event that AppKit sends while a job moves a window waits for that job.
- Server names: the presentation carries `serverNames` (`packages/team-client/src/dynamic-island-servers.ts`), only for
  the servers of shown items. Two or more servers connected: each request, working row and finished agent names its
  server. Only one connected, but more set up: only requests do. One server: no names. Two servers with one name get
  " 2", " 3". When more than one server waits, the "Needs you" heading names them (3, then "+N"), because the window is
  too low for all rows. An agent's project shows when the main window has opened that server in this run.
- An answer carries the server of its row (`serverId`) from the page to the core. The main window clears its own
  request only when the answer is for the server that is open.
- Native glue in new files: `macos.rs` (objc2), `windows_os.rs` (windows 0.61), `linux.rs` (gtk 0.19, gdkx11, x11-dl).
- Memory (PERF, `perf-ram.md`): an island or dock window is made only when it has something to show, and a window
  that has shown nothing for 120 s is closed when the page holds nothing to lose. A closed window comes back at once
  with the same state. See [Memory](#memory-windows-made-when-needed-closed-when-not).

## Files

| File | What |
| --- | --- |
| `src/overlays/mod.rs` | Switch, channel list, sender checks, job queue, setup, display watch, critical-action dedupe, test hooks |
| `src/overlays/contract.rs` | Input checks of every channel (the `packages/contracts` rules and limits), island preference file v1-v3 |
| `src/overlays/checks.rs` | Shared contract checks; full island and dock presentation checks; the recorded-verdict test harness |
| `src/overlays/agents.rs` | Island and dock agent actions -> core methods of the renderer channels; `leadingAddress` port |
| `src/overlays/browser_dock.rs` | `BrowserDockOverlay`: presentation, frames, layout, shown event, the `browserDock` checks |
| `src/overlays/fixtures/overlay-checks.json` | Verdicts of the TypeScript checks (`tools/record-overlay-checks.ts`) |
| `tools/record-overlay-checks.ts` | Records them: each node of valid samples changed one way at a time (Node 24, `tsx`) |
| `src/overlays/geometry.rs` | Placement maths: notch sizes, island bounds, dock bounds and drag, Picture in Picture bounds |
| `src/overlays/host.rs` | `Host` trait, `OpenSpec`, `Timer`; `FakeHost` for the tests |
| `src/overlays/island.rs` | `DynamicIslandWindowController` |
| `src/overlays/dock.rs` | `AgentDockWindowController` |
| `src/overlays/pip.rs` | `BrowserPictureInPicture` |
| `src/overlays/pointer.rs` | `PointerForwardingGate` (Windows) |
| `src/overlays/screens.rs` | Tauri monitors to Electron `Display` (logical work areas, ids, internal display) |
| `src/overlays/tauri_host.rs` | Window options, show, focus, shapes, zoom, events, haptics, timers |
| `src/overlays/macos.rs` | NSPanel class swap, levels, Spaces, key rules, mouse forwarding, haptics, displays, report |
| `src/overlays/windows_os.rs` | Tool window, no-activate, topmost keeper, window regions, internal displays |
| `src/overlays/linux.rs` | X11 type hints, input shape (XFixes), `_NET_ACTIVE_WINDOW`, sticky, XWayland markers |
| `capabilities/overlays.json` | Windows `island-*`, `dock-*`, `pip-*`: `core:default`, `core:window:allow-start-dragging` |
| `web/src/overlays/groups.ts` | The real preload groups for the overlays and `browserDock` (only when the shell has them on) |
| `web/src/overlays/surface.ts` | Page of an overlay window (`?surface=`), island context menu, Picture in Picture document |
| `web/src/overlays/pointer-forward.ts` | Synthetic pointer events for the Windows pointer gate |
| `web/src/overlays/reclaim.ts` | The page's answer to "may this hidden window close?" (unsent text, live microphone) |
| `web/src/overlays/*.dom.test.ts` | Tests of the three web pieces above |

Shared files (CORE3 has taken these lines over, see `integration-health.md`): `src/main.rs` (module, channel
dispatch, setup, Linux start, shutdown, `on_web_content_process_terminate`), `Cargo.toml` (target dependencies),
`web/src/main.tsx` (overlay groups in the mock, `?surface=` start), `capabilities/overlays.json`.

## Parity table (Electron behaviour -> Tauri status)

Status: **done** = ported and tested (unit test with `FakeHost`, or the screenshot run on this Mac);
**compiled** = ported, cross-checked for the target, not run there; **gap** = not the same yet (see Gaps).

### Dynamic Island window (macOS first)

| Electron behaviour | Tauri | Status |
| --- | --- | --- |
| `type: "panel"`: NSPanel, non-activating (`NSWindowStyleMaskNonactivatingPanel`, `_setPreventsActivation:`) | Tao's window (`NSKVONotifying_TaoWindow`) is switched to `CodebotOverlayPanel` (NSPanel subclass, no ivars; `object_setClass` after an instance-size check, as tauri-nspanel does). Before Tauri destroys it, the window gets its own class back: else WebKit cannot take its `contentLayoutRect` observer off and the shell aborts (NSRangeException, found by the run) | done (report: `class`, `isPanel`, `nonactivatingPanel`; run: windows closed and made again without a crash) |
| `setAlwaysOnTop(true, "status")` | `NSStatusWindowLevel` (25) | done (report `level`) |
| `setVisibleOnAllWorkspaces(true, {visibleOnFullScreen})`, `hiddenInMissionControl` | CanJoinAllSpaces + FullScreenAuxiliary + Transient | done (report `collectionBehavior`) |
| `hidePanelFromWindowSwitchers` (subrole AXFloatingWindow), `excludedFromShownWindowsMenu` | same calls | done |
| `transparent`, `backgroundColor #00000000`, `hasShadow: false`, `frame: false` | `transparent(true)`, clear background, `setHasShadow(NO)`, no decorations; page CSS `:root[data-surface]` transparent | done (snapshots: only the pill is opaque) |
| `focusable: false`; key window only while the page wants the keyboard (`setFocusable(wantsKeyboard)`) | `canBecomeKeyWindow` answers from `set_key_allowed`; `canBecomeMainWindow` NO | done |
| Click-through with forwarding (`setIgnoreMouseEvents(true, {forward: true})`) | `ignoresMouseEvents` + the pointer gate of `pointer.rs` (cursor poll 50-250 ms, 16 ms inside) that sends synthetic pointer and mouse events to the page (`pointer-forward.ts`), also while the window takes the pointer, until the panel is key. The first port sent native `mouseMoved` to the WKWebView: WebKit drops the mouse moves of a page whose window is not key (`WebPage::mouseEvent` updates only the scroll bars), so the island did not expand and the dock never took the pointer (user report 2026-12-11) | done (unit); not run on screen |
| `showInactive` on ready, `moveTop` | `orderFrontRegardless` without activation | done |
| `skipTaskbar`, `minimizable/maximizable/fullscreenable: false`, `resizable/movable: false` | same builder options; no drag region in the island CSS | done |
| `setZoomMode("isolated")`, deny new windows, trusted navigation only | per-window zoom, `on_new_window` Deny, `on_navigation(trusted_url)` | done (unit) |
| Context menu "Hide Dynamic Island" (not on editable fields) | `contextmenu` in `surface.ts` -> `shell:overlays-context-menu` -> native popup; item turns the island off (and the Linux XWayland marker) | done; text from the catalog (test) |
| Blur collapses the island (`setInteractive(false)`) | `Focused(false)` -> `on_blur` | done (unit) |
| `move` event puts the window back | `Moved` -> `on_moved` | done (unit) |

### Dynamic Island placement

| Electron behaviour | Tauri | Status |
| --- | --- | --- |
| One window per display (main display, or every display with `additionalDisplaysEnabled`) | `target_displays`, labels `island-{displayId}-{n}` | done (unit) |
| Notch size: recognised notched MacBook sizes (built-in display), `notch-width`/`notch-height` query | `notch_size_for_display` (same table) | done (unit: every known size, scale factors, external displays) |
| Fallback without a notch (external display, or a MacBook size not in the table): `display=island`, the pill at the top centre of the screen (panel windows use the `screen` top, as in Electron) | same query and bounds | done (unit; run on this Mac's external 3440x1440 display: window 614x50 at x 1413, y 0) |
| `screen` bounds for panels, `work-area` for others; compact height from the height percent; hover room | `island_window_bounds`, `island_compact_height` | done (unit) |
| Width and height percent (20-130, 75-125, step 5) | `ISLAND_WIDTH_PERCENT`, `ISLAND_HEIGHT_PERCENT` | done (unit) |
| `setInteractive(interactive, keyboard, reveal)`: expand, keyboard return to the window that had focus, collapse after 700 ms | same state machine; timer `IslandCollapse` | done (unit; run: hover grows the window to 614x380, `island-2-hover.png`) |
| `dynamic-island:geometry` sent on load and when the notch size changes | `on_loaded`, `remember_notch_size` | done (unit) |
| Display added/removed/metrics changed, `powerMonitor` resume | 1 s display watch (signature of all displays) and a wake gap of more than 5 s | done (unit for the signature) |
| Multi-display ids | CGDirectDisplayID on macOS (same as Electron); FNV hash of the monitor name elsewhere | done (macOS), compiled (others) |

### Dynamic Island IPC and preference

| Electron behaviour | Tauri | Status |
| --- | --- | --- |
| `authorizedHandler`: the sender is checked before the input (bad input from a wrong window gets the sender's rejection) | same order in every island, dock and browser dock channel (`dock_call` takes the parser) | done (run 2026-12-10: 7 channels from the main window with bad input answer "Rejected ...") |
| `get-preference` (main or island), `set-preference` (main), `publish-presentation` (main), `get-built-in-display-geometry` (main), `get-presentation`/`perform-action`/`perform-haptic`/`set-interactive`/`set-input-region` (island), `open-browser-takeover` (chat windows), `set-xwayland` (main) | same channels, same sender rules and rejection texts | done (unit, run: island `get-presentation` from main is rejected) |
| Input checks (`packages/contracts`: limits, modes, ids, rects; the full presentation with its board) | `contract.rs`, `checks.rs` | done (unit, recorded TypeScript verdicts) |
| Preference file `codebot-dynamic-island-preference-v1.json` (v1, v2 migration, v3), atomic write, defaults (on in production, off in development) | same file name and format, `prefs::write_json_atomically` | done (unit) |
| Preference and presentation pushed to every island window; presentation dedupe | same | done (unit) |
| Haptic: `NSHapticFeedbackManager` alignment, two taps 40 ms apart, 300 ms throttle | same | done (macOS) |
| Critical actions (answer prompt, respond approval, send message, stop agent): one run per key, main window first; `AgentService.respondToPrompt`, `respondToApproval`, `sendMessage`, `interrupt` | same dedupe; the core methods of `agent:respond-to-prompt`, `agent:respond-to-approval`, `agent:send-message`, `agent:interrupt` (`agents.rs`); `error.app.notReady` until the core has them; another server: "Remote server not found." | done (unit; run 2026-12-10: stop and send from the island window answered by the core's agent service, another server refused) |
| Other actions: open agent/settings/takeover in the main window, presented | `route_action` + `present_main_window` | done (unit) |

### Agent dock

| Electron behaviour | Tauri | Status |
| --- | --- | --- |
| Window: panel, `floating` level, `keepPanelThroughAppHide` (`setCanHide(NO)`), transparent, no shadow, not focusable | same (`NSFloatingWindowLevel`, `setCanHide:NO`) | done (report) |
| Size 502x640 at zoom 1.4 = 703 wide; size percent 70-140 as zoom | `dock_window_bounds`, `set_zoom` | done (unit) |
| Displays: window (follows the main window: moved, resized, full screen), primary, all (max 16), one display | `target_displays`, `follow_main_window` | done (unit) |
| Edge left/right, offsets per display (renamed displays keep their offset), drag start/move/end and `agent-dock:moved` | `fitted_dock_bounds`, `dock_drag_offset`, `drag` | done (unit) |
| `set-extent` (panel: window fitted to the content), `set-input-region` (X11 shape), `set-interactive` (keyboard, pointer through) | same | done (unit) |
| Actions: send/start-thread (deduped per key), open agent/thread/channel/settings/browser takeover in the main window, chat owner and `close-chat` when the main page reloads | same; send: `agent:channels:command` for a channel seat (recipient: the first agent addressed at the start, `leadingAddress`), `agent:send-message` for an agent or a task; start-thread: `agent:tasks:start`, then the new thread opens in the main window | done (unit; run 2026-12-10: the send to an agent answered by the core); the send to a channel waits for `agent:channels:command` (RT-WIRE3) |
| Presentation check (`isAgentDockPresentation`: seats, chats, prompts, approvals, takeovers, usage limits, results) | `checks.rs` | done (unit, recorded TypeScript verdicts) |
| Renderer crash: reopen at most 3 times a minute | `on_renderer_gone`, fed by Tauri's `on_web_content_process_terminate` (macOS) | done on macOS (logic unit-tested); gap on Windows and Linux (Tauri has no such event there) |
| Voice (`agent-dock-voice.ts`) | same renderer code; WKWebView `getUserMedia` (wry grants media capture; `NSMicrophoneUsageDescription` and the audio-input entitlement are in the shell's plist) | done (renderer); transcription is the preview mock's |
| `list-displays` | same (`AgentDockDisplayInfo`) | done (unit, run) |
| Settings tabs (`SettingsDynamicIslandTab`, `SettingsAgentDockTab`), `agent-dock-preference.ts` (localStorage), `AgentDockHost.tsx` | unchanged renderer code in the main window, through the real groups | done |

### Browser dock (`browserDock` group)

| Electron behaviour | Tauri | Status |
| --- | --- | --- |
| `publish-presentation` (main renderer), `get-presentation`, `perform-action`, `set-frame` (the overlay view); rejection texts | same channels, same rules and texts (`browser_dock.rs`) | done (unit) |
| Checks `isBrowserDockPresentation`, `isBrowserDockAction`, `isBrowserDockFrame` and their texts | same | done (unit, recorded TypeScript verdicts) |
| Presentation stored; sent to the view when it changes | same | done (unit) |
| Frames: newer `seq` only, height rounded up to 8, taller at once, shorter after 500 ms | same (`Timer::BrowserDockShrink`) | done (unit) |
| `browserDockLayout`: bottom centre of the page, anchor width (688), page zoom, glass shapes clipped | `browser_dock::layout` | done (unit) |
| Overlay `WebContentsView` over a native page, glass blur views, `browser-dock:shown` | no view: the Tauri browser is a pane of the main renderer, so the inline dock shows (`shown` stays false, as in Electron for the tabs the Rust browser hosts) | done (same result); the view and glass views are not built |
| Actions to the main renderer (`browser-dock:action`) | same | done (unit) |

### Browser Picture in Picture

| Electron behaviour | Tauri | Status |
| --- | --- | --- |
| Window: not a panel, `floating` on macOS, all Spaces without full screen (macOS), resizable, min 300x220, `#111415`, title "CodeBot Browser", shadow | same builder options | done (report, snapshot) |
| `followAppearance`: background follows the light or dark appearance | follows the system theme (`ThemeChanged`); light `#f5f5f6`, dark `#111415` | done for the system theme (see Gaps) |
| Saved bounds clamped to a work area, else beside the main window | `pip_bounds` | done (unit) |
| Page and hover controls (two web views) | one web view: page plus a 30 pt controls layer (`surface.ts`) | done (`pip-hover.png`: dock and close buttons) |
| Hover poll 150 ms toggles `browser-pip-window-hover` | same | done (unit) |
| `open`, `close`, `dock`, `hide`, `browser:picture-in-picture-event` (bounds, docked, hidden) | same | done (unit, run) |
| `browser.setPictureInPictureWindow(window)` on open, `null` on close, dock, hide and `closed` | `Host::set_picture_in_picture_target` -> `browser::set_picture_in_picture_window` | done (unit `the_browser_page_follows_the_window`) |
| Live view (`view=live`, `clipboard=1`) | same query | done (unit) |

### Windows and Linux

| Electron behaviour | Tauri | Status |
| --- | --- | --- |
| Windows: `type: "toolbar"` (WS_EX_TOOLWINDOW), WS_EX_NOACTIVATE while not focusable, `showInactive` | `windows_os.rs` | compiled |
| Windows: `WindowsTopmostKeeper` (every 2 s, back above a shown normal window, cloaked windows skipped) | `keep_topmost` (DWMWA_CLOAKED) on the `Topmost` timer | compiled |
| Windows: `PointerForwardingGate` (50/250 ms poll, 16 ms while forwarding) | `pointer.rs` + `pointer-forward.ts` synthetic events | done (unit), compiled |
| Windows: internal display (`QueryDisplayConfig` output technology) | `internal_display_names` | compiled |
| Windows/Linux `setShape` | `SetWindowRgn` / XFixes `ShapeInput` | compiled |
| Linux X11: `type: "dock"` (`splash` for the dock on Hyprland), focusable then not, `setVisibleOnAllWorkspaces` on show, `forceActivateX11Window` | `linux.rs` (GDK type hint, stick, `_NET_ACTIVE_WINDOW` source 2) | compiled (see Gaps) |
| Linux Wayland: no island and dock (`dynamicIslandUnavailable`); XWayland markers restart under X11 | `window_kind() = None`; markers and `GDK_BACKEND=x11` before GTK starts | compiled (see Gaps) |
| `aboveAppsScreenSupport` in `app:get-info` (`no-compositor` on X11 without a compositing manager outside XWayland, `restart` for a packaged Wayland app with an X display, else `unsupported`) | `overlays::above_apps_support` (`above_apps_support_from`, `linux::x11_compositor_running`: owner of `_NET_WM_CM_S<screen>`, asked once) | done (unit, every Electron case); Linux compiled |
| `setAboveAppsXWayland`: `restart` writes the marker, relaunches and quits; else `keepAboveAppsXWayland` (marker only on XWayland) | `linux::set_xwayland(.., support)`, `restart_on_xwayland` (`Life::request_relaunch` + `lifecycle::quit`) | compiled (see Gaps: the default data folder) |

## Memory: windows made when needed, closed when not

PERF measured about 53-55 MiB for each hidden island or dock window (its WebContent process). Electron makes the
island windows at start and keeps them; the first Tauri port did the same. Now:

- Island: a window is made only when the island shows something (`presentation.mode != "idle"` or
  `idleVisible`, the page's own `<Show when={visible()}>` rule). While it shows nothing, no window is made, and the
  latest presentation is kept as the baseline. A window that has shown nothing for 120 s (`RECLAIM_AFTER_MS`) is
  closed, unless it is open for input (interactive, revealed, or collapsing). A new window gets the baseline first and
  then the current presentation (`IslandCatchUp`, 150 ms, and once more after load), so a new approval or question
  still opens the island as it does in Electron (`takeNewAttention`).
- Dock: a window is made only while there is a presentation (as before). A hidden dock window is asked after 120 s
  whether it may close (`window.__codebotOverlayReclaim`, `reclaim.ts`). It closes only when it is not the chat
  owner and its page holds nothing: no text typed and not sent (also in a closed chat), no live microphone track.
  Else it is asked again after the next wait. Drafts and the open chat live in the page, so this keeps them.
- Picture in Picture: closed on hide and dock (as in Electron).
- Coming back: a closed window is made again from the kept state; the cost is one page load (a few hundred ms) the
  first time it shows again. The test switch `CODEBOT_OVERLAYS_RECLAIM_MS` (test mode only) shortens the wait.

Measured on this Mac (debug shell, mock mode, `phys_footprint` of each new WebContent process, `proc_pid_rusage`):

| Stage | WebContent processes | Footprint |
| --- | --- | --- |
| Start (main window; dock shown by the mock; island shows nothing, so no island window) | 2 | main 329.6 MiB, dock 99.4 MiB |
| Everything open: island (idle pill), dock, Picture in Picture | 4 | main 287.8, island 59.2, dock 89.5, PiP 78.6 MiB (515.1 total) |
| Island and dock hidden, PiP closed, after the wait (3 s in the run) | 1 | main 285.8 MiB; island, dock and PiP 0 |
| Shown again | 3 | main 285.8, island 57.6, dock 99.6 MiB |

Before: a hidden island and dock kept about 149 MiB here (59.2 + 89.5; PERF: 53-55 MiB each). After: 0 MiB once
the wait is over (120 s in the app).

## Tests and the run on this Mac

- Overlay tests: 97 (agents 4, browser_dock 9, checks 3, contract 10, geometry 16, island 20, dock 17, pip 6,
  pointer 3, screens 4, mod 5). Placement maths: every known notch size, scale factors 1 and 2, external displays,
  several displays, work areas, dock edges, drags and offsets, Picture in Picture clamping. Window options: levels,
  panel and focus rules per surface. Memory: `an_island_that_shows_nothing_opens_no_window_until_it_shows_something`,
  `turning_the_idle_island_on_opens_the_windows_at_once`,
  `a_window_that_shows_nothing_closes_after_the_wait_and_opens_again_when_needed`,
  `an_island_open_for_input_does_not_close`, `an_island_that_always_shows_keeps_its_windows`,
  `the_dock_opens_only_when_it_is_shown`, `a_hidden_dock_closes_after_the_wait_when_its_page_holds_nothing`,
  `a_dock_shown_again_or_holding_the_chat_does_not_close`. Agent actions: the channel and payload of each island and
  dock action, `leadingAddress` (16 cases), the local-server, not-ready and error paths with a fake service. Browser
  dock: layout at zoom 1, 1.25 and 0, the view shown and hidden over a page, frames in order with the late shrink, a
  closed view, destroy.
- Recorded checks: `tools/record-overlay-checks.ts` runs the TypeScript checks (`isBrowserDockPresentation`,
  `isBrowserDockAction`, `isBrowserDockFrame`, `isDynamicIslandPresentation`, `isDynamicIslandAction`,
  `isAgentDockPresentation`, `isAgentDockAction`) over 1 373 nodes of valid samples, each changed one way at a time
  (deleted, other types, texts at every limit in ASCII, accents and emoji, special texts, numbers at the limits,
  lists at their sizes, an extra key): 106 422 cases (42 741 valid). The Rust checks give the same verdict for every
  one. They found and fixed: the dock action took a missing `seat`, `before` or `threadId` as null, and the island
  and dock texts used Rust's `trim` (now JavaScript's).
- `cargo clippy` of the overlay module: no warning. The shared tree was often broken by other streams during this
  work, so the overlay tests and clippy also ran in a scratch crate that compiles the real `overlays` files with
  stand-ins for the rest of the shell and the real `js_text` / `display_references` of the runtime (macOS run: all
  pass but the catalog test, which needs the repository path).
- Windows (`x86_64-pc-windows-msvc`) and Linux (`x86_64-unknown-linux-gnu`) clippy of the overlay module with
  stand-ins for the rest of the shell: clean (Linux with a stand-in pkg-config, as there are no GTK libraries here).
- Web: `vitest run crates/tauri-shell/web/src`: 10 files, 50 tests pass (with the three `overlays/*.dom.test.ts`).
- Scripted run (temp profile, `CODEBOT_SHELL_TEST=1 CODEBOT_SHELL_TEST_RENDER=1 CODEBOT_TAURI_OVERLAYS=1
  CODEBOT_OVERLAYS_SHOW_IN_TEST=1 CODEBOT_OVERLAYS_RECLAIM_MS=3000 SPIKE_MODE=mock`, about 75 s, then closed): the
  main page turns the idle island on, opens Picture in Picture, hovers the island (`shell:overlays-test-eval`,
  test mode only), shows the PiP controls, closes PiP, turns the idle island off, hides the dock, waits, shows both
  again, and restores the preference. Each shown overlay page takes a WebKit snapshot of itself (`shell_test_snapshot`):
  the screen of this Mac was locked during the run, so a screen capture shows nothing (WebKit stops painting covered
  windows; in the rendering test mode the overlay pages keep painting, as the app windows do).
  Shots (removed from the repository; git history has them in `shots/island-dock/`):
  - `island-2-open.png`, `island-2-hover.png`, `island-2-reopened.png`: the island on display 2 (no notch), idle
    pill, then the window grown for hover, then the new window after the reclaim;
  - `dock-open.png`, `dock-hover.png`, `dock-reopened.png`: the dock on the right edge, fitted to its content
    (89x374 window, three agents and "+");
  - `pip-open.png`, `pip-hover.png`: Picture in Picture (no page), then with its controls;
  - `layout-open.png`, `layout-hover.png`, `layout-reopened.png`: the display at 1/4 with the menu bar and each
    window's snapshot at its frame (dotted line: the window, transparent outside the pill and the dock).
  Report of the native windows: island `CodebotOverlayPanel`, level 25 (status), collection behaviour 265
  (CanJoinAllSpaces, Transient, FullScreenAuxiliary), ignores the mouse, not key; dock the same at level 3
  (floating) with `canHide` NO; PiP a normal window at level 3.

## Gaps

- The dock's send to a channel waits for `agent:channels:command` in the core (RT-WIRE3); until then it answers
  `error.app.notReady`. Remote servers: not reachable from the shell yet ("Remote server not found.").
- Browser dock: no overlay view or glass views (no native browser page in the Tauri shell); the controller keeps
  Electron's logic for one (`BrowserDock::set_page`).
- Notch placement is unit-tested only: this Mac mini has one external display without a notch. The run shows the
  fallback.
- The context menu item "Hide Dynamic Island" is English: the shell has no locale catalog for native menus yet (the
  text comes from the catalog key, test `the_texts_are_the_catalog_texts`).
- Picture in Picture follows the system light or dark appearance, not a custom app theme palette.
- Renderer crash reopen: macOS only (Tauri has no web process event on Windows and Linux).
- Linux `restart` (XWayland): the marker is read at start only from `CODEBOT_USER_DATA` (`main.rs` passes nothing
  else to `before_start`). A packaged app without it keeps its data in Tauri's `app_data_dir`, so its relaunch comes
  back on Wayland until CORE3 passes that folder (request in `integration-health.md`, 2026-12-10 04:00).
- Picture in Picture of a remote server's browser (`view=live`): the shell has no remote route yet, so `open` always
  opens the local page.
- Windows and Linux: compiled and clippy-checked, not run. Linux under Wayland has no island or dock (as Electron);
  under X11 the window types and input shapes are untested on a real desktop.
- A reclaimed window costs one page load the next time it shows (a few hundred ms in a debug build).
- Screen captures need an unlocked screen; the run uses WebKit snapshots of each page instead (window frames come from
  the native report).

## Fix 2026-12-11: island does not expand, dock takes no input

User report: the dock cannot be moved or clicked, the island does not expand. Cause: the panels are never the key
window, and WebKit sends no mouse moves to the page of a window that is not key, so the pages never got `mouseover`
and never called `set-interactive`: the windows kept letting the pointer through. Fix: on macOS the pointer gate
(`pointer.rs`, before Windows only) forwards the cursor to every island and dock window while it is not key, in page
coordinates (window point / page zoom, also for Windows: the dock page is zoomed). Clicks and drags reach WebKit
natively once the window takes the pointer. The native `mouseMoved` monitors of `macos.rs` are removed. CSS `:hover`
does not follow synthetic events (the island and dock use JS pointer events for hover). To check on a Mac with the
app: hover the island (it grows), click the pill (it opens), hover the dock (it takes the pointer), drag it.

## Handoff (2026-12-10 05:40, ISLAND-DOCK second session)

Done (commits `389d2c528`, the runtime-context fix after it, and this doc):
- `aboveAppsSupport` of `app:get-info` (Linux): `overlays::above_apps_support` with Electron's rules
  (`above_apps_support_from`, test `the_above_apps_support_follows_the_electron_rules`), the X11 compositor probe
  (`linux::x11_compositor_running`), `set-xwayland` with Electron's `restart` (marker, relaunch, quit) and
  `keepAboveAppsXWayland` rules. GDK's backend is asked once on the main thread (`setup`); IPC threads read the cached
  answer (GTK is not thread safe).
- Sender before input on every overlay channel (Electron `authorizedHandler`).
- Picture in Picture tells the browser its window (`setPictureInPictureWindow`), inside the async runtime's context
  (the first version panicked: the browser pane starts tokio tasks and the overlay jobs run on the main thread).
- The quit: `overlays::shutdown` returns when the overlay windows are destroyed and drops the macOS pointer forwarding
  (it retained its windows) and the event monitors. Run: island, dock and Picture in Picture open at SIGTERM, the
  WebKit store removed, quit 373 to 1728 ms (QA-E2E 03:05 had 3346 ms and the store left).
- Dead-code `cfg_attr` for Windows and Linux (`screens.rs`, `tauri_host.rs`; SHELL-FEAT 01:40 item 5).

Tests (2026-12-10, in a snapshot of the shared tree, `$OBC/wt/island-dock`, because other streams' edits broke the
shared tree's build during this session):
- `cargo test -p codebot-tauri-shell --offline -- overlays app_info`: 102 passed.
- `cargo clippy -p codebot-tauri-shell --all-targets --no-deps -- -D warnings` (macOS) and the Linux cross clippy
  (stub `pkg-config`, C compiler and `ar`, see below): no finding in `overlays/` or `app_info.rs`; the findings are in
  other streams' files (`test_compat.rs`, `effects.rs`, `features/`, `update.rs`, `browser.rs`, `color_pick.rs`,
  `test_input.rs`, `web_data.rs`, `windows.rs`).
- `node node_modules/vitest/vitest.mjs run crates/tauri-shell/web/src/overlays`: 3 files, 8 tests pass.
- Debug-shell runs in test mode (`$OBC/data/island-dock/run.sh <binary> <name> [flag]`, data and `HOME` in
  `$OBC/data/island-dock/<name>/`, scripts `run.js` and `run-agents.js`, `CODEBOT_SHELL_TEST_DROP_WEB_DATA=1`):
  `run.js` checks the overlay channels from the main window and leaves the island, dock and Picture in Picture open
  for the quit; `run-agents.js` sends the island's and the dock's agent actions from their own windows
  (`shell:overlays-test-eval`). Results: see the tables above.
- Linux cross clippy: `PKG_CONFIG=<stub> PKG_CONFIG_ALLOW_CROSS=1 CC_x86_64_unknown_linux_gnu=<stub cc>
  AR_x86_64_unknown_linux_gnu=<stub ar> cargo clippy --target x86_64-unknown-linux-gnu -p codebot-tauri-shell
  --all-targets --offline --no-deps -- -D warnings` (the stubs: `pkg-config` prints `99.0` for `--modversion`, `cc`
  writes an empty output file, `ar` an empty archive).

Next steps, in order:
1. When RT-WIRE3 lists `agent:channels:command`, run `run-agents.js` again: `dock-channel` must reach the core.
2. CORE3: the default data folder for `before_start` (request 2026-12-10 04:00), then the `restart` path is complete.
3. Run the overlay tests and clippy in the shared tree once it compiles again (the snapshot runs are listed above).

Open requests: CORE3 (integration-health 2026-12-10 04:00: `tauri-ipc.md` line, `before_start` folder);
RT-WIRE3 (`agent:channels:command`). The brief said "behind `CODEBOT_TAURI_OVERLAYS=1`", but the overlays are on by
default since the manager's 2026-12-10 decision (`=0` turns them off); not changed.
