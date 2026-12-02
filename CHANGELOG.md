# Changelog

## [3.3.0]

### Added
- **Clickable links.** With Settings → Editor → "Clickable links" turned on, every `http://` and `https://` link
  in the editor is underlined in the theme's link color, and Ctrl+Click (Cmd+Click on macOS) opens it in the
  system's default app for it. It is off by default. A plain click, or a Ctrl+Click that isn't on a link, still
  places the caret. A link that isn't a valid web address, a link whose text also names a file or folder on this
  computer, and a link the system can't open are reported in Help → Problems instead of being opened. While
  Go to Line, Help → Problems, About, a prompt such as Unsaved Changes, or a name field in the workspace sidebar is
  open, links aren't underlined, and a Ctrl+Click on one only places the caret. While Settings is open, links stay
  underlined, so turning Clickable links on or off there shows the change right away, but a Ctrl+Click on one only
  places the caret.
- **Open Link and Copy Link in the editor's right-click menu.** While Clickable links is on, a right-click on a
  link adds both entries at the top of the menu. Open Link refuses the same links Ctrl+Click refuses, Copy Link
  copies the link exactly as the document has it, and a copy that fails is reported in Help → Problems.
- **Pointing-hand cursor over links.** While Clickable links is on, holding Ctrl (Cmd on macOS) over a link shows
  the pointing hand, so you can see where a Ctrl+Click opens a link.
- **Alt+Click adds a cursor.** Alt+Click (Option+Click on macOS) in the editor adds a cursor at the click and keeps
  the cursors already there, whether Clickable links is on or off. On Linux, a desktop that moves windows with Alt
  and the mouse can take the click first.
- **Theme link color.** A theme can set the clickable-link underline color with an optional `link_color` in its
  `editor` block. A theme without it keeps the derived color: its `accent_color` when it has a `chrome` block,
  `#4285F4` otherwise.
- **Optional single instance.** With Settings → General → "Open files from new launches in this window" turned
  on, launching rust-pad again (`rust-pad notes.txt`, `--new-file "text"`, or "Open with" in the file manager)
  opens the files in the running window, brings it forward, and opens no second window. It is off by default
  and works only with the standard data folder, not with `--portable`. See the README for its limits.
- **A warning when the portable folder isn't private.** On Linux and macOS, when a `--portable` copy of rust-pad sits
  in a folder other accounts on the computer can write to (one anyone can write to, or a shared group folder with the
  sticky bit), every launch records a warning in Help → Problems. The warning names the folder, where portable mode
  keeps the settings, unsaved tabs and undo history. Those accounts could read or change them through files they put
  there first. Windows is not checked.

### Fixed
- **A file deleted on disk no longer comes back on its own.** Auto-save wrote a tab over its path at every interval, so
  a file deleted, moved or renamed outside rust-pad while its tab was open came back again and again. Auto-save now
  writes only into a file that is still there. When an open file's path stays empty for 3 seconds, the File Not Found on
  Disk prompt asks about that tab: Keep writes the tab's text back as a new file, but never over a file that came back,
  through a link, or into a folder that is gone, and Discard closes the tab, asking first when it has unsaved changes.
  From the keyboard, Ctrl+S (Cmd+S on macOS) keeps it and Ctrl+W discards it; other keys don't answer the prompt, since
  it can open while you type. Help > Problems records when the file goes missing and when it comes back; a file that
  comes back with another time than rust-pad recorded gets the File Changed on Disk question instead. Live-monitored
  tabs aren't asked. Deleting an open file or folder from the workspace sidebar now closes its tabs, and the sidebar
  Delete is refused while one of those tabs has unsaved changes or another prompt is open. On Linux and macOS, Keep
  gives the new file the permissions rust-pad last saw on the deleted one (when it opened, reloaded or saved it, or
  you chose Keep My Version), less what the umask removes, or makes it readable only by you when none are on record.
- **Typing can no longer answer the File Changed on Disk prompt.** The prompt opens on its own when another program
  changes an open file, and from the keyboard a Tab or Shift+Tab could reach its Reload button, so the next Space or
  Enter reloaded the tab and lost its unsaved changes. Its buttons now take clicks only, like the File Not Found on
  Disk prompt's. From the keyboard, Ctrl+S (Cmd+S on macOS) keeps your version and saves it, which now also closes the
  question and adds a Help > Problems entry (before, the save went through and the question stayed open), and Ctrl+W
  closes the tab, asking first when it has unsaved changes.
- **The files behind unsaved tabs and Help > Problems are private from the start.** On Linux and macOS, the files that
  keep unsaved tabs, Help > Problems, saved workspaces, and each file's scroll and cursor position were created
  readable by other accounts and made private a moment later. In a folder other accounts can open, such as the folder
  of a `--portable` copy, another account could open one in that moment and keep reading what rust-pad wrote to it
  afterwards. They are now created private.
- **The open workspace comes back after a restart or shutdown.** Settings, including whether the workspace sidebar
  was open, were saved only when rust-pad closed normally, so after Windows restarted or shut down with rust-pad
  still open, the next start didn't reopen the workspace, and other settings changed since the last normal close
  were lost too. Settings are now also saved within 30 seconds of a change. Each window saves only the settings it
  changed, so a second rust-pad window (one opened from Explorer while single instance is off) no longer turns the
  first window's open workspace or the single-instance setting back when it saves or closes.
- **Settings file safety.** A settings file that stops parsing while rust-pad runs is moved to a `.bak` backup at the
  next settings save and reported in Help > Problems. One that can't be read at startup is left as it is instead of
  being moved aside, and that session doesn't save settings over it. Settings are synced to disk before they replace
  the file, so a power cut just after a save no longer leaves an empty settings file, and a window starting while
  another one saves no longer overwrites that save with defaults. On macOS, settings kept on a network share whose
  file system can't do the full flush macOS offers (an SMB share) get a normal flush instead, so saving them there
  still works.
- **Unsaved tabs, undo history and Help > Problems work from an SMB share on macOS.** With rust-pad's data on an SMB
  share (a `--portable` copy kept on a network drive, for example), the stores that keep unsaved tabs, undo history,
  Help > Problems, saved workspaces, and each file's scroll and cursor position couldn't open, because the share
  refuses the full flush macOS asks for. Unsaved tabs weren't kept across restarts, and Help > Problems recorded
  nothing. Those stores now get a normal flush on such a share, as the settings file does.
- **The session autosave keeps running while rust-pad is minimized.** The 30-second session autosave of unsaved tabs,
  settings, cursor positions and undo history paused while the window was minimized, so a change made just before
  minimizing was lost if Windows restarted or rust-pad was killed before the window was restored. It now runs while
  minimized too, except on Wayland, where a minimized window isn't woken. Auto-save of opened files (Settings >
  Auto-Save) now also runs while rust-pad is minimized, and it no longer writes over a file another program changed:
  it waits until you answer the File Changed on Disk question, also while the window is open. Until then that tab's
  changes are kept only in the open tab.
- **A failing undo-history save or auto-save is reported once.** Help > Problems got a new entry every 30 seconds,
  or at every auto-save interval, for as long as saving a tab's undo history or auto-saving its file kept failing,
  also while rust-pad was minimized. It now gets one entry when the failure starts and, when a later try works, one
  saying so.
- **Replace and Replace All now count as edits.** A Replace that landed while a save was in progress could mark the
  tab as saved without the replacement, so closing it asked nothing and the change was lost. Replace All in an
  untitled tab also wasn't picked up by the session autosave until the next keystroke.
- **Replace and Replace All work on the text as it is now.** They reused the match positions from the last search,
  so after typing in the document, or switching tabs, they could overwrite the wrong text. They search again first.
  Replace replaces the selected match, or the first match after the caret, scrolls to it, and the next Replace
  continues after the text it inserted instead of going back to the first match. An invalid regex now reports its
  error instead of replacing the previous search's matches, and Replace All across all tabs shows that error instead
  of "Replaced 0 occurrences".
- **Replace and Replace All can be undone.** Each Replace, and each tab's part of a Replace All, is one Ctrl+Z step
  that brings back the text from before it. Before, Replace recorded no undo step, so Ctrl+Z after one changed text
  at positions the Replace had moved.
- **Replace and Replace All leave one cursor.** With more than one cursor, the extra cursors stayed at their old line
  and column after a Replace or Replace All, so they could end up inside other text or past the end of a shortened
  line, and typing went there. A Replace or Replace All now keeps only the main cursor. When it changed the text,
  Ctrl+Z brings back the text and the cursors.
- **Shift+Tab with no selection can be undone.** Removing the indent from the caret's line is now one Ctrl+Z step
  and counts as an edit. Before, it recorded no undo step, so a later Ctrl+Z could change the wrong text, and a
  Replace right after it could use match positions from before the indent was removed.
- **Clicks and the caret line up with the text on long lines.** The editor measured its character cell a little off
  (its width was rounded to 1/32 of a point), so on lines longer than a few hundred characters a click could
  land one character away and the caret could sit beside its character; at column 1000 the caret was about 6
  pixels off.
