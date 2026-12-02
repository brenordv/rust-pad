<p align="center">
  <img src="assets/logo.png" alt="rust-pad logo" width="256" />
</p>
<h1 align="center">rust-pad</h1>
<p align="center">
  A cross-platform notepad application built using Rust, and inspired on Notepad++
</p>

---
[![Release](https://github.com/brenordv/rust-pad/actions/workflows/release.yml/badge.svg)](https://github.com/brenordv/rust-pad/actions/workflows/release.yml)
[![vet OSS Components](https://github.com/brenordv/rust-pad/actions/workflows/vet.yml/badge.svg)](https://github.com/brenordv/rust-pad/actions/workflows/vet.yml)
[![Quality Gate Status](https://sonarcloud.io/api/project_badges/measure?project=brenordv_rust-pad&metric=alert_status)](https://sonarcloud.io/summary/new_code?id=brenordv_rust-pad)
[![Reliability Rating](https://sonarcloud.io/api/project_badges/measure?project=brenordv_rust-pad&metric=reliability_rating)](https://sonarcloud.io/summary/new_code?id=brenordv_rust-pad)
[![Security Rating](https://sonarcloud.io/api/project_badges/measure?project=brenordv_rust-pad&metric=security_rating)](https://sonarcloud.io/summary/new_code?id=brenordv_rust-pad)
[![Maintainability Rating](https://sonarcloud.io/api/project_badges/measure?project=brenordv_rust-pad&metric=sqale_rating)](https://sonarcloud.io/summary/new_code?id=brenordv_rust-pad)
[![Bugs](https://sonarcloud.io/api/project_badges/measure?project=brenordv_rust-pad&metric=bugs)](https://sonarcloud.io/summary/new_code?id=brenordv_rust-pad)
[![Vulnerabilities](https://sonarcloud.io/api/project_badges/measure?project=brenordv_rust-pad&metric=vulnerabilities)](https://sonarcloud.io/summary/new_code?id=brenordv_rust-pad)
[![Technical Debt](https://sonarcloud.io/api/project_badges/measure?project=brenordv_rust-pad&metric=sqale_index)](https://sonarcloud.io/summary/new_code?id=brenordv_rust-pad)
[![Code Smells](https://sonarcloud.io/api/project_badges/measure?project=brenordv_rust-pad&metric=code_smells)](https://sonarcloud.io/summary/new_code?id=brenordv_rust-pad)
[![Coverage](https://sonarcloud.io/api/project_badges/measure?project=brenordv_rust-pad&metric=coverage)](https://sonarcloud.io/summary/new_code?id=brenordv_rust-pad)
[![Duplicated Lines (%)](https://sonarcloud.io/api/project_badges/measure?project=brenordv_rust-pad&metric=duplicated_lines_density)](https://sonarcloud.io/summary/new_code?id=brenordv_rust-pad)
[![Lines of Code](https://sonarcloud.io/api/project_badges/measure?project=brenordv_rust-pad&metric=ncloc)](https://sonarcloud.io/summary/new_code?id=brenordv_rust-pad)
---

## Demo

[![Watch the demo](https://img.youtube.com/vi/YiH3Qj-Bljc/maxresdefault.jpg)](https://youtu.be/YiH3Qj-Bljc)

The app has even more features. :) 


## Motivation
I absolutely love Notepad++, so whenever I consider moving away from Windows, I end up looking for a way to run it on Linux.
Since I prefer native applications, I decided to take the longer route and write my own text editor in Rust.
This isn’t a port of Notepad++, and it doesn’t include all of its features, nor am I trying to compete with it.
Instead, my goal is to build a cross-platform Notepad-like editor with a few neat features, one that stays as
simple, stable, and fast as possible.

## Features

### Editing
- **Multi-tab interface** with session restore (reopen files from the last session, each back at the scroll position and cursor where you left it) and horizontal tab scrolling when tabs overflow; closing the window asks before dropping unsaved changes the next start wouldn't bring back (some ways of quitting don't ask; see [Platform differences](#platform-differences))
- **Find/Replace** with regex support and search across the current tab, all open tabs, or a folder on disk. It opens as a separate, draggable window that you can move anywhere, including outside the main window (on platforms without multi-window support it falls back to an in-app dialog). Non-modal, so editing stays enabled; it auto-focuses the find field on open, pre-fills it with the current single-line selection, scrolls the viewport to the active match, and offers a session search-history dropdown. Enter or `F3` jumps to the next match and `Shift+F3` to the previous, so you can cycle through occurrences from the keyboard
- **Find All results panel**: the **Find All** button lists every match in a panel above the status bar. The Scope selector chooses the current tab, all open tabs, or a folder; in the Folder scope a **Choose Folder...** button picks the folder to search. Each result shows `location:line  text`; double-click a result to jump to it, opening the file first for folder matches. When a folder search hits a limit, the panel reports how many results were truncated and how many files were skipped
- **Search in Folder**: search the contents of every text file under a folder without opening them. Right-click a folder (or the workspace root) in the sidebar, or a file tab, and choose "Search in Folder..."; or select the Folder scope in Find/Replace. The search runs off the UI thread, skips binary and oversized files and VCS metadata (`.git`, `.hg`, `.svn`), stays within the chosen folder (symlinks and junctions pointing outside it are not followed), and is bounded so a huge tree cannot hang the app
- **Multi-cursor editing**: `Alt+Click` to add a cursor at the click (`Option+Click` on macOS), `Alt+Shift+Arrow` to add the cursors above/below (with shrink support), `Alt+Shift+Period` to select next occurrence
- **Undo/Redo** with persistent history (survives application restart)
- **Auto-indent**: pressing Enter inherits the leading whitespace from the current line
- **Bracket matching**: highlights matching `()`, `[]`, `{}` pairs when the cursor is adjacent to a bracket
- **Bookmarks**: toggle (`Ctrl+F2`), navigate (`F2 / Shift+F2`), clear all. Bookmarked lines display a blue circle indicator in the gutter
- **Context menu**: right-click for clipboard actions, selection operations, case conversion, and line operations scoped to selection or entire document. With Clickable links on, a right-click on a link also offers Open Link and Copy Link at the top
- **Syntax highlighting** (via syntect) with a per-theme color scheme; see the `syntax_theme` setting below
- **Go to Line** dialog (`Ctrl+G`)
- **Clickable links** (off by default; turn on in Settings → Editor): `http://` and `https://` links are underlined in the theme's link color, and `Ctrl+Click` (`Cmd+Click` on macOS) opens one in the system's default app for it. Holding `Ctrl` (`Cmd` on macOS) over a link shows the pointing-hand cursor, and a right-click on a link offers Open Link and Copy Link. A plain click still places the caret

### Tab Management
- **Pin tabs**: right-click → "Pin Tab" to anchor important tabs to the left of the bar (marked with a pin icon). Pinned tabs are skipped by bulk close operations
- **Tab coloring**: right-click → "Set Tab Color" to assign one of 9 accent colors (Red, Orange, Yellow, Green, Cyan, Blue, Purple, Pink, Gray) for visual grouping. Persisted across restarts
- **Drag-and-drop reordering**: click and drag any tab horizontally to reorder it. A vertical accent indicator shows the drop target. `Escape` cancels an in-progress drag. Drags are clamped to the pinned/unpinned section
- **Bulk close operations**: "Close Unchanged Tabs", "Close Others", and "Close All" available from the File menu and tab context menu. All bulk operations skip pinned tabs and prompt for unsaved changes
- **Move to other pane**: right-click any tab to move it to the other pane while split view is active
- **Split from a tab**: right-click a tab and choose "Split Vertically" or "Split Horizontally" to move that file into a new pane (shown when more than one tab is open)
- **Search a tab's folder**: right-click a tab and choose "Search in Containing Folder..." to run a folder search over that file's directory

### Line Operations
- Sort lines ascending/descending
- Remove duplicate lines
- Remove empty lines
- Move line up/down (Alt+Up / Alt+Down)
- Duplicate line (`Ctrl+D`)
- Increase/Decrease indent (Tab / Shift+Tab): applies to every line covered by a multi-line selection and keeps the selection
- **Join Lines**: collapse the selected lines into one, with exactly one space at each junction (whitespace at the joins is stripped)
- **Trim Whitespace**: trim trailing, leading, or both from every line in the selection (or the current line when there is no selection)

### Selection
- **Invert Selection**: toggles selection (no selection -> select all, full selection -> clear, partial -> invert to unselected regions)

### Case Conversion
- UPPERCASE
- lowercase
- Title Case
- Cycle the selection's case with `Ctrl+Shift+U` (UPPERCASE / lowercase / Title Case)

### Workspace Sidebar
- **Named workspaces** (`Ctrl+B` to toggle the sidebar): group project folders into named workspaces that persist across restarts in a dedicated database (`rust-pad-workspaces.redb`). Create, rename, switch, and delete workspaces
- **Folder management**: add folders via the menu or the sidebar; exact duplicates are rejected, while overlapping (parent/child) folders are allowed. Remove folders without deleting them from disk
- **Hide Sidebar** (in the sidebar header's overflow menu) collapses the panel without closing the workspace (reopen with `Ctrl+B` or the Workspace menu)
- **Selection and keyboard navigation**: single click selects a row and hands the keyboard to the tree (the editor caret hides, so `Enter` and arrows drive the tree, not the file), double click opens it; with the tree engaged, arrow keys move/expand/collapse, `Enter` opens, and `F2` renames. Click back into the editor to resume typing
- **Context-menu utilities**: Copy Path (Name / Full Path / Relative Path), Copy Contents for files, Open in File Explorer and Reload from Disk for folders
- **File tree**: collapsible, lazy-loaded folder tree (directories before files, sorted case-insensitively, large directories capped at 10,000 entries). Optionally include hidden folders
- **File operations from the sidebar**: double-click to open; right-click for New File, New Folder, Rename, and Delete (send to trash), with inline naming fields
- **Drag-and-drop folders**: drop folders onto the window to add them to the active workspace (a workspace is created automatically if none exists)
- **Real-time monitoring**: workspace directories are watched (via `notify`, 500ms debounce) and the tree updates incrementally without full re-scans
- **Inaccessible folders** (unmounted drives, deleted directories) are shown with a warning icon and "(unavailable)" label instead of crashing

### Diagnostics
- **Problems panel** (Help → Problems): lists application errors and warnings (newest first) in a crash-safe database (`rust-pad-problems.redb`) that survives unexpected termination. Mark entries read, copy a message, or clear the log. The Help menu shows a dot when there are unread entries, and the activity bar's Problems item carries an unread-count badge. Captured failures include file open, auto-save, live reload, print/export, encoding, reload-from-disk, recovery, database open, session restore, and CLI open. Uncaught panics are also recorded via a custom panic hook so crash info survives a restart

### File Handling
- **Recent files**: quick reopen from the File > Open Recent submenu (configurable max count and cleanup strategy)
- **Live file monitoring** (`tail -f mode`): auto-refresh when file changes on disk
- **External change detection**: for any open document (not just live-monitored ones), a modification on disk prompts a dialog to reload or keep your version. Its buttons take clicks only, since it can open while you type. From the keyboard, Ctrl+S keeps your version and saves it, noted in Help > Problems, and Ctrl+W closes the tab
- **Deleted file detection**: when an open file is deleted, moved or renamed outside rust-pad (its path stays empty for 3 seconds), the File Not Found on Disk prompt asks whether to keep or discard it. Keep writes the tab's text back as a new file, but never over a file that came back, through a link, or into a folder that is gone (Save As saves it elsewhere). On Linux and macOS the new file gets the permissions rust-pad last saw on the deleted one (when it opened, reloaded or saved it, or you chose Keep My Version), less what the umask removes, or is readable only by you when none are on record. Discard closes the tab, asking first when it has unsaved changes. From the keyboard, Ctrl+S keeps it and Ctrl+W discards it; other keys don't answer the prompt, since it can open while you type. If the file comes back, the prompt closes on its own. Live-monitored tabs aren't asked. On Linux, a network share that isn't mounted can leave its mount point as an empty local folder, and Keep then writes the file there, where the share hides it once it is mounted again
- **Auto-save** for file-backed documents (configurable interval). It writes only into files still on disk, so it never brings back a file that was deleted
- **Saves write in place** (known limits): a save writes over the file at the tab's path and follows a symlink there, so the file keeps its owner, permissions, hard links and attributes. In a folder another account on the same computer can write to, that account could swap the file for a link or a file of its own before you save, and the save would write your text into it. Keep private files in folders only you can write to. If a save fails partway (a full disk, a dropped network share), the file on disk can be left cut short. The tab keeps your text and a failed save never marks it saved, so save again once the cause is fixed
- **Async file I/O**: file dialogs, reads, and writes run on background threads with a status bar spinner, so the UI stays responsive
- **File size validation**: configurable size limit (default 512 MB) prevents out-of-memory crashes from opening very large files. Applied to all open paths (dialogs, recent files, CLI, session restore, live monitoring)
- **UTF-16 odd-byte validation**: truncated or malformed UTF-16 files are rejected with a clear error instead of silently dropping the last byte
- **Encoding support**: UTF-8, UTF-8 with BOM, UTF-16 LE, UTF-16 BE, ASCII
- **Line ending conversion**: LF (Unix), CRLF (Windows), CR (classic Mac)
- **Default line ending** for new documents: System (OS default), Unix (LF), or Windows (CRLF), set in Settings → Editor. Files opened from disk keep their detected line ending
- **Indent style**: spaces (2/4/8) or tabs, with auto-detection
- **Reload from Disk**: discard unsaved changes and reload the file from its on-disk state (with confirmation when modified)
- **Save a Copy As...**: save the current document to a different path without changing the active file's path or modified state
- **Print** (`Ctrl+P`): renders the active document to a temporary PDF and opens it in the system's default PDF viewer for printing
- **Export as PDF...**: writes the rendered PDF to a user-chosen path. A4 portrait, monospace (DejaVu Sans Mono, bundled), header with filename + path + timestamp, footer with `Page N of M`, optional line-number gutter. Runs on a dedicated background worker thread; the menu entries gate on in-flight state to prevent duplicate jobs. Stale temp PDFs older than 24 hours are cleaned up on startup
- **Drag and drop to open**: drop one or more files onto the editor window to open them (a translucent "Drop file(s) to open" overlay appears while hovering; duplicates switch to the existing tab)
- **Move to Recycle Bin** support via the `trash` crate. Deleting an open file or folder from the workspace sidebar closes the tabs on it; the delete is refused while one of those tabs has unsaved changes or another prompt or file dialog is open

### View
- **Customizable themes**: four 3.0 themes (Aurora Dark, Aurora Light, Graphite Dark, Graphite Light) plus the legacy Dark, Light, Dusk (a low-glare light theme), and Wacky themes, and custom themes via JSON. The `System` mode resolves to Aurora and follows the OS light/dark setting live
- **Activity bar**: vertical icon bar on the left edge with Workspace Explorer, Find & Replace, Problems (with unread badge), and Preferences
- **Breadcrumb strip** above the editor showing the active file's workspace-relative path (toggle via View → Show Breadcrumb)
- **Window geometry persistence**: size, position, and maximized state are restored on launch, with off-screen correction
- **Settings dialog** with six tabs: General, Editor, File Dialogs, Auto-Save, History, Workspace
- **Status bar** displaying: cursor position, encoding, line ending, indent style, character count, file size, zoom level, last saved time, and PDF generation indicator
- **Split view**: divide the editor into two panes with a draggable divider, vertically (`Ctrl+Alt+V`) or horizontally (`Ctrl+Alt+H`), or from a tab's right-click menu. Each pane has its own tab strip and active tab. Double-click the divider to reset to 50/50. A 1px accent border highlights the focused pane. Layout (orientation, divider ratio, per-pane tab assignment, focused pane) is persisted across restarts. Use **View → Remove Split** to collapse back to a single pane
- **Synchronized scrolling** (`Ctrl+Alt+S`): mirror user-initiated scroll deltas between panes for side-by-side diffing. Programmatic jumps (Go to Line, Find/Replace, bookmarks) do not propagate. Configurable horizontal sync. Gated on split view being active
- **Word wrap** toggle. With wrap on, arrow Up/Down moves one *visual* (wrapped) line at a time with a sticky column, rather than skipping whole logical lines
- **Special character visualization** (whitespace, line endings)
- **Line number gutter** with change tracking (orange = unsaved changes, green = saved changes) and bookmark indicators
- **Zoom**: in (`Ctrl++`), out (`Ctrl+-`), reset (`Ctrl+0`): range 50% to 1500%

### Platform & CLI
- **Cross-platform**: Windows, macOS, Linux; where they behave differently is listed under [Platform differences](#platform-differences)
- **Bundled fonts**: IBM Plex Sans (UI) and JetBrains Mono (editor) are compiled in, so the app looks the same on every platform; DejaVu Sans Mono is bundled for PDF export. All licenses in `THIRD_PARTY_LICENSES.md` and under Help → About → Third-Party Notices
- **CLI support**: open files from the command line, `--new-file` flag to create a tab with given text
- **Portable mode** (`--portable` flag): store all config and data next to the executable for USB/portable installs
- **Single instance** (optional, off by default): files opened while rust-pad is running go to the open window instead of a new one; see [Single instance](#single-instance)
- **Platform-standard directories**: config and data stored in OS-standard locations (`%APPDATA%`, `~/.config`, `~/Library/Application Support`) with automatic migration from older versions
- **Security hardening**: data directories (0700) and history/session database files (0600) use restrictive permissions on Unix; bounded bincode deserialization (50 MB per edit group, 1 KB metadata, 10 MB session) prevents OOM from corrupted redb databases. Corrupted records are skipped with a warning instead of blocking startup
- **Reproducible builds**: Rust toolchain pinned via `rust-toolchain.toml` (1.99 + `rustfmt`/`clippy`); all third-party GitHub Actions in CI/release/SonarCloud workflows pinned to full commit SHAs
- **Release integrity**: SHA256 checksums (`SHA256SUMS.txt`) published alongside release binaries for download verification
- **Custom application icon**

---

## Keyboard Shortcuts

### File Operations

| Shortcut     | Action            |
|--------------|-------------------|
| Ctrl+N       | New tab           |
| Ctrl+O       | Open file         |
| Ctrl+S       | Save              |
| Ctrl+Shift+S | Save As           |
| Ctrl+P       | Print (PDF)       |
| Ctrl+W       | Close tab         |

### Editing

| Shortcut  | Action                 |
|-----------|------------------------|
| Ctrl+Z    | Undo                   |
| Ctrl+Y    | Redo                   |
| Ctrl+X    | Cut                    |
| Ctrl+C    | Copy                   |
| Ctrl+V    | Paste                  |
| Ctrl+A    | Select all             |
| Ctrl+D    | Duplicate current line |
| Ctrl+Shift+U | Cycle case of selection (UPPER / lower / Title) |
| Tab       | Increase indent        |
| Shift+Tab | Decrease indent        |
| Ctrl+Click | Open the underlined link under the pointer (Settings → Editor → Clickable links) |

### Navigation & Search

| Shortcut | Action            |
|----------|-------------------|
| Ctrl+F   | Open Find/Replace |
| Ctrl+H   | Open Find/Replace |
| F3       | Find next (repeats the last search; no need to open Find & Replace)     |
| Shift+F3 | Find previous (repeats the last search; no need to open Find & Replace) |
| Ctrl+G   | Go to Line        |
| Ctrl+F2  | Toggle bookmark   |
| F2       | Next bookmark     |
| Shift+F2 | Previous bookmark |

### Multi-Cursor

| Shortcut         | Action                       |
|------------------|------------------------------|
| Alt+Click        | Add a cursor at the click    |
| Alt+Shift+Up     | Add cursor above             |
| Alt+Shift+Down   | Add cursor below             |
| Alt+Shift+Period | Select next occurrence       |
| Escape           | Clear secondary cursors      |

Edits made with multiple cursors undo and redo as a single step (Ctrl+Z / Ctrl+Y).

### Line Movement

| Shortcut | Action         |
|----------|----------------|
| Alt+Up   | Move line up   |
| Alt+Down | Move line down |

### Tabs

| Shortcut       | Action       |
|----------------|--------------|
| Ctrl+Tab       | Next tab     |
| Ctrl+Shift+Tab | Previous tab |

### Workspace

| Shortcut | Action                    |
|----------|---------------------------|
| Ctrl+B   | Toggle workspace sidebar  |

### View

| Shortcut   | Action                  |
|------------|-------------------------|
| Ctrl+Alt+V | Split vertically        |
| Ctrl+Alt+H | Split horizontally      |
| Ctrl+Alt+S | Synchronized scrolling  |

### Zoom

| Shortcut | Action     |
|----------|------------|
| Ctrl++   | Zoom in    |
| Ctrl+-   | Zoom out   |
| Ctrl+0   | Reset zoom |

---

## Configuration

rust-pad stores its configuration in a `rust-pad.json` file in the platform-standard config directory:

| Platform | Config directory                          |
|----------|-------------------------------------------|
| Windows  | `%APPDATA%\rust-pad\`                     |
| macOS    | `~/Library/Application Support/rust-pad/` |
| Linux    | `~/.config/rust-pad/`                     |

Data files (`history.redb`, `rust-pad-session.redb`, `rust-pad-workspaces.redb`, `rust-pad-problems.redb`, `rust-pad-view-state.redb`) are stored in the platform-standard data directory (same as config on Windows/macOS; `~/.local/share/rust-pad/` on Linux).

When running with `--portable`, all files are stored next to the executable instead. See the [Environment Variables](#environment-variables) section below for variables that override these locations.

The config file is created automatically on the first launch with default values. If upgrading from an older version that stored files next to the executable, they are automatically migrated (copied) to the new location.

> **Note (upgrading from 1.x to 2.0.0):** the session store schema gained pin and color metadata, which is a breaking change to the bincode format. On the first launch after upgrading to v2.0.0, the previous session file will fail to deserialize, and the app will start with a fresh, empty session (a warning is logged). Open files will not be reopened automatically that one time. From v2.0.0 onward, the new fields are persisted and restored normally.

### Environment Variables

| Variable            | Description                                                                                                          |
|---------------------|----------------------------------------------------------------------------------------------------------------------|
| `RUST_PAD_DATA_DIR` | Overrides the history data directory location. Takes precedence over the platform-standard data directory and `--portable` mode. |

### Configuration Fields

| Field                     | Type   | Default                       | Description                                                                                                           |
|---------------------------|--------|-------------------------------|-----------------------------------------------------------------------------------------------------------------------|
| `auto_save_enabled`       | bool   | `false`                       | Enable periodic auto-save for file-backed documents.                                                                  |
| `auto_save_interval_secs` | int    | `30`                          | Seconds between auto-saves (minimum 5).                                                                               |
| `clickable_links`         | bool   | `false`                       | Underline `http://` and `https://` links in the editor, open one with Ctrl+Click, Cmd+Click on macOS, and offer Open Link and Copy Link when one is right-clicked (Settings → Editor). |
| `current_theme`           | string | `"System"`                    | Active theme name. `"System"` follows the OS dark/light preference (resolving to Aurora Dark/Light). Can be any built-in or custom theme name. |
| `current_zoom_level`      | float  | `1.0`                         | Current zoom multiplier (0.5 to `max_zoom_level`).                                                                    |
| `default_extension`       | string | `""`                          | Default file extension for new untitled tabs (e.g. `"txt"`, `"md"`). Empty means none.                                |
| `default_line_ending`     | string | `"system"`                    | Line ending for new documents: `"system"` (OS default), `"lf"` (Unix), or `"crlf"` (Windows). Loaded files keep their detected ending. |
| `default_work_folder`     | string | `""`                          | Default starting folder for file dialogs. Empty uses the user's home directory.                                       |
| `font_size`               | float  | `16.0`                        | Base font size in points (6.0 to 72.0).                                                                               |
| `last_used_folder`        | string | `""`                          | Persisted last folder from open/save dialogs (managed automatically).                                                 |
| `max_file_size_mb`        | int    | `512`                         | Maximum file size in MB to open (0 = no limit, 1 to 10240).                                                           |
| `max_zoom_level`          | float  | `15.0`                        | Maximum allowed zoom level (minimum 1.0). Note: Values over 15 will start to degrade performance.                     |
| `print_show_line_numbers` | bool   | `true`                        | Show the line-number gutter in PDFs generated by Print and Export as PDF.                                             |
| `recent_files_cleanup`    | string | `"OnStartup"`                 | When to remove non-existent files: `"OnStartup"`, `"OnMenuOpen"`, or `"Both"`.                                        |
| `recent_files_enabled`    | bool   | `true`                        | Enable the recent files feature.                                                                                      |
| `recent_files_max_count`  | int    | `10`                          | Maximum number of recent files to remember (1 to 50).                                                                 |
| `recent_files`            | array  | `[]`                          | Most-recently-opened file paths (managed automatically).                                                              |
| `remember_last_folder`    | bool   | `true`                        | Remember the last folder used in open/save dialogs.                                                                   |
| `restore_open_files`      | bool   | `true`                        | Reopen files from the previous session on startup.                                                                    |
| `session_content_max_kb`  | int    | `10240`                       | Maximum KB of unsaved content to persist per tab (0 = unlimited). Tabs exceeding this are restored empty.             |
| `show_breadcrumb`         | bool   | `true`                        | Show the breadcrumb strip above the editor (View → Show Breadcrumb).                                                  |
| `show_full_path_in_title` | bool   | `true`                        | Show the full file path in the window title bar.                                                                      |
| `show_hidden_files`       | bool   | `false`                       | Show hidden files/folders (names starting with `.`, and on Windows files with the Hidden attribute) in the workspace tree. |
| `show_line_numbers`       | bool   | `true`                        | Display the line number gutter.                                                                                       |
| `show_special_chars`      | bool   | `false`                       | Show whitespace and line-ending markers.                                                                              |
| `single_instance`         | bool   | `false`                       | Hand files and `--new-file` text from new launches to the running window (Settings → General). Ignored in portable mode. |
| `sync_scroll_enabled`     | bool   | `false`                       | Mirror user-initiated scroll deltas between split-view panes.                                                         |
| `sync_scroll_horizontal`  | bool   | `true`                        | Mirror horizontal scrolling in addition to vertical when synchronized scrolling is enabled.                           |
| `themes`                  | array  | (the 8 built-in themes)       | Array of theme definitions (Aurora Dark/Light, Graphite Dark/Light, Dark, Light, Dusk, Wacky). See below.             |
| `window_geometry`         | object | (unset)                       | Last window size, position, and maximized state (managed automatically).                                              |
| `word_wrap`               | bool   | `false`                       | Whether long lines wrap at the view edge.                                                                             |
| `workspace_sidebar_visible` | bool | `false`                       | Whether the workspace sidebar is shown on startup (restored from the last session).                                  |
| `workspace_sidebar_width` | float  | `250.0`                       | Workspace sidebar width in pixels (resizable 150–500).                                                                |

### Custom Themes

Themes are defined as JSON objects within the `themes` array. Each theme has a `name` and color definitions for the editor and UI elements. Since 3.0 a theme can also define window-chrome colors (`chrome`) and a `chrome_style`; themes without a `chrome` block (like the legacy built-ins) render with the classic egui look. Built-in themes are re-added automatically if removed from the config file, with one exception: a deleted `Wacky` stays deleted.

#### Syntax Theme

Each theme includes a `syntax_theme` field that controls the color scheme used for **syntax highlighting** (keywords, strings, comments, types, etc.). This is separate from the editor/UI colors which control backgrounds, gutters, and scrollbars.

The value must be one of the theme names bundled with [syntect](https://github.com/trishume/syntect). The default themes are:

| Value                    | Style                                                                    |
|--------------------------|--------------------------------------------------------------------------|
| `"InspiredGitHub"`       | Light palette based on GitHub's code rendering (default for Light theme) |
| `"Solarized (dark)"`     | Ethan Schoonover's Solarized dark                                        |
| `"Solarized (light)"`    | Ethan Schoonover's Solarized light                                       |
| `"base16-eighties.dark"` | Warm, muted dark palette (default for Dark theme)                        |
| `"base16-mocha.dark"`    | Soft brown-tinted dark palette                                           |
| `"base16-ocean.dark"`    | Cool blue-tinted dark palette                                            |
| `"base16-ocean.light"`   | Cool blue-tinted light palette                                           |

Only the bundled themes listed above are available. Loading custom `.tmTheme` files is not currently supported.

#### Theme Colors

Theme colors are specified as hex strings (`"#RRGGBB"` or `"#RRGGBBAA"`) and cover:

- **Editor colors**: background, text, cursor, selection, line numbers, line number background, current line highlight, modified/saved line indicators, gutter separator, scrollbar (track, thumb idle/hover/active), occurrence highlight, matching bracket highlight, special character color, and an optional link color (`link_color`)
- **UI colors**: inherited from egui's built-in visuals, overridden per-theme

`link_color` is the underline color for clickable links. It's optional: a theme that leaves it out underlines links in its `ui` `accent_color` if it has a `chrome` block, and in `#4285F4` if it doesn't.

Example custom theme entry:

```json
{
  "name": "My Theme",
  "editor": {
    "bg_color": "#1E1E1E",
    "current_line_highlight": "#2D2D2D",
    "cursor_color": "#FFFFFF",
    "gutter_separator_color": "#3C3C3C",
    "line_number_bg": "#252525",
    "line_number_color": "#787878",
    "matching_bracket_color": "#B4A03C5A",
    "modified_line_color": "#E6961E",
    "occurrence_highlight_color": "#64643250",
    "saved_line_color": "#50B450",
    "scrollbar_thumb_active": "#8C8C8C",
    "scrollbar_thumb_hover": "#6E6E6E",
    "scrollbar_thumb_idle": "#505050",
    "scrollbar_track_color": "#232323",
    "selection_color": "#326EC864",
    "special_char_color": "#646464B4",
    "text_color": "#D4D4D4"
  }
}
```

## Installation

### Download from Releases

Pre-built binaries are available on the [Releases](https://github.com/brenordv/rust-pad/releases) page for Windows, macOS, and Linux.

1. Download the archive for your platform.
2. Extract it.
3. Run the `rust-pad` executable.

### Build from Source

Requirements:
- [Rust](https://www.rust-lang.org/tools/install) (stable toolchain)
- **Linux only**: a C compiler and system development libraries:
  ```bash
  # Debian/Ubuntu
  sudo apt-get install -y build-essential libxcb-render0-dev libxcb-shape0-dev \
    libxcb-xfixes0-dev libxkbcommon-dev libssl-dev libgtk-3-dev
  ```

```bash
git clone https://github.com/brenordv/rust-pad.git
cd rust-pad
cargo build --release
```

The binary will be at `target/release/rust-pad` (or `rust-pad.exe` on Windows).

### CLI Usage

```bash
# Open files directly
rust-pad file1.txt file2.rs

# Create a new tab with initial text
rust-pad --new-file "Hello, world!"

# Portable mode: store config and data next to the executable
rust-pad --portable
```

### Single instance

Turn on **Settings → General → Open files from new launches in this window** and rust-pad stays in one
window: launching it again, from a terminal (`rust-pad notes.txt`, `rust-pad --new-file "text"`) or with
"Open with" in the file manager, opens the files in the running window and brings it forward. The launch
exits without opening a window of its own. It is off by default.

It works only with the standard data folder, never in portable mode: the launch hands its files over
through a small inbox in the data folder, and only the standard folder is known to belong to you alone.
With `--portable` the setting has no effect and every launch opens its own window.

Limits:
- Whether "Open with" reaches the running window, and whether the window comes forward, depends on the
  platform; see [Platform differences](#platform-differences).
- If the running window closes or crashes just after it took a launch, that launch's files aren't
  opened. How many were lost shows up in Help → Problems: right away for a window that closed, and in the
  next window that opens new launches after a crash.
- When the running window doesn't answer, a launch waits up to 5 seconds and then opens its own window.
- With two windows open, each window saves only the settings it changed, this one included; when both
  change the same setting, the later save wins.

A second window, for example one opened while the setting was off, can't keep its unsaved tabs for the
next start, because the first window holds the session data. When it closes, it asks about each of them.

## Platform differences

rust-pad works the same on Windows, macOS and Linux except where this table says otherwise. Most of
these come from the operating system rather than from rust-pad. Config and data folders differ by
platform too; see [Configuration](#configuration).

|                                       | Windows                                        | macOS                                                              | Linux                                       |
|---------------------------------------|------------------------------------------------|--------------------------------------------------------------------|---------------------------------------------|
| Keyboard shortcuts                    | Ctrl, as listed                                | Ctrl or Cmd                                                        | Ctrl, as listed                             |
| Adding a cursor with the mouse        | Alt+Click                                      | Option+Click                                                       | Alt+Click, unless the desktop moves windows with Alt and the mouse |
| Quitting with unsaved changes         | Closing the window asks                        | Closing the window asks; quitting from the app menu (Cmd+Q) or the Dock doesn't | Closing the window asks          |
| Single instance: "Open with"          | Opens in the running window                    | Finder's "Open With" doesn't reach the running window              | Opens in the running window                 |
| Single instance: window comes forward | Yes, unless Windows refuses focus; then the taskbar button flashes | Yes                                            | Yes, except under Wayland                   |
| Folder watch limit                    | None                                           | Hundreds of separate folders                                       | Set by `fs.inotify.max_user_watches`        |
| Hidden files in the sidebar           | Names starting with `.`, and files with the Hidden attribute | Names starting with `.`                              | Names starting with `.`                     |
| "Saved:" time in the status bar       | Follows the Windows time format                | 12-hour unless `AppleICUForce24HourTime` is 1                      | 12-hour for `en_US` locales, 24-hour for any other |
| "System" line ending for new tabs     | CRLF                                           | LF                                                                 | LF                                          |
| Data folder and file permissions      | Not changed by rust-pad                        | Owner only: folders 0700, config and database files 0600           | Owner only, as on macOS                     |

Keyboard shortcuts: on macOS, Cmd works in place of Ctrl in every key combination the
[shortcut tables](#keyboard-shortcuts) list, except where macOS takes the combination first. Cmd+Tab
switches apps, so use Ctrl+Tab for the next tab. On macOS a link opens with Cmd+Click, and holding Cmd
over a link shows the pointing-hand cursor.

Adding a cursor: on Linux, a desktop set to move windows with Alt and the mouse may take Alt+Click;
change that setting or use Alt+Shift+Up/Down.

Quitting: when rust-pad closes without asking, the changes the next start can't bring back, such as
unsaved edits to a file you opened, are lost, and Help → Problems names up to five of the affected tabs. Logging off or shutting down doesn't ask on any platform.

Single instance: launching rust-pad from a terminal hands its files to the running window on every
platform, macOS included.

Folder watch limit: when a workspace folder can't be watched, Help → Problems names it, and the sidebar
won't show changes made in it until you use Reload from disk on the folder. On Linux, raise
`fs.inotify.max_user_watches`. On macOS the limit is the open-file limit divided by 12, and a folder
inside another watched folder on the same disk doesn't count separately; rust-pad raises the open-file
limit at startup.

"Saved:" time: on Linux the locale is read from `LC_TIME`, then `LC_ALL`, then `LANG`.

## File Size Limits

By default, rust-pad refuses to open files larger than **512 MB** to prevent out-of-memory crashes. This limit is configurable via the `max_file_size_mb` setting (0 = no limit, max 10240 MB) or through the Settings dialog under the History tab.

Internally, rust-pad uses the **ropey** crate, which stores text in a B-tree of small chunks. This data structure provides:

- **O(log n)** random access to any character or line
- **O(log n)** insertions and deletions at any position
- **O(n)** memory usage where n is the text size

The practical limit beyond the configured cap is system memory. The rope data structure is far more efficient than a flat string buffer for large files, since edits do not require copying the entire document.

---

## Planned Features

The following features are planned for future releases, inspired by Notepad++ functionality:

### Editor
- [ ] Code folding (collapse/expand blocks by language rules)
- [ ] Auto-completion (keyword and word suggestions)
- [ ] Column editor (insert text/numbers into column selections)
- [ ] Smart backspace (remove full indent level)
- [ ] Edge/ruler line at a configurable column

### View
- [ ] Document map (minimap overview of the file)
- [ ] Function list panel (outline of functions/methods)
- [ ] Distraction-free mode (full-screen, no UI chrome)
- [ ] Always on top mode
- [ ] Hide lines (temporarily collapse lines without deleting)

### File
- [ ] Open containing folder for the active tab / open in terminal (folders in the workspace tree already offer "Open in File Explorer")

### Macro Support
- [ ] Record/playback macros (capture sequences of edits)
- [ ] Save macros with names and hotkeys
- [ ] Run macro multiple times / until end of file

### Plugin System
- [ ] Plugin architecture for extending functionality
- [ ] User-defined language definitions

### Other
- [ ] Clipboard history panel
- [ ] Character panel (insert special characters)
- [ ] Date/time insertion
- [ ] Run external commands with file path placeholders
- [ ] Shortcut mapper (customizable keybindings)
- [ ] Right-to-left text support
- [ ] Import/export settings (kind of already supported)

---

## Dependency audit notes

The CI runs [`safedep/vet`](https://github.com/safedep/vet) on every pull request. As of release `2.0.0`, the report originally flagged ~54 transitive crates under the *Popularity*, *Maintenance*, and *Security Posture* policies. In v2.1, 53 of those warnings were eliminated by replacing `printpdf` with `pdf-writer` (see below).

| Direct dependency | Flagged transitive crates | Status                                         |
|-------------------|---------------------------|------------------------------------------------|
| `opener 0.8.5`    | 1 (`normpath`)            | On the latest version at the time of review    |

### Why `opener` is kept

`opener` is used (with the `reveal` feature) to open files in the system default app and to "show in folder/Finder/Explorer" from inside the editor. It pulls in exactly one flagged crate, `normpath`: a small, stable Windows-path helper from the `dunce` family with no RustSec advisory.

The obvious alternative, the [`open` crate](https://crates.io/crates/open), does **not** ship a reveal-in-file-manager equivalent. Re-implementing it cross-platform would mean writing the D-Bus dance against `org.freedesktop.portal.OpenURI` and `org.freedesktop.FileManager1` ourselves (which is exactly what `opener` already does), pulling in a D-Bus client crate (`zbus` and its own dependency tree), and still degrading to a "open the parent folder" fallback on minimal Linux desktops where no compliant file manager is installed. The cost-to-benefit ratio for chasing a single popularity warning on a stable helper crate does not justify the swap.

**Decision: keep `opener` and accept the single `normpath` warning.**

### Re-evaluation triggers

The decisions above should be revisited if any of the following occur:

- A new `opener` release drops `normpath`.
- Any of the currently flagged crates picks up an actual RustSec advisory or CVE.
- `vet` reports a *Vulnerability*, *Malware*, or *License* finding (currently all green).

---

## License

This project is licensed under the [GNU General Public License v3.0](LICENSE.md).