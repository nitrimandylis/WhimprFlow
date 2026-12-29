# Changes in this fork

Everything below is additive to upstream [`Blueturboguy07/WhimprFlow`](https://github.com/Blueturboguy07/WhimprFlow).
macOS (Apple Silicon) only — the Windows layer in `src-tauri/src/win.rs` has **not**
been updated and will need the same functions added before it compiles again.

---

## The Flow Bar (overlay pill)

**Placed against the screen's work area, not its full bounds.**
`position_overlay` used `monitor.size()` minus a fixed 40pt inset, which put the
pill underneath the Dock on any Mac with a bottom Dock. It now uses
`Monitor::work_area()`, which already excludes the Dock and menu bar.

**Correct geometry on mixed-DPI setups.** Tauri reports macOS displays in mixed
units — positions in logical points, sizes in physical pixels — and
`cursor_position()` arrives as logical × the *primary* display's scale. All of
that is now normalised to logical points in
`whimpr_core::settings::work_area_points`, with unit tests built from a real
three-display arrangement (2× built-in, plus 1× displays at x=1728 and x=4288).

**The overlay's size is a constant, not a measurement.** `outer_size()` returns
physical pixels for the display the window currently occupies. Dividing it by the
scale of the display being moved *to* halved it across a 1× → 2× boundary, and
parked the pill ~50pt under the Dock. Regression-tested.

**Follows the active display.** The pill moves to the bottom-centre of whichever
screen the pointer is on, and re-places itself when that screen's work area
changes — which is what happens when macOS moves the Dock to the display you're
using. It does not move while the pointer wanders within one screen.

**The buttons work.** `CancelButton` and `StopButton` were `<div>`s with no click
handlers. ✕ cancels, ■ stops and inserts, and both drive the same state machine
the hotkey does — Stop distinguishes a held dictation (needs a key release) from
a hands-free one (needs a tap).

**Hover reveals the controls.** The resting nub expands to show `Dictate fn` and
a row of quick-control chips: microphone picker, language picker, cleanup engine
picker, and a gear that opens Settings. The key hint reflects your actual
configured key.

**Show/hide, offset, and manual placement** are exposed in Settings → Flow Bar.

## Updates

**The app updates itself.** It looks for a new GitHub release on launch (can be
turned off), downloads it, and asks before restarting. "Check for Updates…" is in
the menu bar menu and in Settings. Downloads are checked against a signing key.

**Permissions survive updates.** Releases used to have no fixed signature, so
macOS treated each one as a new app and dropped Accessibility and Microphone.
They are now signed with one self-made certificate. It is not an Apple one, so
the first install still needs "Open Anyway".

## Dictation

**Cohere Transcribe 2.0** as a second on-device speech model (macOS only), in the
same model list as Whisper. It runs in llama.cpp's `llama-server`, which the app
starts on a private localhost port and stops when it quits. The server rejects
audio over 35 s, so longer dictations are cut at the quietest moment between 15
and 30 s. See `crates/whimpr-cleanup/src/cohere.rs`.

**Changing the model in Settings takes effect at once.** It used to be ignored
until the next launch.

**Multi-language.** `whimpr-asr` hardcoded `set_language(Some("en"))`. The
language is now a setting — 14 languages plus auto-detect — passed through to
whisper.cpp. Requires a multilingual model; `ggml-large-v3-turbo` is one.

**Configurable push-to-talk key.** Was hardcoded to keycode 63 (Fn). Now Fn/Globe,
Right ⌘, Right ⌥ or Right ⌃. Restricted to modifiers because the event tap only
subscribes to `flagsChanged`; binding a normal key would mean intercepting
typing. The binding lives in atomics so the tap never takes a lock.

**Microphone selection**, falling back to the system default if the chosen device
disappears.

**Audio cues.** `Action::PlayPing` was matched into a `_ => {}` catch-all, so the
"play a sound when recording starts" setting did nothing. There are now three
cues — start, inserted, cancelled.

**The start sound and the waveform wait for real audio.** They used to appear on
key press, but a microphone takes time to start: about 0.15 s built in, 1.2 to
1.7 s on AirPods, and anything said before that is lost. The pill now says
"Starting mic…" until audio arrives. "Keep the microphone ready" (Settings, off by
default) leaves the mic open for a minute after a dictation, which makes the next
one start in about 10 ms. Measure with `cargo run --release -p whimpr-audio
--example latency`.

**A dictation is no longer lost** when the speech model is still loading after
launch (it waits), when the chosen model fails to load (it uses another installed
one), or when the pipeline crashes (Fn works again without a relaunch).

**Fn recovers when Accessibility is removed and granted again.** The key listener
is rebuilt, no relaunch needed.

**Paste releases Command.** Only the V key events were posted, which could leave
macOS thinking Command was still held. Ported from upstream 976a517.

**The dictionary works without cleanup.** Mishears you typed in are replaced as
whole words. Learned words still need cleanup, since they can be real words.

**Noise tags are never pasted**, such as `*pop*` or `[BLANK_AUDIO]`.

## Cleanup

**Settings says so when on-device cleanup has no model.** It used to type the raw
text without a word.


**Style.** Free-text preferences appended to the cleanup prompts.
This is *not* an automatically learned voice profile; it asks rather than infers.
Note that Light cleanup tells the model to leave text as spoken when unsure,
which overrides most style requests — Medium is where it takes effect.

## Hub

- **Copy button** on history rows, and the transcript text is selectable.
  Insertion restores the previous clipboard afterwards, so a dictation was
  otherwise unrecoverable if it landed nowhere.
- **The permission gate is no longer a hard block.** Settings, Dictionary and
  history need no permissions, but the "Enter" button was disabled until they
  were granted, making the whole app unreachable. There is now a Skip.
- **Accurate microphone guidance** plus a Quit & Reopen button: macOS resolves an
  app's microphone authorisation once at launch, so a grant made while running
  never turns the indicator green. The old copy claimed no relaunch was needed.
- Fixed a status poller that tore down and rebuilt its interval on every update.

## System

- **Launch at login**, via a LaunchAgent that runs `open -a`. Launching the
  executable directly makes macOS attribute permissions to the launching process
  rather than to WhimprFlow, and every grant then reads as denied.
- **Show/hide in the Dock** (accessory vs regular activation policy).

## Packaging

- **The LLM worker ships inside the bundle** as a Tauri sidecar. The installed app
  previously fell back to a hardcoded `~/WhimprFlow/target/release/...` path, so
  deleting the build folder silently disabled local cleanup with no error.
- `pnpm-workspace.yaml` gained `allowBuilds`, since pnpm v11 removed
  `onlyBuiltDependencies` and the install fails outright without it.
- Build scripts produce a `.dmg`, and a separate script builds a distributable
  package including the models.
- **Fixed "WhimprFlow is damaged and can't be opened" on install.** The release
  DMG was never code-signed at all, not even ad-hoc. On Apple Silicon, macOS
  requires every executable to carry at least a signature to run once it's been
  through the quarantine flow that browsers apply to downloads; with none present,
  Gatekeeper refuses outright and never offers the usual "Open Anyway" escape
  hatch under Privacy & Security, so it just reports the app as damaged.
  `src-tauri/tauri.conf.json` now sets `bundle.macOS.signingIdentity` to `"-"`,
  which makes `cargo tauri build` ad-hoc sign the `.app` during packaging. This
  doesn't replace a real Developer ID and notarization (still not free), but it
  restores the normal unsigned-app flow: macOS shows the standard "cannot verify
  the developer" prompt, and Open Anyway in System Settings → Privacy & Security
  works as expected.

## Tests

`cargo test --workspace` covers settings, cleanup gates and levels, the state
machine, diagnostics, permissions, dictionary, stats, audio, and display
geometry — 83 tests across the workspace. The build script runs them and refuses
to package if any fail.