- **The caret, clicks and selection line up with emoji and accented letters.** On a line holding an emoji (drawn
  wider than one character) or a letter with a separate combining accent, the caret, a click, the selection, the
  highlights for the selected word and the matching bracket, the special-character dots, and the link underline and
  Ctrl+Click were placed on a fixed character grid and drifted from the text, by most of a character per emoji. They
  now follow the drawn characters, and horizontal scrolling reaches the end of such a line.
- **Word wrap no longer hides the last character of a line one character longer than a multiple of the row width.**
  On such a line, followed by another, the last character was not drawn, nor the end-of-line marker that Show Special
  Characters adds, and a click where they belonged landed on the next line. The character now starts a row of its
  own.
- **Word wrap breaks each row where its text reaches the right edge.** Rows were cut after a fixed number of
  characters, so a row of emoji, fullwidth letters or other characters drawn wider than one character ran past the
  right edge, out of sight. With Show Special Characters on, a row holding NBSP, ZWSP, ZWNJ or ZWJ badges did the
  same. A row now holds as many characters as fit as they are drawn, and the caret, clicks, Up/Down and links follow
  the new rows. Rows of plain ASCII text break where they did before.
- **Renaming a file in the workspace sidebar no longer leaves a copy under the old name.** If the file was open
  in a tab, the tab kept pointing at the old name, so the next save (or auto-save) wrote the old file back next
  to the renamed one. Open tabs now follow a sidebar rename, including files inside a renamed folder, and the tab
  title shows the new name. Renaming onto the name of a tab whose file was deleted from disk is refused until
  that tab is closed, so two tabs can't end up saving to the same file.
- **The workspace sidebar can rename a file by changing only its case.** On Windows and macOS, renaming
  `notes.md` to `Notes.md` was refused as "already exists". It now works when the filesystem confirms both names
  reach the same file; a rename onto a different file is still refused. Recent Files also follows a sidebar
  rename instead of keeping the old path.
- **Names containing `:` or ending in `.` or a space are refused in the workspace sidebar on every platform.**
  Windows reads `notes:v2` as a hidden stream of `notes` and drops a trailing dot or space, so `Notes.md.` would
  name `Notes.md`. Such names are now rejected on Linux and macOS too, so a shared workspace stays usable on
  Windows.
- **Undo no longer applies edits that belong to a different version of a file.** The undo history rust-pad keeps
  between sessions was matched to files by path alone, so `Ctrl+Z` could insert or delete text that was never in
  the file on screen. That happened after renaming a file (or using Save As) and then creating a new file under the
  old name, after a file changed outside rust-pad between sessions, after undoing an edit and restarting, and after
  Reload from Disk. Saved undo history now loads only for the exact text it was recorded against, and Reload from
  Disk clears undo and redo. Undo history saved by earlier versions can't be checked, so it is discarded the first
  time each file is opened.
- **Saved undo history no longer depends on the Rust toolchain's internal hasher.** Each file's history was stored
  under a key from Rust's `DefaultHasher`, whose output may change between Rust releases, so a rebuilt rust-pad
  could stop finding a file's history. The key is now a fixed FNV-1a hash of the file's path.
- **The workspace sidebar catches up when the file watcher misses changes.** When the operating system drops file
  events, for example while a large batch of files changes at once, the watcher now says so and the sidebar reloads
  every folder from disk, keeping expanded folders open. Before, that signal was ignored on Linux and never sent on
  Windows, so the tree there could stay out of date until you used Reload from Disk. The sidebar also reloads from
  disk when more than 1,000 file changes arrive at once, instead of skipping the changes past the first 1,000.
- **Help > Problems no longer overwrites older entries when the problem log can't be read at startup.** A failed
  read restarted the entry numbering at 1, so each new problem replaced an old one. The problem log now stays off
  for that session instead, and the Problems icon in the activity bar is dimmed while the log can't be read.
- **Workspace changes that can't be saved are no longer shown as saved.** When the workspace database couldn't be
  read, adding or removing a folder or renaming the workspace changed the sidebar but saved nothing, so the change
  was gone after a restart. These changes now show only once saved; otherwise the sidebar stays as it was and Help >
  Problems says why. When a renamed folder is a workspace root and its new path can't be saved, Help > Problems says
  so.
- **Help > Problems says when it can't read the problem log** instead of "No problems recorded." The Help menu entry
  now shows when the problem log is unavailable, as the activity-bar icon does, and both show it as soon as a new
  problem couldn't be saved to the log.
- **Closing rust-pad asks before it drops unsaved changes.** Closing the window (its close button, Alt+F4, File >
  Exit or the taskbar, also while minimized) dropped unsaved edits to an opened file without a word: the next start
  reopened the file from disk, and its undo history didn't carry over. Unsaved new tabs went the same way when Restore
  Files on Startup was off, when they were over the session size limit, or in a window that can't keep its tabs.
  rust-pad now asks Save & Close, Discard or Cancel for each such tab before the window closes. Quitting from the macOS
  app menu (Cmd+Q) or the Dock, logging off and shutting down still close without asking; when rust-pad gets to
  finish, Help > Problems lists the tabs whose changes weren't kept.
- **Logs go to stderr, as CONTRIBUTING describes.** They went to stdout, so the capture commands in CONTRIBUTING
  saved nothing. Workspace log lines now also include the underlying cause of an error, not only its outer
  message.
- **Save & Close keeps the tab when the save fails.** Choosing Save & Close in the Unsaved Changes prompt closed
  the tab even when the file couldn't be written (a read-only or locked file, a full disk, or a character the file's
  encoding can't hold), so the changes were lost without a message. The tab now stays open with its changes, the
  reason appears in Help > Problems, and Close All stops at that tab.
- **Close All no longer comes back after its prompt was interrupted.** When another dialog (a file too large to
  open, a file that couldn't be opened, a failed print) replaced a Close All prompt, closing a single tab later with
  Save & Close or Discard went on to prompt for every other modified tab. Close All now ends when its prompt is
  replaced. Closing a different modified tab while Close All is asking about one also ends Close All now; before,
  answering that tab's prompt went back to Close All.
- **Help > Problems says when the sidebar can't watch a folder for changes.** A folder the file watcher couldn't
  watch stopped refreshing without any sign in the app. The entry names the folder and, when the system's
  file-watch limit is the cause, says so (on Linux, `fs.inotify.max_user_watches`).

### Updated
- Bumped `egui`, `eframe` and `egui_kittest` from `0.34.3` to `0.36.2`. egui now shapes text with the font's
  ligatures turned on, so the editor's bundled JetBrains Mono draws `!=`, `->`, `=>`, `==`, `<=`, `>=` and `::` as
  joined glyphs. Each character still takes its own column, so the caret and selections line up as before.
- Bumped `egui-phosphor` from `0.12.0` to `0.14.0`.
- Bumped `redb` from `4.2.0` to `5.0.0`. Existing databases open unchanged. On Linux, don't run rust-pad 3.2.3 or
  earlier while this version is open: the database lock changed, and an older rust-pad can't see this version's
  lock, so both would write the same files.
- Bumped `notify` from `8.2.0` to `9.0.0` and `notify-debouncer-mini` from `0.7.0` to `0.8.0`.
- Bumped `rfd` from `0.17.2` to `0.18.0`, `opener` from `0.8.5` to `0.9.0` and `dirs` from `6.0.0` to `7.0.0`.
- Bumped `anyhow`, `arboard`, `clap`, `encoding_rs`, `libc`, `regex`, `serde_json`, `trash`, `uuid` and
  `winresource` to their latest releases, and refreshed the rest of the lockfile. That moves `quick-xml` (Linux only)
  from `0.38.4` to `0.41.0`, which fixes RUSTSEC-2026-0194 and RUSTSEC-2026-0195.
- The pinned Rust toolchain moved from `1.93.1` to `1.99.1`. egui 0.36 needs Rust 1.95 or newer.

## [3.2.3]

### Fixed
- **`Enter` no longer toggles a highlighted workspace folder while you are editing a file.** Clicking a folder
  in the tree handed the keyboard to the sidebar, but the editor kept its caret, so `Enter` and the arrow keys
  drove the tree while it still looked like you were typing in the file. Clicking a folder now moves keyboard
  focus to the tree and hides the editor caret, so it is clear which pane has the keyboard. Click back into the
  file to resume editing.

### Updated
- Bumped `dark-light` from `2.0.0` to `3.0.0`.
- Bumped `redb` from `4.1.0` to `4.2.0`.

## [3.2.2]
- Forgot to bump the version in the previous release. So this is literally just a version bump. Sorry about that.

## [3.2.1]

### Fixed
- **Undo and redo work after multi-cursor edits.** Typing, deleting, or pasting with more than one cursor
  (a multi-column selection) recorded nothing on the undo stack, so pressing `Ctrl+Z` afterward did nothing
  or scrambled the text. Each multi-cursor change is now a single undo step: `Ctrl+Z` reverts the whole edit
  and `Ctrl+Y` reapplies it, and your multi-cursor selection is restored so you can keep editing.

### Dependencies
- **Dropped the `yaml-rust` and `plist` crates from the build.** `syntect` now compiles with only its
  bundled-highlighting features (`default-syntaxes`, `default-themes`, `regex-fancy`) instead of the full
  `default-fancy` set. The app only loads syntect's precompiled language and theme bundles, never raw
  `.sublime-syntax` or `.tmTheme` files, so the `yaml-load` and `plist-load` features only added unused
  parsers: the unmaintained `yaml-rust` (RUSTSEC-2024-0320) and `plist` (which pulls in `quick-xml`).
  Syntax highlighting is unchanged. On Windows and macOS this also removes `quick-xml`; on Linux
  `quick-xml` stays because the windowing and clipboard libraries depend on it, and bumping those is
  tracked separately. Removed the `quick-xml = "0.41.0"` workspace entry added in 3.1.0, which no crate
  referenced and so never affected dependency resolution.

## [3.2.0]

### Added
- **`F3` and `Shift+F3` repeat the last search without the Find & Replace window open.** Once you have
  searched for something, `F3` jumps to the next match of that term and `Shift+F3` to the previous one,
  even after you close the dialog, so you can step through matches straight from the editor.

### Fixed
- **The left pane in a vertical split shows its vertical scrollbar again.** When the left pane was made
  narrow enough (narrower than a single tab), the editor was sized to the tab strip's minimum width instead
  of the pane, so its scrollbar was drawn past the divider and clipped out of view. The editor is now kept
  within the pane at any width, so an overflowing document always shows its scrollbar.
- **Search highlight no longer lands on the wrong place after switching tabs.** Searching the same word in
  a second tab could highlight unrelated positions: the match cache was keyed by content version alone, and
  two tabs can share one, so the second tab reused the first tab's match offsets. Matches are now keyed per
  document, so each tab searches its own text.
- **The editor's scroll position and cursor survive a crash or forced quit.** Each file's scroll position
  and cursor were already restored when you reopened it, but they were written only when the app closed
  cleanly. An app that was killed, force-quit, or taken down by an OS shutdown reopened the files scrolled
  back to the top. Both are now saved on the same periodic interval as the list of open tabs, so a hard stop
  loses at most the last few seconds of scrolling instead of the whole position.

## [3.1.1]

### Added
- **Cycle case with `Ctrl+Shift+U`.** With text selected, pressing it walks the selection through UPPERCASE,
  then lowercase, then Title Case, then back to UPPERCASE. It acts only on a selection; with nothing
  selected it does nothing. Moving the cursor or changing the selection restarts the cycle at UPPERCASE.
- **`F3` and `Shift+F3` in Find & Replace.** While the dialog is open, `F3` (or Enter in the Find field)
  moves to the next match and `Shift+F3` moves to the previous one, so you can cycle through occurrences
  without leaving the keyboard.

### Changed
- **Find & Replace is now its own window.** It opens as a separate OS window instead of a panel pinned
  inside the app, so you can drag it anywhere on screen, including off the main window and onto another
  monitor. On platforms without multi-window support it falls back to the in-app dialog.

### Fixed
- **The text cursor no longer jumps to the start of a wrapped line.** When word wrap was on and a line
  filled the width exactly, the caret drew at the left edge of the line instead of the right; it now stays
  at the end where you are typing.
- **Dropping a file onto the window works while Find & Replace is open.** The non-modal dialog no longer
  swallows drag-and-drop; only the blocking dialogs do.
- **Enter in the Find field keeps cycling matches.** Previously it jumped to the first match and then lost
  focus, so a second Enter did nothing. Focus now stays in the Find field so repeated Enter presses walk
  through the occurrences.

## [3.1.0]

### Added
- **Search in Folder.** Search the contents of every text file under a folder without opening them.
  Reach it from the Folder scope in Find & Replace, from a folder or workspace-root right-click menu in
  the sidebar, or from a file tab's "Search in Containing Folder..." entry. In the Folder scope you can
  pick or change the folder to search with the "Choose Folder..." button. Matches appear in the Find All
  panel; double-clicking one opens the file and jumps to the match. The walk runs on a background thread,
  stays inside the chosen folder (symlinks and junctions that resolve outside it are skipped), ignores
  binary and oversized files and `.git`/`.hg`/`.svn` metadata, and is bounded by file, match, depth, and
  byte limits. When a limit is reached or files are skipped, the results panel says so.
- **Split from the tab menu.** Right-click a tab and pick "Split Vertically" or "Split Horizontally" to
  move that file into a new pane (offered when more than one tab is open), alongside the existing
  `Ctrl+Alt+V` / `Ctrl+Alt+H` shortcuts.
- **Keyboard navigation in the confirm dialogs.** The "Unsaved Changes" and "Reload from Disk" prompts now
  respond to the arrow keys to move the highlighted choice, Space or Enter to pick it, and Escape to
  cancel. The highlight starts on the non-destructive choice (Cancel).

### Fixed
- **Ctrl+S no longer reports a phantom external change.** Saving a file (including one opened from the
  command line into a fresh instance) no longer shows "the file was modified outside the program" for the
  app's own write. The live-file monitor now skips files with a save in flight and treats a modification
  time bump within two seconds of our own write as the OS settling that write rather than an outside edit.
- **"Save & Close" on an untitled tab no longer discards the content.** It now opens the Save As dialog
  and keeps the tab open, instead of closing the tab without saving.
- **Dialog buttons no longer shift on hover.** The Find & Replace and other dialog buttons kept their
  size and position when the pointer moves over them; previously a hovered button shrank by a pixel and
  nudged its neighbours.
- **Keyboard use of the Find & Replace dialog.** The button that currently has keyboard focus now shows a
  clear focus ring, so it is no longer ambiguous which one Enter or Space will trigger (previously the
  accent-filled "Find Next" always looked selected). Tab, Shift+Tab, and the arrow keys now stay within
  the dialog instead of moving focus out to the editor behind it.

### Dependencies
- **Bumped**: anyhow, clap, regex, serde, serde_json, and uuid
- **Added**: `quick-xml` to fix sec vulnerabilities [10](https://github.com/brenordv/rust-pad/security/code-scanning/10), [11](https://github.com/brenordv/rust-pad/security/code-scanning/11), and [12](https://github.com/brenordv/rust-pad/security/code-scanning/12). This is not used directly. It is used by plist, which is used by syntect.

## [3.0.0]

This release is a full visual overhaul of the application (new themes, new fonts, new chrome for tabs,
sidebar, dialogs, and status bar) plus a new activity bar and breadcrumb. The major version bump reflects
the changed default appearance: the `System` theme mode now maps to the new Aurora themes. Existing
configs, sessions, and the legacy themes (Dark, Light, Dusk, Wacky) keep working; on first launch after
the upgrade, the new built-in themes are added to the top of your theme list (a previously deleted Wacky
is not resurrected).

### Added
- **Four new built-in themes: Aurora Dark, Aurora Light, Graphite Dark, Graphite Light.** Aurora is the
  new default look; Graphite is a sharper, flatter alternative. The legacy themes are unchanged and still
  selectable. The `System` theme mode now resolves to Aurora Dark/Light and follows the OS light/dark
  setting live while the app is running (checked about every 2 seconds), instead of only at startup.
- **Bundled UI fonts.** The interface now ships with IBM Plex Sans (UI text) and JetBrains Mono
  (editor and other monospace text) compiled into the binary, so the app renders identically on Windows,
  macOS, and Linux instead of depending on system fonts. Both families are licensed under the SIL Open
  Font License 1.1; the full license texts are viewable under Help > About > Third-Party Notices.
- **Activity bar.** A vertical icon bar on the left edge with entries for the Workspace Explorer,
  Find & Replace, Problems (with an unread-count badge), and Preferences pinned at the bottom.
- **Breadcrumb strip.** A path strip above the editor showing the active file's workspace-relative
  location plus a file-extension hint. Toggle it with View > Show Breadcrumb; the choice is persisted
  (`show_breadcrumb` in the config).
- **Window geometry persistence.** Window size, position, and maximized state are saved on exit and
  restored on launch. Restores are validated against the saved monitor layout: a window whose title strip
  would land off-screen is pulled back into view, and multi-monitor positions (including negative
  coordinates) are preserved.
- **Config-file resilience.** A corrupt `config.json` no longer aborts startup. The broken file is
  preserved as `config.json.bak`, defaults are loaded, the incident is reported in the Problems menu, and
  config saving is disabled for the session so the evidence isn't overwritten. A config that references an
  unknown theme is reset to `System` and reported the same way.
- **Display-name sanitization.** File and workspace names shown in the breadcrumb and the sidebar header
  replace control characters and Unicode bidirectional-override characters with U+FFFD, so a crafted
  filename can't visually disguise its real extension (Trojan Source class, cf. CVE-2021-42574). The
  breadcrumb's extension hint is derived from the raw bytes and acts as the honest counter-signal.
- **Render pass tracing.** A TRACE-gated per-pass log for performance triage, recording the gap since the
  previous frame, the pass duration, and egui's repaint causes. Enable with
  `RUST_LOG=info,rust_pad_ui::app=trace`; it works in release builds. Capture instructions are in
  `CONTRIBUTING.md` (on Windows the release binary has no console, so stderr must be redirected).

### Changed
- **The tab strip moved into the editor column** (above the editor, below the breadcrumb), VS Code /
  Rider style, and was restyled: the active tab carries an accent bar and sits flush with the editor
  background, modified tabs show a dot instead of an asterisk (with an accessible ", modified" label
  suffix), pinned tabs show a pin icon, and overflow is handled with scroll arrows.
- **Status bar and menu bar restyle.** Tighter segments, themed colors, and a cursor-position segment
  that picks up the accent color. The Help menu now shows a small dot when there are unread problems,
  replacing the "⚠" label.
- **Workspace sidebar restyle.** Compact tree rows with chevrons, an accent indicator on the selected
  row, and a rebuilt header: the workspace name (truncated with a hover tooltip when long) next to
  New File, New Folder, and Collapse All buttons, with the remaining actions (Add Folder to Workspace,
  Show Hidden Files, Expand All, Hide Sidebar, Close Workspace) in an overflow menu.
- **Editor polish.** The active line's gutter number is highlighted, line height and gutter metrics come
  from the theme, the secondary caret in multi-cursor mode is themed, and end-of-line markers
  (when Show Special Characters is on) render per theme style: a return glyph, a CRLF chip, or the
  legacy badges.
- **Dialogs restyle.** Themed dialogs get a title band with a close button, a primary/secondary button
  hierarchy, and focus rings on text inputs. The background dims while a dialog is open over a focused
  editor. Centered dialogs (Settings, Problems, About, External Change) are now movable; they open
  centered but can be dragged.
- **Find Results panel restyle.** Rows have hover and selection states, results render as
  `tab:line  preview`, and a footer shows "Match n/m" for the current selection or the total match count.

### Fixed
- **Startup panic on multibyte characters in theme colors.** A user-edited theme whose hex color
  contained a multibyte character (e.g. `#ffèa00`) crashed the app at startup because the parser sliced
  the string at byte boundaries. Malformed colors are now rejected cleanly and fall back like any other
  invalid theme value.

## [2.12.3]

### Changed
1. Updated regex dependency;
2. Bumped the app version to 2.12.3. (Forgot to do this in the previous release)

## [2.12.2]

### Fixed
- **Hovering the workspace sidebar stole the arrow keys from the editor.** After clicking into a document, moving the mouse over the workspace panel (without clicking anything) caused the next arrow-key press to move the selection in the file tree instead of the caret in the text. Keyboard ownership was tied to the pointer *hovering* the sidebar; it is now strictly **click-to-focus**: the sidebar only takes the arrow/Enter/F2 keys after you click one of its rows, and releases them the moment you click back in the editor. Pointer position no longer affects where keystrokes go. (This supersedes the narrower 2.12.1 fix, which only covered the arrow press immediately after opening a file with Enter.)
- **`Shift+Tab` flattened unevenly indented lines to the left margin.** Dedenting a multi-line selection removed "a tab's worth" of spaces from every line independently, so lines indented with fewer spaces than the tab width collapsed all the way to column 0 and their relative indentation was lost. Dedent is now a **block operation**: it removes the smallest common amount of leading whitespace (capped at one indent level) from every selected line at once, preserving the relative indentation between them, and repeated presses march the block left until it reaches the margin. Tab-indented files and single-line dedent are unchanged.

## [2.12.1]

### Fixed
- **Unsaved tab content lost after an unexpected shutdown (power loss / hard kill).** Unsaved buffers were written to the session store only on a *clean* exit. The restore step then wiped the stored content, so if the app was killed (power loss, OOM, panic) before the next clean exit, tabs came back present but empty, with nothing reported in the Problems menu. The session is now persisted as a single **atomic snapshot** (tab list + unsaved content committed together) on a periodic timer while you edit, immediately after a restore, and on clean exit. A hard abort now loses at most the last autosave interval of edits instead of everything, and on the next launch a recovery is reported in the Problems menu ("Recovered N unsaved document(s) after an unexpected shutdown"). Note: unsaved content is now persisted continuously while editing (bounded by the existing session content size limit), not only between restarts.

## [2.12.0]

### Added
- **Find All results panel (Notepad++ style).** The Find/Replace dialog has a new **Find All** button that lists every match (in the current tab or across all open tabs, following the Scope selector) in a dockable results panel above the status bar. Each result shows `tab:line  text`; double-clicking a result activates its tab, selects the match, and hands keyboard focus to the editor. The panel stays in sync with the dialog's case/whole-word/regex options.
- **"Dusk" theme: a low-glare light theme.** A warm, parchment-toned light theme (never pure white) paired with the Solarized-light syntax palette, for users who find the high-contrast `Light` theme harsh. Available in Settings → Appearance alongside Dark, Light, and Wacky, and auto-added to existing configurations on upgrade.
- **Hide-sidebar button in the workspace toolbar.** The workspace sidebar header has a new collapse button that hides the panel without closing the workspace (reopen with `Ctrl+B` or the Workspace menu), distinct from the existing "Close workspace" action.

### Changed
- **Dark theme contrast.** The dark theme's text selection and occurrence-highlight colors are brighter and more opaque so selected and highlighted text stays legible.

### Fixed
- **macOS: "Too many open files" (EMFILE) after opening several workspace files.** The filesystem watcher used the kqueue backend, which consumes one file descriptor per watched directory; on a large workspace this exhausted the low (256) descriptor limit that macOS `.app` bundles inherit, causing failures when opening files, auto-saving, or saving config on exit. The watcher now uses the FSEvents backend (a single descriptor for the whole recursive watch), and on Unix the descriptor soft limit is raised to the hard limit at startup. The FSEvents path-coalescing behavior is already handled by the directory-reconciling tree refresh and the "Reload from disk" action.
- **Workspace sidebar kept the arrow keys after opening a file with Enter.** Pressing Enter on a file moved the cursor into the editor, but a pointer still resting over the sidebar reclaimed the arrow keys on the next press, so navigation drove the tree instead of the editor. The sidebar now only re-acquires keyboard ownership on a deliberate engagement (pointer movement within it, or a click), so focus stays with the editor after a file opens.

## [2.11.0]

### Added
- **Shift+click to extend a selection.** Clicking to place the caret and then Shift+clicking elsewhere now selects the text in between, matching standard text-editor behavior. The anchor is taken from the caret's current position (or the existing selection's anchor), so repeated Shift+clicks keep extending from the *original* anchor rather than resetting to each new click. Works in both directions (forward and backward), and a Shift+click on the caret's own position leaves nothing highlighted. Plain click (clears selection and moves the caret) and Shift+drag selection are unchanged.
- **Workspace context menu: `Reload from disk` for folders.** Right-clicking a folder (including a workspace root) now offers a "Reload from disk" item that re-reads that directory and its currently-expanded sub-tree from the filesystem and reconciles the tree with on-disk changes (new entries appear, deleted ones disappear) while preserving which folders are expanded. It is a deterministic, cross-platform way to refresh the tree when the live filesystem watcher misses a change.

### Fixed
- **macOS: folders created while the workspace was open could stay unlisted.** The sidebar's tree was updated incrementally from filesystem-watcher events that assume each event names the exact file or folder that changed. That is true for the Windows and Linux backends, but not for macOS, where the `notify` FSEvents backend coalesces a burst of changes into a single event for the *containing* directory. Such an event found the directory already present and was treated as a no-op, so entries created inside it during the session never surfaced (most visible with a folder like `.mcp-vault` that is written to in the background). The watcher now re-reads and reconciles a directory (and its expanded sub-tree) when an event targets the directory itself, and the new `Reload from disk` context-menu item provides a guaranteed manual refresh in any remaining edge case. Windows and Linux keep their existing per-entry fast path unchanged.

## [2.10.0]

### Added
- **File-tab context menu: `Copy Path` submenu.** Right-clicking a file tab now exposes the same `Copy Path > {Name | Full Path | Relative Path}` submenu available in the workspace tree (single-pane and split-view tab bars alike). Relative paths are resolved against the open workspace folder that contains the file; the `Relative Path` item is disabled when the file lives outside every workspace folder, and the whole submenu is disabled for unsaved buffers that have no path yet. Copies go through the same control-character refusal gate as the workspace feature (LF, NUL, ANSI escape, DEL, C1: Trojan-filename clipboard-injection class, cf. CVE-2017-12424).

## [2.9.0]

### Added
- **Workspace context menu: `Copy Contents` for files.** Right-clicking a file in the workspace now offers a "Copy Contents" item that decodes the file (UTF-8 / UTF-16 / detected legacy encoding), normalises line endings to LF, and pushes the result to the system clipboard. Binary-looking files (decode errors or NULs in the decoded text) are refused with a Problems entry. Files containing Unicode bidirectional override characters (Trojan Source attack class, CVE-2021-42574) are copied with a non-blocking notice so the user can verify before pasting into code or commit messages.
- **Workspace context menu: `Open in File Explorer` for folders.** Right-clicking a folder (including a workspace root) now offers an "Open in File Explorer" item that reveals the directory in the OS file manager (Windows Explorer, macOS Finder, `xdg-open` on Linux).
- **Workspace context menu: `Copy Path` submenu.** Right-clicking any entry now exposes a `Copy Path > {Name | Full Path | Relative Path}` submenu. Relative paths are resolved against the workspace root that contains the entry. Paths containing control characters (LF, NUL, ANSI escape, DEL, C1) are refused with a Problems entry to block the Trojan-filename clipboard-injection attack class (cf. CVE-2017-12424).
- **Workspace sidebar: mouse selection and full keyboard navigation.** Tree rows are now selectable: a single click highlights an entry without opening it, and a double click opens a file or toggles a folder. With an entry selected (or the pointer over the sidebar) the tree is fully keyboard-drivable: `↑`/`↓` move the highlight, `→` expands a folder then steps into its first child, `←` collapses a folder then jumps to its parent, `Enter` opens a file or toggles a folder, and `F2` starts an inline rename. Keyboard ownership is isolated per panel, so `↑`/`↓`/`→`/`←`/`Enter`/`F2` act on whichever of the sidebar or editor you last engaged and never bleed across.
- **Settings: Copy Contents size limits.** Two rows under Settings → History: a hard **maximum copy size** (default 64 MB; `0` = no limit) above which a file's contents cannot be copied to the clipboard, and a **warn threshold** (default 5 MB) above which copying first shows a confirmation dialog with the file path, the size, and a caveat about OS clipboard history. Both are independent of the editor's maximum-file-to-open setting.

### Fixed
- **Crash when multi-selecting around multi-byte characters.** Selecting the next occurrence of a word (`Alt+Shift+.`) in text containing a multi-byte codepoint (e.g. an em dash `—`) could panic with a char-boundary error and lose the affected tabs' contents. Occurrence search now converts between character and byte offsets correctly.
- **Renaming a folder that appears in the workspace more than once.** When the same physical folder was present both as a workspace root and nested under another root (possible since overlapping roots were allowed in 2.8.1), an inline rename could land on the wrong copy and leave the workspace root pointing at the old name. The rename now targets the exact row you selected, and the new name propagates to every other row for that physical folder, which updates and persists the affected workspace root(s).
- **macOS: pointer stuck as a hand cursor after switching windows.** Returning to the window via Cmd/Alt-Tab could leave the cursor showing the folder-row hand until it crossed between panels a few times; the cursor is now reset when the window regains focus.

### Changes
- **Workspace sidebar icon refresh.** Replaced the placeholder emoji glyphs in the workspace tree, sidebar toolbar (close / add / hidden-files toggle / collapse-all / expand-all), workspace-rename context menu, and the inline new-file / new-folder / rename fields with a coherent set of monochrome Phosphor icons. The icons scale with the active text size and recolour with the current theme. The new vocabulary lives in `crates/rust-pad-ui/src/icons.rs` so any future swap is a one-file change.
- **Workspace tree rendering refactored around a `RenderCtx`.** The recursive `render_entry_list` and per-entry helpers now share a small context struct instead of nine positional arguments. The new struct also threads the owning workspace-root path down to every entry so the new Copy Path / Copy Contents handlers have it without re-walking the tree.

## [2.8.1]

### Added
- **Per-file view-state persistence**: cursor position and scroll offset are now remembered for every file you open and restored the next time the file is opened, across tab close, app restart, and session reopen.
- **Expand All / Collapse All** toolbar buttons in the Workspace sidebar that fold or unfold every workspace root in one click.
- **Stem selection on rename / new entry** in the Workspace sidebar: the part of the name before the last `.` is pre-selected (matching VS Code / IntelliJ behavior) so you can rewrite the base while keeping the extension.

### Fixed
- External-change prompt no longer surfaces for inactive tabs. The "file changed on disk" dialog only appears for the currently active document; switching to a flagged tab raises the prompt on the next frame. Previously, a stale flag on any background tab could pop the dialog out from under unrelated editing.
- Fixed Ctrl+V doing nothing in inline workspace text fields on macOS. egui's TextEdit only paste-handles `Cmd+V` on macOS, so Ctrl-only paste was dropped silently in rename / new-file / new-folder fields. Ctrl+V now synthesizes a Paste event into the focused field. Pasted text is sanitized, CR/LF/NUL are stripped and the result is rejected (with a Problems entry) if it is not a valid single-segment filename.
- Fixed Ctrl+A / Ctrl+C / Ctrl+V / Ctrl+X / Ctrl+Z / Ctrl+Y in inline workspace fields also affecting the editor. The editor-input suppression that already covered the workspace rename field is now extended to the new-entry and rename-entry fields too, so shortcuts in those text inputs no longer bleed through to the underlying document.
- Workspace folders that overlap (nested or parent of an existing root) are now allowed. Only exact-path duplicates are rejected. The previous "no overlap" rule blocked legitimate setups like adding both a monorepo root and one of its subprojects.
- Added symlink-loop detection when adding a workspace folder. Folders that walk back into themselves through symlinks (within the first 64 levels) are now rejected with a Problems entry instead of hanging the lazy scan.
- Filename validation on a new file, new folder, and rename in the workspace sidebar. Empty names, `.`, `..`, names containing `/` `\` NUL or control characters, absolute paths, and Windows drive prefixes (`C:`) are now rejected and surfaced in the Problems dialog, instead of silently creating files outside the intended directory.
- Capped workspace filesystem events at 1000 per UI tick. During large refactors or rapid bulk operations, an unbounded event queue could starve the UI. Surplus events stay queued for the next tick, and an overflow warning is logged at most once per minute.
- Coalesce duplicate `(kind, path)` filesystem events in a single drain. Overlapping recursive watchers can emit the same notification multiple times; deduplication bounds per-tick work amplification at N=1.
- Fixed the Workspace sidebar freezing when toggling Expand All on a large tree. The action was traversing every recursively rendered directory, which forced lazy-load of the entire reachable filesystem on a single frame. Bulk expand/collapse now only flips the workspace-root flags; descendants are expanded normally on click.
- Fixed syntax highlighting not refreshing existing text when an untitled tab is saved under a recognized extension (e.g., typing Markdown in a new tab and saving it as `*.md`). The galley cache only invalidated on colour-theme changes, so lines whose textual content had not changed kept their old Plain Text styling until they were retyped. The cache now also invalidates when the detected syntax language changes, while staying stable across same-language renames.

### Changes
- Updated dependencies egui, eframe, serde_json, egui_kittest, and pdf-writer to their latest stable versions.
- Internal refactor (no user-visible behaviour change): collapsed the duplicated bincode-deserialize-with-corruption-fallback pattern across the workspace, session, and view-state stores into a shared `deserialize_record` helper that preserves the per-store size limits, and collapsed the paired `tracing::warn!` + problem-log write pattern across the UI layer into `warn_problem` / `info_problem` helpers.

## [2.8.0]

### Added
- New **Trim Whitespace** line operations (Edit menu): trim trailing whitespace, leading whitespace, or both from every line in the selection (or the current line when there is no selection).
- New **Join Lines** operation (Edit menu): collapses the selected lines into a single line, with exactly one space at each junction (trailing/leading whitespace at the joins is stripped, while the leading whitespace of the first line and trailing whitespace of the last line are preserved).

### Fixed
- Fixed multi-cursor same-line replacement breaking the line. Selecting several instances of a word on one line (Alt+Shift+.) and typing a replacement scrambled the text because the per-cursor edits shifted each other's character offsets. Edits are now applied so earlier replacements no longer corrupt the positions of later ones.
- Fixed Tab / Shift+Tab on a multi-line selection only changing the line containing the cursor. Indent/dedent now applies to every line covered by the selection.
- Fixed pressing Tab with an active selection deleting the selected text instead of indenting it. A selection is now indented (or dedented with Shift+Tab) line-by-line, preserving its contents.
- Fixed the beginning of a multi-line selection escaping when indenting/dedenting. The selection's top endpoint is now pinned to the start of the first line so its growing/shrinking indentation stays inside the selection across repeated presses; the bottom endpoint keeps tracking its text.
- Fixed arrow Up/Down skipping whole logical lines when word-wrap is on. Vertical navigation now moves one *visual* (wrapped) line at a time, treating soft-wrapped segments like hard line breaks, with a sticky column that survives passing through shorter segments. Behavior is unchanged when word-wrap is off.

## [2.7.0]

### Added
- Drag-and-drop folders onto the application window to add them to the active workspace. If no workspace exists, one is created automatically. The sidebar is shown after the drop so the user can see the result.

### Fixed
- Suppressed false-positive SonarCloud security finding about missing `Cargo.lock` in workspace member crates. Cargo workspaces produce a single lock file at the root by design.

## [2.6.0]

### Added
- Added the ability to the **Workspace** sidebar to include hidden folders.

### Fixed
- Updated minimum window dimensions for the settings dialog to accommodate new content and stop it from wiggling around.
- Fixed toggle menu items (e.g., View -> Synchronized Scrolling) showing a square instead of a checkmark and being misaligned when off. Replaced manual text prefix with a proper checkbox widget.

## [2.5.0]

### Added

#### Workspace Sidebar
- New **Workspace** menu and sidebar panel (Ctrl+B to toggle) that provides a file explorer for organizing project folders into named workspaces.
- **Named workspaces**: Create, rename, switch, and delete workspaces. Each workspace groups a set of root folders and is persisted across app restarts in a dedicated database (`rust-pad-workspaces.redb`).
- **Folder management**: Add folders to a workspace via the menu or sidebar toolbar. Duplicate and overlapping (parent/child) folders are detected and rejected with a user-visible message. Remove folders from the workspace without deleting them from disk.
- **File tree**: Collapsible folder tree with lazy-loaded children (scanned on first expand, cached afterwards). Directories are listed before files, both sorted alphabetically (case-insensitive). Hidden files (starting with `.`) are filtered out. Large directories are capped at 10,000 entries.
- **File operations from sidebar**: Double-click a file to open it in the editor. Right-click context menus offer New File, New Folder, Rename, and Delete (send to trash) for files and directories. Inline text fields for naming new entries and renaming existing ones.
- **Real-time filesystem monitoring**: Workspace directories are watched via the `notify` crate with 500ms debouncing. New, modified, and deleted files update the tree incrementally without full re-scans.
- **Session persistence**: Sidebar visibility, width, and the active workspace are saved to configuration and restored on startup. The sidebar width is resizable (150–500px) via config.
- **Keyboard shortcut**: Ctrl+B toggles sidebar visibility. Enter confirms inline rename/create; Escape cancels. Key input is suppressed from the editor during inline edits to prevent bleed-through.
- **Inaccessible folder handling**: Root folders that become unavailable (unmounted drives, deleted directories) are shown with a warning icon and "(unavailable)" label instead of crashing.

## [2.4.4]

### Fixed

- Fixed syntax highlighting breaking across wrapped lines. Each wrapped segment was highlighted independently without context from the rest of the logical line, causing incorrect colors at wrap boundaries. The full line is now highlighted once and clipped to each segment's byte range.
- Fixed word-wrap flickering caused by `chars_per_line` oscillating between frames. The initial wrap map used `SCROLLBAR_WIDTH` while the rebuild path used `layout.vscroll_width`, which could differ. Both now consistently use the `SCROLLBAR_WIDTH` constant.
- Enabled galley caching for wrapped lines. Previously wrapped segments always bypassed the cache (`cache_line_idx` was `None`), causing redundant layout work every frame.
- Fixed galley cache pruning using logical line indices instead of visual line indices, which caused cache misses in wrapped mode.
- Added external file change detection for all open documents (not just live-monitored ones). When a file is modified outside the editor, a dialog now prompts the user to reload or keep their version.
- Added horizontal scroll support (overflow arrows, auto-scroll to active tab) to the split-pane tab bar, matching the main tab bar behavior.

## [2.4.3]

### Fixed

- Fixed pinned tabs not moving to the beginning of the tab bar in split view. The pin/unpin operations reordered the global document vector but did not reorder the per-pane order vectors, so pinned tabs stayed in place visually. Added a stable-partition step that reorders the affected pane's tab order after each pin/unpin.

## [2.4.2]

### Fixed

- Fixed text appearing in both panels when typing in split view. Both pane editors were unconditionally grabbing focus and processing the same frame-global keyboard events. Added an `auto_focus` flag to `EditorWidget` so only the focused pane's editor requests focus and processes keyboard input.
- Fixed zoom being global instead of per-file/panel. Moved the zoom level from `ThemeController` (single global value) to each `Document`, so each tab maintains its own independent zoom. Zoom changes via Ctrl+Scroll, Ctrl+Plus/Minus, and the View menu now target the active document only.

### Changed

- `ThemeController::zoom_level` renamed to `default_zoom_level`: it now only sets the initial zoom for newly-created documents and is persisted to config on exit. The per-document zoom starts at this default.
- Removed `zoom_in()`, `zoom_out()`, and `zoom_reset()` methods from `ThemeController`; zoom mutations are now applied directly to `Document::zoom_level`.
- Removed the `zoom_request` output field from `EditorWidget` and the associated propagation logic in the single-pane and split-pane render paths.
- Status bar now displays the active document's zoom level rather than the global zoom.

## [2.4.1]

### Fixed

- Fixed a crash when clicking on an empty line (or empty document) with word wrap enabled. The wrap-row offset could exceed the line length, causing a slice-out-of-bounds panic in `screen_to_position`.
- Panics are now captured by the problem logger (Help > Problems) via a custom panic hook, so crash information is visible to users after a restart instead of being lost.

### Changed

- Extracted shared database-opening boilerplate (`open_or_create_db`) into a reusable helper, which removes the code duplication between `ProblemStore::open()` and `SessionStore::open()`.
- Removed leftover mock problem entries added during development.

## [2.4.0]

### Added

#### Problems Panel (Help → Problems)
- New **Help → Problems** menu entry opens a dialog listing all application errors and warnings in reverse chronological order (newest first). Each entry shows a timestamp and a human-readable error message.
- Users can **mark individual entries as read**, **mark all as read**, **copy** an error message to the clipboard, or **clear** the entire log.
- The **Help** menu shows a warning indicator (`Help ⚠`) and an unread count badge (e.g. `Problems (3)`) whenever there are unread entries, so background failures are visible at a glance.
- Problem entries are stored in a dedicated crash-safe database (`rust-pad-problems.redb`) so they survive unexpected termination. The database is created in the platform-standard data directory (or next to the executable in portable mode).
- The following errors are now captured in the problem log:
  - File open failures (encoding errors, I/O errors)
  - Auto-save failures
  - Live reload failures
  - Print / Export-as-PDF failures
  - Document encoding failures on save
  - Reload-from-disk failures
  - File recovery failures
  - Undo history database open failures (startup)
  - Session store open failures (startup)
  - Session tab restore failures (startup)
  - CLI file open failures (startup)
  - History flush/delete failures
  - Session and config save failures (shutdown)
- The Problems dialog can be dismissed with the Escape key, consistent with all other dialogs.

## [2.3.0]

### Added

- **Auto-focus find input**: The Find/Replace dialog now automatically focuses the find text field when opened, so the user can start typing immediately without clicking.
- **Copy selection into find field**: Pressing Ctrl+F or Ctrl+H with text selected automatically populates the find field with the selected text (single-line selections only).
- **Scroll to match on Find Next/Prev**: The viewport now scrolls to keep the current match visible when cycling through results with Find Next or Find Prev.
- **Search history dropdown**: A small dropdown button next to the find field lets the user recall recent search queries (session-only, up to 20 entries, deduplicated). History is recorded on Find Next, Find Prev, Replace, and Replace All actions.
- **Non-modal Find/Replace**: The Find/Replace dialog no longer blocks editing. Users can click into the editor to type, use shortcuts, and make changes while the dialog stays open. The dialog becomes semi-transparent when it loses focus, a visual cue of which surface is active.
- **Default line ending setting**: New "Default Line Ending" option in Settings → Editor. Choose between System (OS default), Unix (LF), or Windows (CRLF) for new documents. Files opened from disk keep their detected line ending.

## [2.2.0]

### Added

- **Drag and Drop**: Files can now be dragged and dropped onto the editor window to open them. A translucent overlay with a "Drop file(s) to open" hint is shown while hovering. Multiple files can be dropped at once; duplicates are detected and switched to automatically.
- **Escape closes all dialogues**: All dialogs (Settings, About, Unsaved Changes, Reload from Disk, File Too Large, File Open Error, Print Error) can now be dismissed with the Escape key. Dialogs close one per keypress in priority order, from most-modal to least-modal.

### Changed

- Renamed the "Cancel" button in the Go to Line dialog to "I'm not going anywhere".

## [2.1.2]

### Fixed

- Fixed garbled text rendering after switching themes. The galley render cache was not invalidated when the syntax highlighting theme changed, causing stale cached galleys with old theme colors to be displayed.

## [2.1.1]

### Added

- Added packaging for Windows, macOS, and Linux (deb, AppImage, tar.gz) so the built app will have the proper icon.

## [2.1.0]

### Changed

#### Replace `printpdf` with `pdf-writer` for PDF generation
- Replaced the `printpdf 0.9.1` PDF backend with `pdf-writer 0.14.0` (from the typst team) to resolve RUSTSEC-2023-0019 (`kuchiki 0.8.1` unmaintained advisory).
- Added `ttf-parser 0.25.1` for font metric extraction and cmap parsing. This enables proper Type0/CIDFont embedding with a ToUnicode CMap (text is now selectable and searchable in generated PDFs).
- Eliminated 53 transitive dependency warnings from the azul/html5ever/kuchiki subtree. The new `pdf-writer` brings only 4 transitive deps (`bitflags`, `itoa`, `ryu`, `memchr`).
- PDF output is functionally identical: same A4 layout, same header/footer/gutter, same monospace DejaVu Sans Mono font, same Unicode coverage. No user-facing changes.

## [2.0.0]

### Added

#### Print / Export as PDF
- New **File → Print...** entry (Ctrl+P) renders the active document to a temporary PDF and opens it in the system's default PDF viewer, so the user can print from there. Works on Windows, macOS, and Linux with no per-platform configuration.
- New **File → Export as PDF...** entry uses the same pipeline but writes the PDF to a user-chosen path instead of opening a viewer.
- PDF output: A4 portrait, monospace (DejaVu Sans Mono, bundled, OFL-compatible license), header with filename + full path + generation timestamp, footer with `Page N of M`, optional line-number gutter.
- Pagination, tab expansion, CRLF handling, and soft-wrap of very long lines are all correct for documents of any size. Unicode content (Latin supplement, Cyrillic, CJK) renders natively; glyphs not in the bundled font fall back to `.notdef`.
- PDF generation runs on a dedicated background worker thread so the UI stays responsive during large jobs. A `Generating PDF…` indicator appears in the status bar while a job is in flight, and the menu entries plus shortcut gate on in-flight state to prevent duplicate jobs.
- On startup, any stale `rust-pad-print-*.pdf` temp files older than 24 hours are cleaned up best-effort.
- If the default viewer cannot be launched (rare), a "Print / Export Failed" dialog surfaces the error and offers a "Reveal in File Manager" button so the generated PDF is still reachable.
- New `print_show_line_numbers` config setting (default `true`) controls whether the line-number gutter appears in the generated PDF. Persisted in `rust-pad.json`.

#### Split View
- New **View → Split Vertically** (Ctrl+Alt+V) and **View → Split Horizontally** (Ctrl+Alt+H) entries divide the editor area into two panes separated by a draggable divider. **View → Remove Split** collapses back to a single pane.
- Each pane owns its own tab strip and active tab. The previously active document is moved into the right (or bottom) pane on enable; if only one tab is open, a fresh untitled tab is created so both panes have content immediately.
- The divider can be dragged to resize the panes (clamped so neither pane shrinks below ~80 px). Double-click the divider to reset to a 50/50 split.
- Right-click any tab in a pane and choose "Move to Other Pane" to reassign it without drag-and-drop. Closing the last tab in a pane automatically collapses the split.
- A 1px accent border around the focused pane shows which pane currently receives keyboard input and menu actions.
- Split layout (orientation, divider ratio, per-pane tab assignment, focused pane) is persisted across app restarts via the session store.

#### Synchronized Scrolling
- New **View → Synchronized Scrolling** entry (Ctrl+Alt+S) mirrors user-initiated scroll deltas from the focused pane to the other pane while split view is active. Useful for diffing two versions of the same file side by side.
- Only continuous, user-initiated scrolls (mouse wheel, scrollbar drag, keyboard navigation) propagate. Programmatic jumps from Go to Line, Find/Replace, and bookmark navigation keep the other pane in place.
- Each pane's viewport is independently clamped to its own content height, so deltas that would push one pane past its content boundary are silently capped without causing drift.
- New `sync_scroll_enabled` (default `false`) and `sync_scroll_horizontal` (default `true`) config settings persist the user's choice across runs. The menu entry is gated on split view being active.

#### Pin Tabs
- Right-click any tab → "Pin Tab" / "Unpin Tab" toggle. Pinned tabs are marked with the 📌 pushpin emoji prepended to the title.
- Pinned tabs are always rendered to the left of unpinned tabs. Pinning a tab moves it to the rightmost slot of the pinned section; unpinning moves it to the leftmost slot of the unpinned section. The active tab follows its document throughout the move.
- Bulk-close operations skip pinned tabs:
  - "Close Unchanged Tabs" keeps pinned tabs even if they are unchanged.
  - "Close Others" keeps pinned tabs other than the right-clicked one.
  - "Close All" leaves pinned tabs alone (modified or not) and only prompts for unpinned modified tabs.
- The × button and middle-click still close pinned tabs individually: pinning prevents accidental bulk close, not deliberate per-tab close.
- Pin state is persisted across app restarts via the session store.

#### Tab Coloring
- Right-click any tab → "Set Tab Color" submenu with a 9-color palette (Red, Orange, Yellow, Green, Cyan, Blue, Purple, Pink, Gray) plus "Clear Color".
- A tab with an assigned color always shows its colored accent stripe at the top, even when inactive, useful for visually grouping related tabs at a glance.
- Inactive tabs without an assigned color still show no accent. Active tabs without an assigned color continue to show the theme accent.
- Tab color is persisted across app restarts via the session store.

#### Drag-and-Drop Tab Reordering
- Click and hold any tab, then drag horizontally to reorder it in the tab bar. The dragged tab is dimmed in place and a vertical accent-colored indicator shows where it will be dropped on release.
- Pinned tabs are clamped to the pinned section and unpinned tabs to the unpinned section: drags cannot cross the boundary, preserving the pin/unpin layout.
- Pressing `Escape` during a drag cancels it and leaves the tab order unchanged.
- Moving the pointer vertically out of the tab bar does **not** cancel the drag (accessibility: users who cannot hold a perfectly horizontal line do not lose an in-progress reorder). The drag continues until the mouse button is released or `Escape` is pressed.
- The active tab always follows its document through the reorder.

#### One-Time Session Reset on Upgrade
- Adding pin and color metadata to the session store schema is a breaking change to the bincode-encoded `SessionTabEntry` format. On the first launch after upgrading to v2.0.0, the previous session file will fail to deserialize and the app will start with a fresh, empty session (a warning is logged). Open files will not be reopened automatically that one time. From v2.0.0 onward, the new fields are persisted and restored normally.

#### Reload from Disk
- File menu entry "Reload from Disk" to discard unsaved changes and reload the file from its on-disk state.
- Confirmation dialog when the document has unsaved modifications.
- Grayed out for untitled (unsaved) tabs.

#### Save a Copy
- File menu entry "Save a Copy As..." to save the current document to a different path without changing the active file.
- The document's path, title, and modified state remain unchanged after saving the copy.

#### Bulk Tab Close Operations
- "Close Unchanged Tabs" in the File menu and tab context menu: closes all tabs without unsaved changes.
- "Close All" in the tab context menu: closes all unmodified tabs, then prompts for modified tabs.
- "Close Others" in the tab context menu: closes all tabs except the right-clicked one.

#### Bookmark Visual Indication
- Bookmarked lines now display a blue circle indicator in the gutter (line number area).
- Visible in both light and dark themes, in both wrapped and non-wrapped modes.

#### File Size Validation
- Files are now validated against a configurable size limit before loading to prevent out-of-memory crashes. Default limit: 512 MB.
- New `max_file_size_mb` setting in `rust-pad.json` (0 = no limit, configurable 1-10240 MB). Also available in the Settings dialog under "File Size Limit".
- Applied to all file-open paths: file dialogs, recent files, CLI arguments, session restore, and live monitoring reloads.

#### UTF-16 Odd-Byte Validation
- UTF-16 LE and BE files with an odd number of bytes after BOM removal are now rejected with a clear error instead of silently dropping the last byte. This prevents silent data corruption when opening truncated or malformed UTF-16 files.

#### Bincode Deserialization Size Limits
- Deserialization of undo history entries, document metadata, and session data from redb databases is now bounded to prevent out-of-memory crashes from corrupted database files.
- Corrupted records are now skipped with a warning log instead of preventing the app from starting. History limits: 50 MB per edit group, 1 KB for metadata, 10 MB for session data.

#### Data Directory Permissions
- The history data directory is now created with owner-only permissions (0700 on Unix) to prevent other local users from listing database files.

#### History Database File Permissions
- The `history.redb` file is now created with owner-only read/write permissions (0600 on Unix) to prevent other local users from reading undo history containing deleted sensitive text.

#### Session Database File Permissions
- The `rust-pad-session.redb` file is now created with owner-only read/write permissions (0600 on Unix) to prevent other local users from reading unsaved tab content.

#### GitHub Actions SHA Pinning
- All third-party GitHub Actions in CI, release, and SonarCloud workflows are now pinned to full commit SHAs instead of mutable version tags. This prevents supply chain attacks where a compromised action could inject malicious code into builds or release artifacts.

#### Release Artifact SHA256 Checksums
- Release builds now generate a `SHA256SUMS.txt` file containing SHA256 checksums for all release artifacts (Windows .zip, macOS .zip, Linux .tar.gz, .deb). The checksum file is uploaded alongside the binaries in GitHub Releases so users can verify download integrity.

#### Rust Toolchain Version Pinning
- Added `rust-toolchain.toml` pinning the Rust compiler to version 1.93.1 with `rustfmt` and `clippy` components. This makes builds reproducible across all developer machines and CI environments and prevents surprise failures from new Rust releases.

#### Platform-Standard Config and Data Directories
- Configuration (`rust-pad.json`) is now stored in the platform-standard config directory: `~/.config/rust-pad/` (Linux), `~/Library/Application Support/rust-pad/` (macOS), `%APPDATA%\rust-pad\` (Windows).
- Data files (`history.redb`, `rust-pad-session.redb`) are now stored in the platform-standard data directory: `~/.local/share/rust-pad/` (Linux), `~/Library/Application Support/rust-pad/` (macOS), `%APPDATA%\rust-pad\` (Windows).
- On first launch, existing config and data files next to the executable are automatically migrated (copied) to the new locations. Originals are preserved for downgrade safety.
- If the platform directory cannot be determined, falls back to the executable directory with a warning.
- New `--portable` CLI flag stores all config and data next to the executable (useful for USB/portable installs).
- The `RUST_PAD_DATA_DIR` environment variable continues to override the history data directory location.
- All new directories and files are created with restrictive permissions (directories: 0700, files: 0600 on Unix).

## [1.3.0] - 2026-04-06

### Added

#### Tab Bar Horizontal Scrolling
- When open tabs exceed the available width, the tab bar now scrolls horizontally. Mouse wheel over the tab area scrolls tabs left/right, matching Notepad++ behavior.
- Left (`◀`) and right (`▶`) arrow buttons appear at the right side of the tab bar when tabs overflow. Buttons are disabled (faded) when at the scroll boundary.
- Auto-scroll: switching tabs (click, Ctrl+Tab, keyboard), opening files, or creating new tabs automatically scrolls the tab bar to keep the active tab visible.
- Closing tabs adjusts the scroll offset to avoid blank space at the end.

### Fixed

#### Tab Bar Width Jitter
- Tab width no longer shifts when hovering or switching between active and inactive tabs. Each tab is now rendered as a single allocated rect with a fixed layout (`padding + title + gap + close_area + padding`), replacing the previous two-widget approach (separate `Button` for title and conditional `Button` for close).
- The close button (`×`) is now drawn inside the tab background. It is visible on the active tab and on hover of inactive tabs, matching VS Code behavior. The close button area is always reserved in the layout so that tab width stays constant regardless of state.

## [1.2.0] - 2026-04-05

### Added

#### Auto-Indent on Enter
- Pressing Enter now inherits the leading whitespace (spaces or tabs) from the current line, matching the behavior of VS Code and Notepad++.
- Works with multi-cursor editing: each cursor inherits indent from its own line.

#### Bracket Matching Highlights
- When the cursor is on or adjacent to a bracket (`(`, `)`, `[`, `]`, `{`, `}`), both the bracket and its matching counterpart are highlighted with a background color.
- Supports nested and mixed bracket types. Search is capped at 10,000 characters to avoid freezing on large files.
- Highlight color is theme-aware and configurable via the `matching_bracket_color` field in custom themes.

#### Session Store Size Limit
- Added a configurable size limit (`session_content_max_kb`) for unsaved tab content persisted in the session store. Default: 10,240 KB (10 MB).
- Tabs exceeding the limit are saved as metadata only (title preserved, content skipped). On restore, these tabs appear empty with the original title.
- Setting the limit to 0 disables the check (unlimited, backward-compatible).
- Each tab is checked independently: one large tab does not block others.
- Configurable via the Settings dialog under the History tab ("Max unsaved content to restore (KB)").

#### Async File I/O
- File open dialogs, save-as dialogs, file reads, and file writes now run on background threads, so the UI stays responsive during slow I/O (network drives, USB sticks, large files).
- The status bar shows an activity indicator with a spinner ("Opening...", "Saving...", "Reading...") while I/O is in progress.
- Editing is blocked while a file dialog is open, so content that is being saved cannot be modified.
- Opening the same file concurrently is de-duplicated: the existing tab is activated instead.
- Content version tracking preserves the modified flag correctly if the user edits between save initiation and completion.

### Changed

#### Galley Cache Granularity
- The render cache no longer clears all cached galleys when the document content changes. Per-line content hashes already guard correctness, so unchanged lines now keep their cached galleys across edits.
- Added periodic pruning of cached galleys outside the visible range (±50-line margin) to bound memory usage.
- Net effect: editing a single line in a large file (50K+ lines) no longer forces re-highlighting of every visible line on the next frame.

#### Dependencies
- Updated `egui`/`eframe` to 0.34, `chardetng` to 1.0, and other dependencies. Adjusted API usage to align with upstream changes.

#### Architecture: Decompose App Struct
- Decomposed the monolithic `App` struct (which held ~40 fields and ~26 methods) into five focused, composable sub-structs. `App` is now a thin orchestrator that wires these components together in the update loop.
  - **ThemeController**: owns editor theme, theme mode, available themes, accent color, syntax highlighter, and zoom level. Provides `set_mode()`, `zoom_in/out/reset()`, and `apply_theme_visuals()`.
  - **RecentFilesManager**: owns the recent files list, enabled flag, max count, and cleanup strategy. Provides `track()`, `cleanup_on_menu_open()`, and config serialization.
  - **FileDialogState**: owns remember-last-folder preference, default work folder, last-used folder, and default extension. Provides `resolve_directory()` and `update_last_folder()`.
  - **AutoSaveController**: owns enabled flag, interval, and timer. Provides `tick(&mut TabManager)` which checks timing and saves all modified file-backed documents.
  - **LiveMonitorController**: owns the file-check timer. Provides `tick(&mut TabManager)` which polls for external file changes and reloads live-monitored documents.

## [1.1.0] - 2026-04-05

### Added

#### Context Menu
- Right-click the context menu in the editor area with clipboard actions (Cut, Copy, Paste, Delete), selection actions (Select All, Invert Selection), and scoped text operations.
- Scoped operations: Convert Case and Line Operations (sort, remove duplicates, remove empty lines) can now target either the entire document or just the current selection.
- Invert Selection: toggles selection (no selection → select all, full selection → clear, partial → invert to unselected regions).

#### Vertical Selection Improvements
- Alt+Shift+Up/Down now supports shrink behavior: pressing the opposite direction removes the furthest cursor instead of always adding.
- New vertical cursors inherit the primary cursor's selection column range.

#### Recent Files
- Recent files history with configurable max count (1–50, default 10).
- Automatic cleanup of non-existent files with three strategies: On Startup, When Menu Opens, or Both.
- "Open Recent" submenu in the File menu with tooltip showing full path.
- Recent files list persisted in the application configuration.

#### Settings Dialog
- Redesigned settings dialog with a two-column layout: left navigation sidebar and right scrollable content panel.
- New "History" settings tab for configuring recent files behavior.

### Changed
- Menu bar buttons now use `shortcut_text()` for consistent keyboard shortcut display.
- Editor widget returns a `Response` to support context menu attachment.
- `merge_overlapping_cursors` visibility changed from `pub(crate)` to `pub`.
- Find/Replace shortcut (Ctrl+H) added to the Edit menu in addition to the Search menu.
- Updated dependencies.


## [1.0.0] - 2026-02-15

### Added

#### Core Editor
- Text editing powered by the ropey rope data structure for efficient handling of large files.
- Multi-tab interface with tab switching (Ctrl+Tab / Ctrl+Shift+Tab) and close (Ctrl+W).
- Session restore: reopen previously open files on startup.
- Undo/Redo with persistent history that survives application restarts (backed by redb).
- Multi-cursor editing: Ctrl+Click to add cursors, Alt+Shift+Arrow to add cursors above/below, Alt+Shift+Period to select next occurrence of the current word.
- Custom editor widget rendering with egui primitives (not the built-in TextEdit).

#### Syntax Highlighting
- Syntax highlighting powered by syntect with support for 78+ languages.
- Automatic language detection based on file extension.

#### Find and Replace
- Find/Replace dialog with regex support (Ctrl+F / Ctrl+H).
- Search across all open tabs.
- Go to Line dialog (Ctrl+G).

#### Bookmarks
- Toggle bookmarks on any line (Ctrl+F2).
- Navigate between bookmarks (F2 / Shift+F2).
- Clear all bookmarks.

#### Line Operations
- Sort lines ascending or descending.
- Remove duplicate lines.
- Remove empty lines.
- Move line up/down (Alt+Up / Alt+Down).
- Duplicate current line.
- Delete current line (Ctrl+D).
- Increase/Decrease indent (Tab / Shift+Tab).

#### Case Conversion
- Convert selection to UPPERCASE.
- Convert selection to lowercase.
- Convert selection to Title Case.

#### File Handling
- New, Open, Save, Save As file operations.
- Automatic encoding detection on file open (chardetng).
- Encoding support: UTF-8, UTF-8 with BOM, UTF-16 LE, UTF-16 BE, ASCII.
- Line ending conversion: LF (Unix), CRLF (Windows), CR (classic Mac).
- Live file monitoring (tail -f mode) for watching log files.
- Auto-save for file-backed documents with configurable interval.
- Send files to the recycle bin / trash.

#### View and Display
- Customizable themes: built-in Dark, Light, and Wacky themes, plus custom themes via JSON.
- System theme mode: automatically follow OS dark/light preference.
- Zoom in/out/reset (Ctrl++ / Ctrl+- / Ctrl+0) with range 50% to 1500%.
- Word wrap toggle.
- Special character visualization (whitespace, line endings).
- Line number gutter with change tracking (orange for unsaved, green for saved edits).
- Show full file path in title bar (toggleable).
- Status bar displaying cursor position, encoding, line ending, indent style, character count, file size, zoom level, and last saved time.

#### Configuration
- JSON-based configuration file (rust-pad.json) next to the executable.
- All settings adjustable via the Settings/Preferences dialog.
- Configurable: theme, zoom, word wrap, special chars, line numbers, session restore, font size, default extension, working folder, auto-save.
- Custom theme definitions with full color control for editor and UI elements.
- Built-in themes are always available and re-added if removed from config.

#### Platform and CLI
- Cross-platform support: Windows, macOS, Linux.
- CLI: open files from the command line.
- CLI: `--new-file` flag to create a new tab with given text.
- Custom application icon.
- Native file dialogs via rfd.
- System clipboard integration via arboard.

#### Architecture
- Workspace organized into five crates: rust-pad (binary), rust-pad-core, rust-pad-ui, rust-pad-config, rust-pad-mod-history.
- Core crate is GUI-independent for testability.
- Structured logging with tracing and tracing-subscriber.