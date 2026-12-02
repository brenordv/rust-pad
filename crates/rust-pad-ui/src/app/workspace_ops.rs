/// Workspace lifecycle operations on the main App.
///
/// Handles creating, opening, closing, switching workspaces, and
/// adding/removing folders. Bridges the sidebar UI actions with the
/// persistence layer and filesystem watcher.
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use rust_pad_config::{WorkspaceEntry, WorkspaceStore};

use super::unwatched_folder::report_unwatched_folder;
use super::App;
use crate::workspace::scanner::scan_directory;
use crate::workspace::sidebar::SidebarAction;
use crate::workspace::tree::{FolderRoot, TreeEntry};
use crate::workspace::watcher::{FsEvent, WorkspaceWatcher};

/// Generates a unique filename or folder name within `parent` that avoids collisions.
///
/// Given a base name like "new_file.txt", returns "new_file.txt" if unused,
/// otherwise "new_file 2.txt", "new_file 3.txt", etc.
/// For directories (is_dir=true), appends " 2", " 3", etc. without extension logic.
pub(crate) fn generate_unique_name(parent: &Path, base: &str, is_dir: bool) -> String {
    if !parent.join(base).exists() {
        return base.to_string();
    }
    let (stem, ext) = if is_dir {
        (base, "")
    } else {
        match base.rsplit_once('.') {
            Some((s, e)) => (s, e),
            None => (base, ""),
        }
    };
    for i in 2u32.. {
        let candidate = if ext.is_empty() {
            format!("{stem} {i}")
        } else {
            format!("{stem} {i}.{ext}")
        };
        if !parent.join(&candidate).exists() {
            return candidate;
        }
    }
    base.to_string()
}

/// Generates a unique workspace name by checking existing names.
///
/// Returns "New Workspace" if unused, otherwise "New Workspace 2", "New Workspace 3", etc.
fn generate_workspace_name(existing: &[WorkspaceEntry]) -> String {
    let base = "New Workspace";
    let names: Vec<&str> = existing.iter().map(|e| e.name.as_str()).collect();

    if !names.contains(&base) {
        return base.to_string();
    }

    for i in 2u32.. {
        let candidate = format!("{base} {i}");
        if !names.contains(&candidate.as_str()) {
            return candidate;
        }
    }

    // Unreachable in practice: u32::MAX candidates
    base.to_string()
}

/// Scans all workspace folders and creates a watcher for them.
fn scan_workspace_folders(
    folders: &[String],
    show_hidden: bool,
) -> (Vec<FolderRoot>, Option<WorkspaceWatcher>) {
    let mut watcher = WorkspaceWatcher::new().ok();
    let mut tree = Vec::new();

    for folder_str in folders {
        let folder_path = PathBuf::from(folder_str);
        let entries = scan_dir_safe(&folder_path, show_hidden);
        try_watch_folder(&mut watcher, &folder_path);
        tree.push(FolderRoot {
            path: folder_path,
            entries,
            expanded: true,
        });
    }

    (tree, watcher)
}

/// Starts watching a folder if the watcher is available and the folder exists,
/// and reports a folder that can't be watched.
fn try_watch_folder(watcher: &mut Option<WorkspaceWatcher>, folder_path: &Path) {
    if let Some(ref mut w) = watcher {
        if folder_path.is_dir() {
            report_unwatched_folder(folder_path, w.watch(folder_path));
        }
    }
}

/// Advice to restart rust-pad after a workspace change couldn't be saved.
/// After its first I/O failure redb refuses every access until the database is
/// reopened, and a restart reopens it.
const RESTART_HINT: &str =
    "If this keeps happening, restart rust-pad to reopen the workspace database.";

/// Reports a workspace edit that wasn't saved: a structured warning with the
/// error chain, and `message` followed by `error` in Help > Problems.
///
/// The cause goes last because redb's own error text ends in a period.
fn report_unsaved_workspace_edit(
    workspace_id: &str,
    edit: &'static str,
    message: &str,
    error: &anyhow::Error,
) {
    tracing::warn!(
        workspace_id,
        edit,
        error = %format!("{error:#}"),
        "Workspace edit not saved"
    );
    crate::problem_log::log_problem(&format!("{message} Cause: {error:#}"));
}

/// Rewrites workspace-root paths after `old` was renamed to `new`, so roots
/// that *are* the renamed folder (or live under it) track the new location.
/// Returns the count of roots changed. Pure: touches only the passed slice.
///
/// `Path::strip_prefix` is component-wise, so a sibling like `…/ab` is not
/// rewritten when `…/a` is renamed.
pub(crate) fn rewrite_root_paths(roots: &mut [FolderRoot], old: &Path, new: &Path) -> usize {
    let mut changed = 0;
    for root in roots.iter_mut() {
        if root.path.as_path() == old {
            root.path = new.to_path_buf();
            changed += 1;
        } else if let Ok(rest) = root.path.strip_prefix(old) {
            root.path = new.join(rest);
            changed += 1;
        }
    }
    changed
}

/// Path-string counterpart of [`rewrite_root_paths`] for the persisted
/// `WorkspaceEntry.folders` list. Pure: touches only the passed slice.
pub(crate) fn rewrite_folder_strings(folders: &mut [String], old: &Path, new: &Path) {
    for folder in folders.iter_mut() {
        let path = Path::new(folder.as_str());
        if path == old {
            *folder = new.to_string_lossy().into_owned();
        } else if let Ok(rest) = path.strip_prefix(old) {
            *folder = new.join(rest).to_string_lossy().into_owned();
        }
    }
}

/// Returns `path` re-based from `old` onto `new` when `path` is `old` itself
/// or lies under it, and `None` when renaming `old` does not affect `path`.
///
/// Matching is component-wise, so `.../notes.md.bak` is not under
/// `.../notes.md`. Equality is its own branch because joining an empty
/// remainder would leave a trailing separator on `new`.
pub(crate) fn rebased_path(path: &Path, old: &Path, new: &Path) -> Option<PathBuf> {
    if path == old {
        return Some(new.to_path_buf());
    }
    path.strip_prefix(old).ok().map(|rest| new.join(rest))
}

/// Spells a rename's `(old, new)` pair through the canonical form of their
/// shared `parent`.
///
/// The entry names are joined onto the canonical parent instead of
/// canonicalizing the entry itself, so a renamed symlink pairs with its own
/// location rather than its target's. `canonical_parent` is the outcome of
/// canonicalizing `parent`; on error the names are joined onto `parent` as
/// given, which is the raw pair.
fn canonical_rename_pair(
    parent: &Path,
    canonical_parent: std::io::Result<PathBuf>,
    old_name: &OsStr,
    new_name: &str,
) -> (PathBuf, PathBuf) {
    let base = match canonical_parent {
        Ok(canonical) => canonical,
        Err(e) => {
            // Best-effort: without the canonical parent, only tabs holding the
            // raw spelling are retargeted or guarded.
            tracing::warn!(
                error = %e,
                parent = %parent.display(),
                "Rename: canonical parent unavailable, matching raw tab paths only",
            );
            parent.to_path_buf()
        }
    };
    (base.join(old_name), base.join(new_name))
}

/// Reports a rename refused because the target couldn't be checked.
fn refuse_unchecked_rename(new_path: &Path, error: &std::io::Error) {
    crate::problem_log::warn_problem(&format!(
        "Couldn't check whether '{}' is a different file; rename refused: {error}",
        new_path.display()
    ));
}

/// Whether a case-only rename of `old_path` took effect, from `took_effect`:
/// whether the parent now lists the new name exactly. Some case-insensitive
/// filesystems accept such a rename without changing anything; that, or a
/// listing that fails, is reported and the rename is treated as not done.
fn complete_case_only_rename(old_path: &Path, took_effect: std::io::Result<bool>) -> bool {
    match took_effect {
        Ok(true) => true,
        Ok(false) => {
            crate::problem_log::warn_problem(&format!(
                "The filesystem kept '{}' under its old name",
                old_path.display()
            ));
            false
        }
        Err(e) => {
            crate::problem_log::warn_problem(&format!(
                "Couldn't confirm that '{}' was renamed: {e}",
                old_path.display()
            ));
            false
        }
    }
}

/// Scans a directory if it exists, returning an empty list on failure or non-directory paths.
fn scan_dir_safe(folder_path: &Path, show_hidden: bool) -> Vec<TreeEntry> {
    if folder_path.is_dir() {
        scan_directory(folder_path, show_hidden).unwrap_or_default()
    } else {
        Vec::new()
    }
}

/// The rule [`is_valid_simple_name`] enforces, in plain words.
pub(crate) const INVALID_NAME_RULE: &str =
    "a name can't be empty, '.' or '..', contain '/', '\\', ':' or a character below U+0020, \
     or end with '.' or a space";

/// Returns true if `name` is a simple, single-segment file or folder name
/// safe to pass to `parent.join(name)` without enabling path traversal.
///
/// Rejects: empty input, the special `.` / `..` segments, path separators
/// (`/` and `\`), embedded NUL, absolute Unix paths, and `:` anywhere, on
/// every platform: Windows reserves `:` (a drive prefix, and `a:b` names the
/// stream `b` of file `a`), so a shared workspace never carries a name
/// Windows can't hold. A last character of `.` or a space is rejected on
/// every platform too: Windows drops it, so `notes.md.` would name `notes.md`.
/// Control characters (< 0x20) are also rejected to keep workspace tree
/// labels well-formed.
pub(crate) fn is_valid_simple_name(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." {
        return false;
    }
    if name.starts_with('/') || name.ends_with(['.', ' ']) {
        return false;
    }
    for c in name.chars() {
        if c == '/' || c == '\\' || c == ':' || c == '\0' || (c as u32) < 0x20 {
            return false;
        }
    }
    true
}

/// Renders the relative representation of `path` against `root`.
///
/// * When `path == root` (the user clicked Copy Path > Relative on the
///   workspace root itself) the result is the root's file name, or its
///   full display when it has no terminal component.
/// * When `strip_prefix` fails (path is not under root; should not happen
///   given the tree only renders descendants, but defensive nonetheless)
///   the absolute display string is returned and a warning is logged.
fn render_relative_path(path: &std::path::Path, root: &std::path::Path) -> String {
    match path.strip_prefix(root) {
        Ok(rel) => {
            let rel_str = rel.display().to_string();
            if rel_str.is_empty() {
                root.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| root.display().to_string())
            } else {
                rel_str
            }
        }
        Err(_) => {
            tracing::warn!(
                path = ?path,
                root = ?root,
                "Copy Path > Relative fell back to absolute path",
            );
            path.display().to_string()
        }
    }
}

/// Returns the open-workspace folder root that contains `file`, choosing the
/// **longest** matching prefix when roots are nested (e.g. both `/proj` and
/// `/proj/sub` are open and `file` is under `/proj/sub`).
///
/// Returns `None` when `file` is not under any root; the caller then disables
/// the `Copy Path > Relative Path` item, since "relative to what?" is undefined
/// for a tab opened outside every workspace folder.
pub(crate) fn copy_path_root_for<'a>(roots: &'a [FolderRoot], file: &Path) -> Option<&'a Path> {
    roots
        .iter()
        .map(|root| root.path.as_path())
        .filter(|root| file.starts_with(root))
        .max_by_key(|root| root.components().count())
}

/// Outcome of size-cap evaluation in the Copy-Contents flow.
///
/// Distinguishes the three terminal states the caller needs to log:
/// hard-cap refusal, dialog-now-pending, and read-dispatched. The
/// problem-log entry (when applicable) is emitted inside the helper,
/// not the caller, which keeps the variants pure markers for tracing.
pub(crate) enum CopyContentsDecision {
    /// `[CC04]` hard-cap refusal; problem-log already emitted.
    Refused,
    /// Size exceeds soft warning; the dialog is now pending.
    NeedsPrompt,
    /// Read request dispatched to the IO worker.
    Dispatched,
}

/// Maximum depth walked when checking for a symlink loop.
const SYMLINK_LOOP_DEPTH: usize = 64;

/// Maximum filesystem events applied to the sidebar tree per frame.
///
/// Bounds work per tick so a watcher event storm cannot starve the UI: a
/// larger drain is replaced by one rescan of the workspace from disk.
const MAX_WATCHER_EVENTS_PER_TICK: usize = 1000;

/// Returns `events` and `None` when there are at most `cap` of them;
/// otherwise a single [`FsEvent::Rescan`] and the number of events it
/// replaces.
fn cap_watcher_events(events: Vec<FsEvent>, cap: usize) -> (Vec<FsEvent>, Option<usize>) {
    if events.len() <= cap {
        return (events, None);
    }
    let replaced = events.len();
    (vec![FsEvent::Rescan], Some(replaced))
}

/// Minimum interval between overflow warnings in the log.
const WATCHER_OVERFLOW_LOG_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

/// Detects whether `folder_path` contains a symlink loop within the first
/// `SYMLINK_LOOP_DEPTH` directories reached by a depth-first walk.
///
/// Returns true if the same canonical path is observed twice during the walk,
/// the classic signature of a symlink cycle. Best-effort: a return value
/// of `false` does not guarantee the absence of a loop deeper in the tree,
/// but catches the foot-gun configurations users are likely to create.
fn has_symlink_loop(folder_path: &Path) -> bool {
    let mut seen: std::collections::HashSet<std::path::PathBuf> = std::collections::HashSet::new();
    let mut stack: Vec<(std::path::PathBuf, usize)> = vec![(folder_path.to_path_buf(), 0)];

    while let Some((path, depth)) = stack.pop() {
        if depth > SYMLINK_LOOP_DEPTH {
            continue;
        }
        let canon = match std::fs::canonicalize(&path) {
            Ok(c) => c,
            Err(_) => continue,
        };
        if !seen.insert(canon.clone()) {
            return true;
        }
        let read_dir = match std::fs::read_dir(&path) {
            Ok(rd) => rd,
            Err(_) => continue,
        };
        for entry in read_dir.flatten() {
            let entry_path = entry.path();
            let file_type = match entry.file_type() {
                Ok(ft) => ft,
                Err(_) => continue,
            };
            if file_type.is_dir() || file_type.is_symlink() {
                stack.push((entry_path, depth + 1));
            }
        }
    }
    false
}

impl App {
    /// Returns the cached workspace list, refreshing it from the DB if stale.
    pub(crate) fn get_cached_workspace_list(&mut self) -> &Vec<(String, String)> {
        if self.cached_workspace_list.is_none() {
            let list = self
                .workspace_store
                .as_ref()
                .and_then(|s| s.list_workspaces().ok())
                .unwrap_or_default()
                .into_iter()
                .map(|ws| (ws.id, ws.name))
                .collect();
            self.cached_workspace_list = Some(list);
        }
        self.cached_workspace_list.as_ref().unwrap()
    }

    /// Invalidates the cached workspace list, forcing a DB re-read next access.
    fn invalidate_workspace_cache(&mut self) {
        self.cached_workspace_list = None;
    }

    /// Initializes the workspace store. Called during App construction.
    pub(crate) fn init_workspace_store(portable: bool) -> Option<WorkspaceStore> {
        let path = if portable {
            rust_pad_config::paths::portable_workspace_file_path()
        } else {
            WorkspaceStore::workspace_path()
        };
        match WorkspaceStore::open(&path) {
            Ok(store) => Some(store),
            Err(e) => {
                crate::problem_log::warn_problem(&format!("Failed to open workspace store: {e}"));
                None
            }
        }
    }

    /// Activates a workspace in the sidebar (shared setup for create/open).
    fn activate_sidebar(
        &mut self,
        id: String,
        name: String,
        tree: Vec<FolderRoot>,
        watcher: Option<WorkspaceWatcher>,
    ) {
        self.workspace_sidebar.workspace_id = Some(id);
        self.workspace_sidebar.workspace_name = name;
        self.workspace_sidebar.tree = tree;
        self.workspace_sidebar.visible = true;
        self.workspace_sidebar.watcher = watcher;
        self.invalidate_workspace_cache();
    }

    /// Applies a filesystem event to the sidebar tree.
    fn notify_tree(&mut self, event: &FsEvent) {
        crate::workspace::scanner::apply_fs_event(
            &mut self.workspace_sidebar.tree,
            event,
            self.workspace_sidebar.show_hidden,
        );
    }

    /// Creates a new workspace with the given name and activates it.
    pub(crate) fn create_workspace(&mut self, name: &str) {
        let Some(store) = &self.workspace_store else {
            return;
        };

        let entry = WorkspaceEntry {
            id: uuid::Uuid::new_v4().to_string(),
            name: name.to_string(),
            folders: Vec::new(),
            created_at: chrono::Utc::now().to_rfc3339(),
        };

        if let Err(e) = store.save_workspace(&entry) {
            crate::problem_log::warn_problem(&format!("Failed to save new workspace: {e}"));
            return;
        }

        if let Err(e) = store.set_active_workspace_id(Some(&entry.id)) {
            tracing::warn!(error = %format!("{e:#}"), "Failed to set active workspace");
        }

        self.activate_sidebar(
            entry.id,
            entry.name,
            Vec::new(),
            WorkspaceWatcher::new().ok(),
        );
    }

    /// Creates a new workspace with an auto-generated unique name.
    pub(crate) fn create_new_workspace(&mut self) {
        let existing = self
            .workspace_store
            .as_ref()
            .and_then(|s| s.list_workspaces().ok())
            .unwrap_or_default();
        let name = generate_workspace_name(&existing);
        self.create_workspace(&name); // invalidates cache internally
    }

    /// Opens an existing workspace by ID.
    pub(crate) fn open_workspace(&mut self, id: &str) {
        let Some(store) = &self.workspace_store else {
            return;
        };

        let entries = match store.list_workspaces() {
            Ok(e) => e,
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), "Failed to list workspaces");
                return;
            }
        };

        let Some(entry) = entries.into_iter().find(|e| e.id == id) else {
            tracing::warn!("Workspace {id} not found");
            return;
        };

        if let Err(e) = store.set_active_workspace_id(Some(&entry.id)) {
            tracing::warn!(error = %format!("{e:#}"), "Failed to set active workspace");
        }

        let (tree, watcher) =
            scan_workspace_folders(&entry.folders, self.workspace_sidebar.show_hidden);
        self.activate_sidebar(entry.id, entry.name, tree, watcher);
    }

    /// Closes the active workspace (hides sidebar, stops watcher).
    pub(crate) fn close_workspace(&mut self) {
        self.workspace_sidebar.visible = false;
        self.workspace_sidebar.tree.clear();
        self.workspace_sidebar.watcher = None;
        self.workspace_sidebar.workspace_id = None;
        self.workspace_sidebar.workspace_name.clear();

        if let Some(store) = &self.workspace_store {
            if let Err(e) = store.set_active_workspace_id(None) {
                tracing::warn!(error = %format!("{e:#}"), "Failed to clear active workspace");
            }
        }
    }

    /// Switches to a different workspace.
    pub(crate) fn switch_workspace(&mut self, id: &str) {
        self.close_workspace();
        self.open_workspace(id);
    }

    /// Adds a folder to the active workspace via a folder picker dialog.
    pub(crate) fn add_folder_to_workspace(&mut self) {
        let mut dialog = rfd::FileDialog::new();
        if let Some(start_dir) = self.file_dialog.resolve_directory() {
            dialog = dialog.set_directory(&start_dir);
        }
        let folder = dialog.pick_folder();

        let Some(folder_path) = folder else {
            return;
        };

        self.add_folder_path_to_workspace(&folder_path);
    }

    /// Adds a specific folder path to the active workspace.
    pub(crate) fn add_folder_path_to_workspace(&mut self, folder_path: &Path) {
        let Some(store) = &self.workspace_store else {
            return;
        };
        let Some(ws_id) = self.workspace_sidebar.workspace_id.clone() else {
            return;
        };

        if self.is_duplicate_folder(folder_path) {
            crate::problem_log::info_problem(&format!(
                "Folder '{}' was not added: it is already in the workspace.",
                folder_path.display()
            ));
            return;
        }

        if has_symlink_loop(folder_path) {
            crate::problem_log::warn_problem(&format!(
                "Folder '{}' was not added: symlink loop detected.",
                folder_path.display()
            ));
            return;
        }

        let folder_str = folder_path.to_string_lossy().into_owned();
        if let Err(e) = store.update_workspace(&ws_id, |ws| ws.folders.push(folder_str)) {
            report_unsaved_workspace_edit(
                &ws_id,
                "add_folder",
                &format!(
                    "Folder '{}' was not added: the workspace couldn't be saved. {RESTART_HINT}",
                    folder_path.display()
                ),
                &e,
            );
            return;
        }

        // Scan, watch, and add to tree
        let scanned = scan_dir_safe(folder_path, self.workspace_sidebar.show_hidden);
        try_watch_folder(&mut self.workspace_sidebar.watcher, folder_path);
        self.workspace_sidebar.tree.push(FolderRoot {
            path: folder_path.to_path_buf(),
            entries: scanned,
            expanded: true,
        });
    }

    /// Checks if a folder path exactly matches an existing workspace root.
    ///
    /// Overlapping roots (nested or parent of an existing root) are allowed:
    /// the watcher deduplicates events and the tree displays each root
    /// independently. Only exact path equality is rejected.
    fn is_duplicate_folder(&self, folder_path: &Path) -> bool {
        self.workspace_sidebar
            .tree
            .iter()
            .any(|r| r.path == folder_path)
    }

    /// Removes a folder from the active workspace (not from disk).
    pub(crate) fn remove_folder_from_workspace(&mut self, path: &Path) {
        let Some(store) = &self.workspace_store else {
            return;
        };
        let Some(ws_id) = self.workspace_sidebar.workspace_id.clone() else {
            return;
        };

        let folder_str = path.to_string_lossy().into_owned();
        if let Err(e) = store.update_workspace(&ws_id, |ws| ws.folders.retain(|f| f != &folder_str))
        {
            report_unsaved_workspace_edit(
                &ws_id,
                "remove_folder",
                &format!(
                    "Folder '{}' was not removed: the workspace couldn't be saved. {RESTART_HINT}",
                    path.display()
                ),
                &e,
            );
            return;
        }

        // Stop watching
        if let Some(ref mut w) = self.workspace_sidebar.watcher {
            let _ = w.unwatch(path);
        }

        // Remove from tree
        self.workspace_sidebar.tree.retain(|r| r.path != path);
    }

    /// Renames the active workspace.
    pub(crate) fn rename_workspace(&mut self, id: &str, new_name: &str) {
        let Some(store) = &self.workspace_store else {
            return;
        };

        if let Err(e) = store.update_workspace(id, |ws| ws.name = new_name.to_string()) {
            report_unsaved_workspace_edit(
                id,
                "rename",
                &format!(
                    "The workspace was not renamed to '{new_name}': it couldn't be saved. \
                     {RESTART_HINT}"
                ),
                &e,
            );
            return;
        }

        if self.workspace_sidebar.workspace_id.as_deref() == Some(id) {
            self.workspace_sidebar.workspace_name = new_name.to_string();
        }
        self.invalidate_workspace_cache();
    }

    /// Deletes a workspace from the store. Closes it if active.
    pub(crate) fn delete_workspace(&mut self, id: &str) {
        if self.workspace_sidebar.workspace_id.as_deref() == Some(id) {
            self.close_workspace();
        }

        if let Some(store) = &self.workspace_store {
            if let Err(e) = store.delete_workspace(id) {
                tracing::warn!(error = %format!("{e:#}"), "Failed to delete workspace");
            }
        }
        self.invalidate_workspace_cache();
    }

    /// Creates a new empty file with the given name in the specified directory.
    pub(crate) fn create_new_file_in_workspace(&mut self, parent: &Path, name: &str) {
        if !is_valid_simple_name(name) {
            tracing::warn!(action = "new file", name = ?name, "Name rejected");
            crate::problem_log::log_problem(&format!(
                "Name '{name}' rejected: {INVALID_NAME_RULE}"
            ));
            return;
        }
        let path = parent.join(name);
        if path.exists() {
            crate::problem_log::warn_problem(&format!(
                "'{}' already exists in '{}'",
                name,
                parent.display()
            ));
            return;
        }
        if let Err(e) = std::fs::write(&path, "") {
            crate::problem_log::warn_problem(&format!(
                "Failed to create file '{}': {e}",
                path.display()
            ));
            return;
        }
        self.notify_tree(&FsEvent::Created(path));
    }

    /// Creates a new subdirectory with the given name in the specified directory.
    pub(crate) fn create_new_folder_in_workspace(&mut self, parent: &Path, name: &str) {
        if !is_valid_simple_name(name) {
            tracing::warn!(action = "new folder", name = ?name, "Name rejected");
            crate::problem_log::log_problem(&format!(
                "Name '{name}' rejected: {INVALID_NAME_RULE}"
            ));
            return;
        }
        let path = parent.join(name);
        if path.exists() {
            crate::problem_log::warn_problem(&format!(
                "'{}' already exists in '{}'",
                name,
                parent.display()
            ));
            return;
        }
        if let Err(e) = std::fs::create_dir(&path) {
            crate::problem_log::warn_problem(&format!(
                "Failed to create folder '{}': {e}",
                path.display()
            ));
            return;
        }
        self.notify_tree(&FsEvent::Created(path));
    }

    /// Renames a file or folder in the workspace.
    ///
    /// Open tabs on the entry, or on files under a renamed folder, follow it
    /// to the new location. The rename is refused when an open tab already
    /// sits on the target path, since both tabs would then save to one file.
    pub(crate) fn rename_entry_in_workspace(&mut self, old_path: &Path, new_name: &str) {
        // TODO(security): reject Windows reserved names (CON, PRN, AUX, NUL, COM1-9, LPT1-9).
        // TODO(security): canonicalize the post-rename path and re-check workspace containment.
        if !is_valid_simple_name(new_name) {
            tracing::warn!(action = "rename", path = ?old_path, name = ?new_name, "Name rejected");
            crate::problem_log::log_problem(&format!(
                "Name '{new_name}' rejected: {INVALID_NAME_RULE}"
            ));
            return;
        }
        let (Some(parent), Some(old_name)) = (old_path.parent(), old_path.file_name()) else {
            return;
        };
        let new_path = parent.join(new_name);

        // On a case-insensitive filesystem a case-only rename finds the entry
        // itself at `new_path`; it is allowed only when the filesystem says
        // both names reach that one entry.
        let case_only = match new_path.try_exists() {
            Ok(false) => false,
            Ok(true) => {
                match super::case_rename::names_same_entry(parent, old_path, &new_path, new_name) {
                    Ok(true) => true,
                    Ok(false) => {
                        crate::problem_log::warn_problem(&format!(
                            "'{}' already exists",
                            new_path.display()
                        ));
                        return;
                    }
                    Err(e) => {
                        refuse_unchecked_rename(&new_path, &e);
                        return;
                    }
                }
            }
            Err(e) => {
                refuse_unchecked_rename(&new_path, &e);
                return;
            }
        };

        // A tab holds whichever spelling opened it: tree rows give the raw
        // path, while Recent Files and Find in Folder give the canonical one.
        let (canonical_old, canonical_new) =
            canonical_rename_pair(parent, std::fs::canonicalize(parent), old_name, new_name);

        if self.open_tab_at_or_under(&new_path) || self.open_tab_at_or_under(&canonical_new) {
            crate::problem_log::warn_problem(&format!(
                "'{}' is open in a tab; close it before renaming onto that name",
                new_path.display()
            ));
            return;
        }

        if let Err(e) = std::fs::rename(old_path, &new_path) {
            crate::problem_log::warn_problem(&format!(
                "Failed to rename '{}' to '{}': {e}",
                old_path.display(),
                new_path.display()
            ));
            return;
        }
        if case_only
            && !complete_case_only_rename(
                old_path,
                super::case_rename::lists_exact_name(parent, new_name),
            )
        {
            return;
        }

        let tabs_retargeted =
            self.retarget_open_documents((old_path, &new_path), (&canonical_old, &canonical_new));
        let recent_retargeted = self
            .recent_files
            .retarget((old_path, &new_path), (&canonical_old, &canonical_new));
        tracing::info!(
            tabs_retargeted,
            recent_retargeted,
            old = %old_path.display(),
            new = %new_path.display(),
            "Workspace entry renamed",
        );

        self.notify_tree(&FsEvent::Removed(old_path.to_path_buf()));
        self.notify_tree(&FsEvent::Created(new_path.clone()));

        // A renamed folder may itself be a workspace root, or contain roots, so
        // reconcile those root paths (live tree + persisted); otherwise the
        // root keeps its stale path and shows as "unavailable".
        self.propagate_root_rename(old_path, &new_path);

        // Keep the highlight on the renamed row (root_index is unchanged).
        if let Some(sel) = self.workspace_sidebar.selected.as_mut() {
            if let Some(rebased) = rebased_path(&sel.path, old_path, &new_path) {
                sel.path = rebased;
            }
        }
    }

    /// Returns true when an open tab's file is `path` or lies under it.
    fn open_tab_at_or_under(&self, path: &Path) -> bool {
        self.tabs.documents.iter().any(|doc| {
            doc.file_path
                .as_deref()
                .is_some_and(|p| p.starts_with(path))
        })
    }

    /// Re-points every open tab whose file is, or lies under, a renamed entry
    /// at the entry's new location. A tab matches when its path rebases under
    /// either the `raw` or the `canonical` spelling of the `(old, new)` pair.
    /// Only each tab's path and title change; buffer, modified state, and
    /// history stay as they are. Returns the number of tabs re-pointed.
    fn retarget_open_documents(&mut self, raw: (&Path, &Path), canonical: (&Path, &Path)) -> usize {
        let mut retargeted = 0;
        for doc in &mut self.tabs.documents {
            let Some(new_path) = doc.file_path.as_deref().and_then(|p| {
                rebased_path(p, raw.0, raw.1).or_else(|| rebased_path(p, canonical.0, canonical.1))
            }) else {
                continue;
            };
            doc.title = new_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Untitled".to_string());
            doc.file_path = Some(new_path);
            retargeted += 1;
        }
        retargeted
    }

    /// Reconciles workspace-root paths after `old_path` was renamed to
    /// `new_path`: rewrites affected roots in the live tree and in the persisted
    /// workspace, re-points the watcher, and re-scans so every duplicate row
    /// reflects the new name. No-op when no root is affected (the common case:
    /// a plain nested-entry rename is handled by `notify_tree` alone).
    fn propagate_root_rename(&mut self, old_path: &Path, new_path: &Path) {
        let old_roots: Vec<PathBuf> = self
            .workspace_sidebar
            .tree
            .iter()
            .map(|r| r.path.clone())
            .collect();
        let changed = rewrite_root_paths(&mut self.workspace_sidebar.tree, old_path, new_path);
        if changed == 0 {
            return;
        }

        // Re-point the watcher at the moved roots.
        let rewatch: Vec<(PathBuf, PathBuf)> = old_roots
            .iter()
            .zip(self.workspace_sidebar.tree.iter())
            .filter(|(old, root)| *old != &root.path)
            .map(|(old, root)| (old.clone(), root.path.clone()))
            .collect();
        for (old_root, new_root) in &rewatch {
            if let Some(w) = self.workspace_sidebar.watcher.as_mut() {
                let _ = w.unwatch(old_root);
            }
            try_watch_folder(&mut self.workspace_sidebar.watcher, new_root);
        }

        // Re-scan so duplicate rows re-read the renamed folder's contents.
        self.rescan_workspace_tree();

        // Persist the new root paths through the same store as add/remove.
        if let (Some(store), Some(ws_id)) = (
            self.workspace_store.as_ref(),
            self.workspace_sidebar.workspace_id.clone(),
        ) {
            if let Err(e) = store.update_workspace(&ws_id, |ws| {
                rewrite_folder_strings(&mut ws.folders, old_path, new_path);
            }) {
                // The store may still hold paths from before an earlier rename
                // whose save also failed, so the message names only the roots'
                // new paths, never the paths a restart will list.
                let moved_roots = rewatch
                    .iter()
                    .map(|(_, new_root)| format!("'{}'", new_root.display()))
                    .collect::<Vec<_>>()
                    .join(", ");
                report_unsaved_workspace_edit(
                    &ws_id,
                    "root_rename",
                    &format!(
                        "Renamed '{}' to '{}', but the workspace couldn't save the new folder \
                         paths. After a restart the workspace lists their earlier paths as \
                         unavailable; remove each unavailable folder and add {moved_roots}.",
                        old_path.display(),
                        new_path.display()
                    ),
                    &e,
                );
            }
        }

        tracing::info!(
            roots_updated = changed,
            old = %old_path.display(),
            new = %new_path.display(),
            "Workspace root paths reconciled after folder rename",
        );
    }

    /// Processes a sidebar action returned from the sidebar render pass.
    pub(crate) fn handle_sidebar_action(&mut self, action: SidebarAction) {
        match action {
            SidebarAction::OpenFile(path) => {
                // Opening a file (double-click or Enter) hands keyboard
                // ownership to the editor so typing lands there.
                self.workspace_sidebar.kbd_active = false;
                self.open_file_path(&path);
            }
            SidebarAction::DeleteFile(path) => {
                self.delete_workspace_entry(&path);
            }
            SidebarAction::AddFolder => {
                self.add_folder_to_workspace();
            }
            SidebarAction::RemoveFolder(path) => {
                self.remove_folder_from_workspace(&path);
            }
            SidebarAction::SwitchWorkspace(id) => {
                self.switch_workspace(&id);
            }
            SidebarAction::CloseWorkspace => {
                self.close_workspace();
            }
            SidebarAction::Hide => {
                // Collapse the panel but keep the workspace loaded; Ctrl+B or
                // the Workspace menu brings it back.
                self.workspace_sidebar.visible = false;
            }
            SidebarAction::CreateWorkspace => {
                self.create_new_workspace();
            }
            SidebarAction::RenameWorkspace(id, new_name) => {
                self.rename_workspace(&id, &new_name);
            }
            SidebarAction::DeleteWorkspace(id) => {
                self.delete_workspace(&id);
            }
            SidebarAction::ConfirmNewFile(parent, name) => {
                self.create_new_file_in_workspace(&parent, &name);
            }
            SidebarAction::ConfirmNewFolder(parent, name) => {
                self.create_new_folder_in_workspace(&parent, &name);
            }
            SidebarAction::ConfirmRenameEntry(old_path, new_name) => {
                self.rename_entry_in_workspace(&old_path, &new_name);
            }
            SidebarAction::ToggleHiddenFiles => {
                self.toggle_hidden_files();
            }
            SidebarAction::ExpandAll => {
                self.workspace_sidebar.pending_bulk_collapse = Some(true);
            }
            SidebarAction::CollapseAll => {
                self.workspace_sidebar.pending_bulk_collapse = Some(false);
            }
            SidebarAction::CopyFileContents {
                path,
                workspace_root,
            } => {
                self.handle_copy_file_contents(&path, &workspace_root);
            }
            SidebarAction::OpenInFileExplorer(path) => {
                self.handle_open_in_file_explorer(&path);
            }
            SidebarAction::ReloadFromDisk(path) => {
                self.reload_path_from_disk(&path);
            }
            SidebarAction::CopyPath { path, root, scope } => {
                self.handle_copy_path(&path, &root, scope);
            }
            SidebarAction::SearchInFolder(path) => {
                self.open_folder_search(path);
            }
            SidebarAction::None => {}
        }
    }

    /// Opens the Find dialog primed to search `folder`'s contents, kicking off a
    /// search immediately when a query is already present. Shared by the sidebar
    /// and file-tab "Search in Folder" actions.
    pub(crate) fn open_folder_search(&mut self, folder: std::path::PathBuf) {
        self.find_replace.open_folder_search(folder);
        if !self.find_replace.find_text.trim().is_empty() {
            self.handle_search_action(crate::dialogs::FindReplaceAction::FindAll);
        }
    }

    /// Initiates a "Copy file contents" operation.
    ///
    /// Runs the security gates (canonicalize + workspace containment +
    /// regular-file check) and the size guards, then either opens the
    /// confirmation dialog or sends the read request to the worker.
    pub(crate) fn handle_copy_file_contents(
        &mut self,
        path: &std::path::Path,
        workspace_root: &std::path::Path,
    ) {
        // INVARIANT/TOCTOU: `canonical_path` is captured before the confirmation dialog
        // and consumed by the worker after the user clicks Copy. An attacker with
        // write access to the parent directory can replace the entry (symlink,
        // hardlink, or unlink+create) in that window; `std::fs::read` in the worker
        // will follow the new entry. Closing this requires holding an open fd
        // across the dialog. `[CC02]` containment is NOT re-checked post-read.
        tracing::debug!(
            path = ?path,
            workspace_root = ?workspace_root,
            "Copy Contents requested",
        );
        let Some(canonical) = self.security_gate_for_copy_contents(path, workspace_root) else {
            return;
        };
        // INVARIANT: enforce_size_caps_and_dispatch consumes the canonical_path
        // returned by security_gate_for_copy_contents; never re-canonicalize.
        match self.enforce_size_caps_and_dispatch(canonical) {
            CopyContentsDecision::Refused => {
                tracing::debug!("Copy Contents refused at size cap");
            }
            CopyContentsDecision::NeedsPrompt => {
                tracing::debug!("Copy Contents awaiting user confirm");
            }
            CopyContentsDecision::Dispatched => {
                tracing::debug!("Copy Contents dispatched to worker");
            }
        }
    }

    /// Runs the `[CC01]` / `[CC02]` / `[CC03]` security gates: canonicalize
    /// the path and the workspace root, verify containment, and require a
    /// regular file.
    ///
    /// Returns `Some(canonical_path)` on success; on refusal returns `None`
    /// after recording the rejection to both the structured log and the
    /// user-facing problem log. The caller MUST forward the returned path
    /// to [`Self::enforce_size_caps_and_dispatch`] without re-canonicalising
    /// it (would re-introduce the TOCTOU window noted on
    /// `handle_copy_file_contents`).
    pub(crate) fn security_gate_for_copy_contents(
        &mut self,
        path: &std::path::Path,
        workspace_root: &std::path::Path,
    ) -> Option<std::path::PathBuf> {
        let canonical_path = match std::fs::canonicalize(path) {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(
                    path = ?path,
                    error = %e,
                    "[CC01] Copy Contents refused: canonicalize",
                );
                crate::problem_log::warn_problem(
                    "[CC01] Copy Contents refused: could not resolve the file path.",
                );
                return None;
            }
        };
        let canonical_root = match std::fs::canonicalize(workspace_root) {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(
                    root = ?workspace_root,
                    error = %e,
                    "[CC01] Copy Contents refused: canonicalize workspace root",
                );
                crate::problem_log::warn_problem(
                    "[CC01] Copy Contents refused: workspace folder is no longer accessible.",
                );
                return None;
            }
        };
        if !canonical_path.starts_with(&canonical_root) {
            tracing::warn!(
                path = ?canonical_path,
                root = ?canonical_root,
                "[CC02] Copy Contents refused: outside workspace",
            );
            crate::problem_log::warn_problem(
                "[CC02] Copy Contents refused: target lies outside the workspace folder \
                 it appears under.",
            );
            return None;
        }
        if !canonical_path.is_file() {
            tracing::warn!(
                path = ?canonical_path,
                "[CC03] Copy Contents refused: not a regular file",
            );
            crate::problem_log::warn_problem(
                "[CC03] Copy Contents refused: target is not a regular file.",
            );
            return None;
        }
        Some(canonical_path)
    }

    /// Evaluates the size guards against the already-canonicalised file
    /// referenced by `canonical_path`. Takes the
    /// `PathBuf` by move so callers cannot accidentally pass a non-canonical
    /// path back through this function. Either records the `[CC04]` refusal,
    /// pushes the confirmation prompt, or dispatches the worker read; the
    /// return value reports which branch fired so the caller can log it.
    pub(crate) fn enforce_size_caps_and_dispatch(
        &mut self,
        canonical_path: std::path::PathBuf,
    ) -> CopyContentsDecision {
        let size_bytes = match std::fs::metadata(&canonical_path) {
            Ok(m) => m.len(),
            Err(e) => {
                tracing::warn!(
                    path = ?canonical_path,
                    error = %e,
                    "Copy Contents refused: metadata read failed",
                );
                crate::problem_log::warn_problem(&format!(
                    "Copy Contents refused: could not read file size: {e}"
                ));
                return CopyContentsDecision::Refused;
            }
        };
        if let Some(max) = self.copy_contents_max_bytes {
            if size_bytes > max {
                let size_mb = size_bytes as f64 / (1024.0 * 1024.0);
                let max_mb = max as f64 / (1024.0 * 1024.0);
                tracing::warn!(
                    path = ?canonical_path,
                    size_bytes,
                    max,
                    cap = "copy_contents",
                    "[CC04] Copy Contents refused: too large",
                );
                crate::problem_log::warn_problem(&format!(
                    "[CC04] Copy Contents refused: file is {size_mb:.1} MB, exceeds the \
                     {max_mb:.0} MB copy-to-clipboard limit (separate from the editor open limit)."
                ));
                return CopyContentsDecision::Refused;
            }
        }

        let warn_bytes = self.copy_contents_warning_bytes;
        let needs_prompt = warn_bytes == 0 || size_bytes > warn_bytes;
        if needs_prompt {
            tracing::debug!(
                path = ?canonical_path,
                size_bytes,
                warn_bytes,
                "Copy Contents prompt shown",
            );
            self.pending_copy_contents = Some((canonical_path, size_bytes));
            return CopyContentsDecision::NeedsPrompt;
        }

        self.send_copy_contents_read(canonical_path);
        CopyContentsDecision::Dispatched
    }

    /// Sends `IoRequest::ReadFileForClipboard` after either the size check
    /// passed without a prompt, or the user confirmed the prompt.
    pub(crate) fn send_copy_contents_read(&mut self, canonical_path: std::path::PathBuf) {
        self.io_activity.pending_reads += 1;
        self.pending_clipboard_reads.push(canonical_path.clone());
        self.io_worker
            .send(crate::io_worker::IoRequest::ReadFileForClipboard {
                path: canonical_path,
                max_file_size_bytes: self.copy_contents_max_bytes,
            });
    }

    /// Reveals a directory in the OS file explorer via the `opener` crate.
    ///
    /// Defensive `is_dir()` check protects against the path being a stale
    /// workspace entry or an injected non-filesystem string from the
    /// persisted workspace store.
    pub(crate) fn handle_open_in_file_explorer(&mut self, path: &std::path::Path) {
        tracing::debug!(path = ?path, "Open in File Explorer requested");
        if !path.is_dir() {
            tracing::warn!(path = ?path, "Open in File Explorer refused: not a directory");
            crate::problem_log::warn_problem(
                "Open in File Explorer refused: target is not a directory.",
            );
            return;
        }
        if let Err(e) = opener::open(path) {
            tracing::warn!(path = ?path, error = %e, "Open in File Explorer failed");
            crate::problem_log::warn_problem(&format!("Open in File Explorer failed: {e}"));
        }
    }

    /// Renders the requested representation of `path` and pushes the
    /// result through the sanitising clipboard helper.
    pub(crate) fn handle_copy_path(
        &mut self,
        path: &std::path::Path,
        root: &std::path::Path,
        scope: crate::workspace::sidebar::CopyPathScope,
    ) {
        use crate::workspace::sidebar::CopyPathScope;
        tracing::debug!(path = ?path, root = ?root, scope = ?scope, "Copy Path requested");
        let text = match scope {
            CopyPathScope::Name => path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            CopyPathScope::Full => path.display().to_string(),
            CopyPathScope::Relative => render_relative_path(path, root),
        };
        let _ = self.copy_text_to_clipboard(&text, super::clipboard::ContentKind::Path);
    }

    /// Polls filesystem events and applies them to the sidebar tree.
    pub(crate) fn tick_workspace_watcher(&mut self) {
        let events = self
            .workspace_sidebar
            .watcher
            .as_ref()
            .map(|w| w.poll_events())
            .unwrap_or_default();
        self.apply_watcher_events(events);
    }

    /// Applies one drain of watcher events to the sidebar tree.
    ///
    /// A drain of more than [`MAX_WATCHER_EVENTS_PER_TICK`] events, from an
    /// event storm (overlapping watchers, large refactors), is replaced by
    /// one rescan that reloads every root from disk, so the UI stays
    /// responsive and no change is lost.
    pub(crate) fn apply_watcher_events(&mut self, events: Vec<FsEvent>) {
        let watcher_missed_events = events.contains(&FsEvent::Rescan);
        let (events, replaced) = cap_watcher_events(events, MAX_WATCHER_EVENTS_PER_TICK);
        if let Some(replaced) = replaced {
            let now = std::time::Instant::now();
            let should_log = self
                .last_watcher_overflow_log
                .is_none_or(|t| now.duration_since(t) > WATCHER_OVERFLOW_LOG_INTERVAL);
            if should_log {
                tracing::warn!(
                    replaced,
                    cap = MAX_WATCHER_EVENTS_PER_TICK,
                    "Watcher tick overflowed; reloading the workspace from disk"
                );
                self.last_watcher_overflow_log = Some(now);
            }
        }

        if watcher_missed_events {
            tracing::info!(
                roots = self.workspace_sidebar.tree.len(),
                "Filesystem watcher missed events; reloading workspace roots from disk"
            );
        }

        for event in &events {
            self.notify_tree(event);
        }
    }

    /// Restores the workspace on startup if one was active.
    pub(crate) fn restore_workspace_on_startup(&mut self) {
        let Some(store) = &self.workspace_store else {
            return;
        };
        let active_id = match store.get_active_workspace_id() {
            Ok(Some(id)) => id,
            _ => return,
        };
        self.open_workspace(&active_id);
    }

    /// Toggles hidden file visibility and re-scans all folder roots.
    pub(crate) fn toggle_hidden_files(&mut self) {
        self.workspace_sidebar.show_hidden = !self.workspace_sidebar.show_hidden;
        self.rescan_workspace_tree();
    }

    /// Re-scans all folder roots using the current `show_hidden` setting.
    pub(crate) fn rescan_workspace_tree(&mut self) {
        for root in &mut self.workspace_sidebar.tree {
            root.entries = scan_dir_safe(&root.path, self.workspace_sidebar.show_hidden);
        }
    }

    /// Reloads a workspace root (or a directory within one) and its expanded
    /// subtree from disk, reconciling the tree with changes the filesystem
    /// watcher may have missed. This is the "Reload from disk" context-menu
    /// action and the deterministic, cross-platform recovery for stale trees.
    /// On macOS in particular, the `notify` FSEvents backend coalesces
    /// directory events and can leave nested folders unlisted.
    ///
    /// Only paths that are a known root or resolve to a directory node already
    /// in the tree are reloaded, so the action cannot reach outside the
    /// workspace.
    pub(crate) fn reload_path_from_disk(&mut self, path: &Path) {
        use crate::workspace::scanner::{find_entry_mut, reconcile_tree_recursive};
        use crate::workspace::tree::EntryKind;

        let show_hidden = self.workspace_sidebar.show_hidden;
        let mut summary = None;

        for root in &mut self.workspace_sidebar.tree {
            if root.path == path {
                summary = Some(reconcile_tree_recursive(
                    path,
                    &mut root.entries,
                    show_hidden,
                ));
                break;
            }
            if let Some(entry) = find_entry_mut(&mut root.entries, path) {
                if entry.kind == EntryKind::Directory {
                    let dir_path = entry.path.clone();
                    summary = Some(reconcile_tree_recursive(
                        &dir_path,
                        &mut entry.children,
                        show_hidden,
                    ));
                }
                break;
            }
        }

        if let Some(summary) = summary {
            self.invalidate_workspace_cache();
            tracing::info!(
                dir = %path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                added = summary.added,
                removed = summary.removed,
                "workspace reload from disk"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::app_with_workspace;
    use super::*;
    use rust_pad_config::test_storage::SharedMemoryStorage;

    fn modified_events(path: &Path, count: usize) -> Vec<FsEvent> {
        (0..count)
            .map(|_| FsEvent::Modified(path.to_path_buf()))
            .collect()
    }

    #[test]
    fn cap_watcher_events_keeps_a_drain_at_or_under_the_cap() {
        let path = Path::new("/project/a.txt");

        let under = cap_watcher_events(modified_events(path, 2), 3);
        let at = cap_watcher_events(modified_events(path, 3), 3);

        assert_eq!(under, (modified_events(path, 2), None));
        assert_eq!(at, (modified_events(path, 3), None));
    }

    #[test]
    fn cap_watcher_events_replaces_a_drain_over_the_cap_with_one_rescan() {
        let path = Path::new("/project/a.txt");

        let capped = cap_watcher_events(modified_events(path, 4), 3);

        assert_eq!(capped, (vec![FsEvent::Rescan], Some(4)));
    }

    #[test]
    fn apply_watcher_events_over_the_cap_still_shows_the_last_change() {
        let dir = tempfile::tempdir().unwrap();
        let existing = dir.path().join("existing.txt");
        std::fs::write(&existing, "").unwrap();
        let mut app = super::super::tests::test_app();
        app.workspace_sidebar.tree = vec![crate::workspace::tree::FolderRoot {
            path: dir.path().to_path_buf(),
            entries: crate::workspace::scanner::scan_directory(dir.path(), false).unwrap(),
            expanded: true,
        }];
        let added = dir.path().join("added.txt");
        std::fs::write(&added, "").unwrap();
        let mut events = modified_events(&existing, MAX_WATCHER_EVENTS_PER_TICK);
        events.push(FsEvent::Created(added.clone()));

        app.apply_watcher_events(events);

        assert!(app.workspace_sidebar.tree[0]
            .entries
            .iter()
            .any(|entry| entry.path == added));
    }

    /// Serialises the gate tests that assert against the global problem-log
    /// singleton, so a concurrent test cannot shift the `records_since`
    /// window between baseline capture and the assertion.
    static GATE_LOG_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Asserts that `body` causes exactly one new problem-log record whose
    /// message carries `expected_code` (e.g. `"[CC01]"`). Returns `body`'s
    /// value so callers can keep asserting on the gate result.
    fn assert_emits_problem_code<T>(expected_code: &str, body: impl FnOnce() -> T) -> T {
        let _guard = GATE_LOG_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        crate::problem_log::init_for_tests();
        let baseline = crate::problem_log::snapshot_record_count();
        let result = body();
        let new_records = crate::problem_log::records_since(baseline);
        assert!(
            new_records
                .iter()
                .any(|r| r.message.contains(expected_code)),
            "expected a problem-log record containing {expected_code}, saw: {:?}",
            new_records.iter().map(|r| &r.message).collect::<Vec<_>>(),
        );
        result
    }

    fn make_entry(name: &str) -> WorkspaceEntry {
        WorkspaceEntry {
            id: format!("id-{name}"),
            name: name.to_string(),
            folders: Vec::new(),
            created_at: String::new(),
        }
    }

    #[test]
    fn test_generate_workspace_name_empty_list() {
        let name = generate_workspace_name(&[]);
        assert_eq!(name, "New Workspace");
    }

    #[test]
    fn test_generate_workspace_name_no_conflict() {
        let existing = vec![make_entry("My Project")];
        let name = generate_workspace_name(&existing);
        assert_eq!(name, "New Workspace");
    }

    #[test]
    fn test_generate_workspace_name_first_conflict() {
        let existing = vec![make_entry("New Workspace")];
        let name = generate_workspace_name(&existing);
        assert_eq!(name, "New Workspace 2");
    }

    #[test]
    fn test_generate_workspace_name_multiple_conflicts() {
        let existing = vec![
            make_entry("New Workspace"),
            make_entry("New Workspace 2"),
            make_entry("New Workspace 3"),
        ];
        let name = generate_workspace_name(&existing);
        assert_eq!(name, "New Workspace 4");
    }

    #[test]
    fn test_generate_workspace_name_gap_in_numbering() {
        let existing = vec![make_entry("New Workspace"), make_entry("New Workspace 3")];
        let name = generate_workspace_name(&existing);
        assert_eq!(name, "New Workspace 2");
    }

    #[test]
    fn test_generate_unique_name_no_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let name = generate_unique_name(dir.path(), "new_file.txt", false);
        assert_eq!(name, "new_file.txt");
    }

    #[test]
    fn test_generate_unique_name_file_conflict() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("new_file.txt"), "").unwrap();
        let name = generate_unique_name(dir.path(), "new_file.txt", false);
        assert_eq!(name, "new_file 2.txt");
    }

    #[test]
    fn test_generate_unique_name_multiple_file_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("new_file.txt"), "").unwrap();
        std::fs::write(dir.path().join("new_file 2.txt"), "").unwrap();
        std::fs::write(dir.path().join("new_file 3.txt"), "").unwrap();
        let name = generate_unique_name(dir.path(), "new_file.txt", false);
        assert_eq!(name, "new_file 4.txt");
    }

    #[test]
    fn test_generate_unique_name_dir_no_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let name = generate_unique_name(dir.path(), "new_folder", true);
        assert_eq!(name, "new_folder");
    }

    #[test]
    fn test_generate_unique_name_dir_conflict() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("new_folder")).unwrap();
        let name = generate_unique_name(dir.path(), "new_folder", true);
        assert_eq!(name, "new_folder 2");
    }

    #[test]
    fn test_generate_unique_name_dir_multiple_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("new_folder")).unwrap();
        std::fs::create_dir(dir.path().join("new_folder 2")).unwrap();
        let name = generate_unique_name(dir.path(), "new_folder", true);
        assert_eq!(name, "new_folder 3");
    }

    #[test]
    fn test_generate_unique_name_no_extension() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("README"), "").unwrap();
        let name = generate_unique_name(dir.path(), "README", false);
        assert_eq!(name, "README 2");
    }

    #[test]
    fn test_scan_dir_safe_nonexistent() {
        let result = scan_dir_safe(Path::new("/nonexistent_dir_xyz_123"), false);
        assert!(result.is_empty());
    }

    #[test]
    fn test_scan_dir_safe_valid_directory() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("file.txt"), "").unwrap();
        let result = scan_dir_safe(dir.path(), false);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].name, "file.txt");
    }

    #[test]
    fn test_scan_dir_safe_file_path_returns_empty() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("not_a_dir.txt");
        std::fs::write(&file, "").unwrap();
        let result = scan_dir_safe(&file, false);
        assert!(result.is_empty());
    }

    #[test]
    fn test_scan_workspace_folders_empty() {
        let (tree, watcher) = scan_workspace_folders(&[], false);
        assert!(tree.is_empty());
        // Watcher is created but has nothing to watch
        assert!(watcher.is_some());
    }

    #[test]
    fn test_scan_workspace_folders_with_real_dirs() {
        let dir1 = tempfile::tempdir().unwrap();
        let dir2 = tempfile::tempdir().unwrap();
        std::fs::write(dir1.path().join("a.txt"), "").unwrap();
        std::fs::write(dir2.path().join("b.txt"), "").unwrap();
        std::fs::create_dir(dir2.path().join("subdir")).unwrap();

        let folders = vec![
            dir1.path().to_string_lossy().into_owned(),
            dir2.path().to_string_lossy().into_owned(),
        ];
        let (tree, watcher) = scan_workspace_folders(&folders, false);

        assert_eq!(tree.len(), 2);
        assert_eq!(tree[0].entries.len(), 1);
        assert_eq!(tree[0].entries[0].name, "a.txt");
        // dir2 has a file and a directory
        assert_eq!(tree[1].entries.len(), 2);
        assert!(tree[0].expanded);
        assert!(tree[1].expanded);
        assert!(watcher.is_some());
    }

    #[test]
    fn test_scan_workspace_folders_with_nonexistent() {
        let folders = vec!["/nonexistent_dir_scan_test_xyz".to_string()];
        let (tree, _watcher) = scan_workspace_folders(&folders, false);

        assert_eq!(tree.len(), 1);
        assert!(
            tree[0].entries.is_empty(),
            "Nonexistent dir yields empty entries"
        );
        assert_eq!(
            tree[0].path,
            PathBuf::from("/nonexistent_dir_scan_test_xyz")
        );
    }

    #[test]
    fn test_try_watch_folder_with_none_watcher() {
        let dir = tempfile::tempdir().unwrap();
        let mut watcher: Option<WorkspaceWatcher> = None;
        // Should not panic: no-op when watcher is None
        try_watch_folder(&mut watcher, dir.path());
        assert!(watcher.is_none());
    }

    #[test]
    fn test_try_watch_folder_with_valid_watcher() {
        let dir = tempfile::tempdir().unwrap();
        let mut watcher = Some(WorkspaceWatcher::new().expect("create watcher"));
        try_watch_folder(&mut watcher, dir.path());
        // Watcher should still be Some (not consumed or invalidated)
        assert!(watcher.is_some());
    }

    #[test]
    fn test_try_watch_folder_nonexistent_dir() {
        let mut watcher = Some(WorkspaceWatcher::new().expect("create watcher"));
        // Nonexistent path is not a dir, so watch should be skipped silently
        try_watch_folder(&mut watcher, Path::new("/nonexistent_xyz_watch_test"));
        assert!(watcher.is_some());
    }

    // ── App-level integration tests ──────────────────────────────────

    #[test]
    fn test_app_create_workspace() {
        let (mut app, _dir) = app_with_workspace();
        app.create_workspace("Test WS");

        assert!(app.workspace_sidebar.visible);
        assert_eq!(app.workspace_sidebar.workspace_name, "Test WS");
        assert!(app.workspace_sidebar.workspace_id.is_some());
        assert!(app.workspace_sidebar.tree.is_empty());
    }

    #[test]
    fn test_app_create_new_workspace_generates_unique_name() {
        let (mut app, _dir) = app_with_workspace();
        app.create_new_workspace();
        assert_eq!(app.workspace_sidebar.workspace_name, "New Workspace");

        // Creating another should increment the name
        app.create_new_workspace();
        assert_eq!(app.workspace_sidebar.workspace_name, "New Workspace 2");
    }

    #[test]
    fn test_app_close_workspace() {
        let (mut app, _dir) = app_with_workspace();
        app.create_workspace("To Close");
        assert!(app.workspace_sidebar.visible);

        app.close_workspace();
        assert!(!app.workspace_sidebar.visible);
        assert!(app.workspace_sidebar.workspace_id.is_none());
        assert!(app.workspace_sidebar.workspace_name.is_empty());
        assert!(app.workspace_sidebar.tree.is_empty());
        assert!(app.workspace_sidebar.watcher.is_none());
    }

    #[test]
    fn test_app_open_workspace() {
        let (mut app, _dir) = app_with_workspace();
        app.create_workspace("Open Me");
        let ws_id = app.workspace_sidebar.workspace_id.clone().unwrap();
        app.close_workspace();

        app.open_workspace(&ws_id);
        assert!(app.workspace_sidebar.visible);
        assert_eq!(app.workspace_sidebar.workspace_name, "Open Me");
        assert_eq!(
            app.workspace_sidebar.workspace_id.as_deref(),
            Some(ws_id.as_str())
        );
    }

    #[test]
    fn test_app_open_nonexistent_workspace() {
        let (mut app, _dir) = app_with_workspace();
        app.open_workspace("nonexistent-id");
        // Should remain closed
        assert!(!app.workspace_sidebar.visible);
        assert!(app.workspace_sidebar.workspace_id.is_none());
    }

    #[test]
    fn test_app_switch_workspace() {
        let (mut app, _dir) = app_with_workspace();
        app.create_workspace("First");
        let first_id = app.workspace_sidebar.workspace_id.clone().unwrap();

        app.create_workspace("Second");
        let second_id = app.workspace_sidebar.workspace_id.clone().unwrap();
        assert_eq!(app.workspace_sidebar.workspace_name, "Second");

        app.switch_workspace(&first_id);
        assert_eq!(app.workspace_sidebar.workspace_name, "First");
        assert_eq!(
            app.workspace_sidebar.workspace_id.as_deref(),
            Some(first_id.as_str())
        );

        app.switch_workspace(&second_id);
        assert_eq!(app.workspace_sidebar.workspace_name, "Second");
    }

    #[test]
    fn test_app_rename_workspace() {
        let (mut app, _dir) = app_with_workspace();
        app.create_workspace("Before");
        let ws_id = app.workspace_sidebar.workspace_id.clone().unwrap();

        app.rename_workspace(&ws_id, "After");
        assert_eq!(app.workspace_sidebar.workspace_name, "After");

        // Verify persisted in store
        let entries = app
            .workspace_store
            .as_ref()
            .unwrap()
            .list_workspaces()
            .unwrap();
        assert_eq!(entries[0].name, "After");
    }

    #[test]
    fn test_app_rename_workspace_invalidates_cache() {
        let (mut app, _dir) = app_with_workspace();
        app.create_workspace("Cached Name");
        let ws_id = app.workspace_sidebar.workspace_id.clone().unwrap();

        // Populate cache
        let _ = app.get_cached_workspace_list();
        assert!(app.cached_workspace_list.is_some());

        app.rename_workspace(&ws_id, "New Name");
        assert!(app.cached_workspace_list.is_none());
    }

    #[test]
    fn test_app_delete_workspace() {
        let (mut app, _dir) = app_with_workspace();
        app.create_workspace("To Delete");
        let ws_id = app.workspace_sidebar.workspace_id.clone().unwrap();

        app.delete_workspace(&ws_id);
        // Active workspace was deleted, so sidebar should be closed
        assert!(!app.workspace_sidebar.visible);
        assert!(app.workspace_sidebar.workspace_id.is_none());

        let entries = app
            .workspace_store
            .as_ref()
            .unwrap()
            .list_workspaces()
            .unwrap();
        assert!(entries.is_empty());
    }

    #[test]
    fn test_app_delete_inactive_workspace() {
        let (mut app, _dir) = app_with_workspace();
        app.create_workspace("Keep");
        app.create_workspace("Delete Me");
        let delete_id = app.workspace_sidebar.workspace_id.clone().unwrap();

        // Switch to the first one
        let entries = app
            .workspace_store
            .as_ref()
            .unwrap()
            .list_workspaces()
            .unwrap();
        let keep_id = entries
            .iter()
            .find(|e| e.name == "Keep")
            .unwrap()
            .id
            .clone();
        app.switch_workspace(&keep_id);

        app.delete_workspace(&delete_id);
        // Active workspace should still be open
        assert!(app.workspace_sidebar.visible);
        assert_eq!(app.workspace_sidebar.workspace_name, "Keep");

        let entries = app
            .workspace_store
            .as_ref()
            .unwrap()
            .list_workspaces()
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "Keep");
    }

    #[test]
    fn test_app_add_folder_path_to_workspace() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("test.rs"), "fn main() {}").unwrap();

        app.create_workspace("With Folder");
        app.add_folder_path_to_workspace(folder.path());

        assert_eq!(app.workspace_sidebar.tree.len(), 1);
        assert_eq!(app.workspace_sidebar.tree[0].path, folder.path());
        assert!(!app.workspace_sidebar.tree[0].entries.is_empty());
    }

    #[test]
    fn test_app_add_duplicate_folder_rejected() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();

        app.create_workspace("Dup Test");
        app.add_folder_path_to_workspace(folder.path());
        assert_eq!(app.workspace_sidebar.tree.len(), 1);

        // Adding the same folder again should be rejected
        app.add_folder_path_to_workspace(folder.path());
        assert_eq!(app.workspace_sidebar.tree.len(), 1);
    }

    #[test]
    fn test_app_add_nested_folder_allowed() {
        let (mut app, _dir) = app_with_workspace();
        let parent = tempfile::tempdir().unwrap();
        let child = parent.path().join("child");
        std::fs::create_dir(&child).unwrap();

        app.create_workspace("Nested Test");
        app.add_folder_path_to_workspace(parent.path());
        assert_eq!(app.workspace_sidebar.tree.len(), 1);

        // Overlapping (nested) folders are allowed; only exact match is rejected.
        app.add_folder_path_to_workspace(&child);
        assert_eq!(app.workspace_sidebar.tree.len(), 2);
    }

    #[test]
    fn test_app_add_parent_folder_of_existing_allowed() {
        let (mut app, _dir) = app_with_workspace();
        let parent = tempfile::tempdir().unwrap();
        let child = parent.path().join("child");
        std::fs::create_dir(&child).unwrap();

        app.create_workspace("Parent Test");
        app.add_folder_path_to_workspace(&child);
        assert_eq!(app.workspace_sidebar.tree.len(), 1);

        // Adding a parent that overlaps with an existing root is allowed.
        app.add_folder_path_to_workspace(parent.path());
        assert_eq!(app.workspace_sidebar.tree.len(), 2);
    }

    #[test]
    fn test_app_remove_folder_from_workspace() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();

        app.create_workspace("Remove Test");
        app.add_folder_path_to_workspace(folder.path());
        assert_eq!(app.workspace_sidebar.tree.len(), 1);

        app.remove_folder_from_workspace(folder.path());
        assert!(app.workspace_sidebar.tree.is_empty());

        // Verify persisted
        let entries = app
            .workspace_store
            .as_ref()
            .unwrap()
            .list_workspaces()
            .unwrap();
        let ws = entries.iter().find(|e| e.name == "Remove Test").unwrap();
        assert!(ws.folders.is_empty());
    }

    #[test]
    fn test_app_create_new_file_in_workspace() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();

        app.create_workspace("File Create");
        app.add_folder_path_to_workspace(folder.path());

        app.create_new_file_in_workspace(folder.path(), "hello.txt");
        assert!(folder.path().join("hello.txt").exists());
        // Tree should be updated with the new file
        let has_file = app.workspace_sidebar.tree[0]
            .entries
            .iter()
            .any(|e| e.name == "hello.txt");
        assert!(has_file, "New file should appear in tree");
    }

    #[test]
    fn test_app_create_file_already_exists() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("exists.txt"), "original").unwrap();

        app.create_workspace("Exists Test");
        app.add_folder_path_to_workspace(folder.path());

        app.create_new_file_in_workspace(folder.path(), "exists.txt");
        // File content should not be overwritten
        let content = std::fs::read_to_string(folder.path().join("exists.txt")).unwrap();
        assert_eq!(content, "original");
    }

    #[test]
    fn test_app_create_new_folder_in_workspace() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();

        app.create_workspace("Folder Create");
        app.add_folder_path_to_workspace(folder.path());

        app.create_new_folder_in_workspace(folder.path(), "subdir");
        assert!(folder.path().join("subdir").is_dir());
        let has_dir = app.workspace_sidebar.tree[0]
            .entries
            .iter()
            .any(|e| e.name == "subdir");
        assert!(has_dir, "New folder should appear in tree");
    }

    #[test]
    fn test_app_create_folder_already_exists() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        std::fs::create_dir(folder.path().join("existing")).unwrap();
        std::fs::write(folder.path().join("existing").join("keep.txt"), "keep").unwrap();

        app.create_workspace("Exists Folder");
        app.add_folder_path_to_workspace(folder.path());

        // Should not overwrite existing directory
        app.create_new_folder_in_workspace(folder.path(), "existing");
        assert!(folder.path().join("existing").join("keep.txt").exists());
    }

    #[test]
    fn test_app_rename_entry_in_workspace() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        let old_file = folder.path().join("old_name.rs");
        std::fs::write(&old_file, "fn main() {}").unwrap();

        app.create_workspace("Rename Entry");
        app.add_folder_path_to_workspace(folder.path());

        app.rename_entry_in_workspace(&old_file, "new_name.rs");
        assert!(!old_file.exists());
        assert!(folder.path().join("new_name.rs").exists());
    }

    #[test]
    fn test_app_rename_entry_target_exists() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("a.rs"), "a").unwrap();
        std::fs::write(folder.path().join("b.rs"), "b").unwrap();

        app.create_workspace("Rename Conflict");
        app.add_folder_path_to_workspace(folder.path());

        // Renaming a.rs to b.rs should fail (b.rs already exists)
        app.rename_entry_in_workspace(&folder.path().join("a.rs"), "b.rs");
        // Both files should still exist with original content
        assert_eq!(
            std::fs::read_to_string(folder.path().join("a.rs")).unwrap(),
            "a"
        );
        assert_eq!(
            std::fs::read_to_string(folder.path().join("b.rs")).unwrap(),
            "b"
        );
    }

    #[test]
    fn test_app_rename_entry_no_parent() {
        let (mut app, _dir) = app_with_workspace();
        // Renaming a root path with no parent should be a no-op
        #[cfg(unix)]
        let root = Path::new("/");
        #[cfg(windows)]
        let root = Path::new("C:\\");
        // This should just return without panicking
        app.rename_entry_in_workspace(root, "new_name");
    }

    #[test]
    fn test_app_handle_sidebar_action_close() {
        let (mut app, _dir) = app_with_workspace();
        app.create_workspace("Action Close");
        assert!(app.workspace_sidebar.visible);

        app.handle_sidebar_action(SidebarAction::CloseWorkspace);
        assert!(!app.workspace_sidebar.visible);
    }

    #[test]
    fn test_app_handle_sidebar_action_hide_keeps_workspace() {
        let (mut app, _dir) = app_with_workspace();
        app.create_workspace("Action Hide");
        assert!(app.workspace_sidebar.visible);
        let ws_id = app.workspace_sidebar.workspace_id.clone();

        app.handle_sidebar_action(SidebarAction::Hide);
        // Panel hidden, but the workspace stays loaded (unlike CloseWorkspace).
        assert!(!app.workspace_sidebar.visible);
        assert_eq!(app.workspace_sidebar.workspace_id, ws_id);
    }

    #[test]
    fn test_app_handle_sidebar_action_create() {
        let (mut app, _dir) = app_with_workspace();
        app.handle_sidebar_action(SidebarAction::CreateWorkspace);
        assert!(app.workspace_sidebar.visible);
        assert_eq!(app.workspace_sidebar.workspace_name, "New Workspace");
    }

    #[test]
    fn test_app_handle_sidebar_action_rename() {
        let (mut app, _dir) = app_with_workspace();
        app.create_workspace("Old");
        let ws_id = app.workspace_sidebar.workspace_id.clone().unwrap();

        app.handle_sidebar_action(SidebarAction::RenameWorkspace(ws_id, "Renamed".to_string()));
        assert_eq!(app.workspace_sidebar.workspace_name, "Renamed");
    }

    #[test]
    fn test_app_handle_sidebar_action_delete() {
        let (mut app, _dir) = app_with_workspace();
        app.create_workspace("To Delete");
        let ws_id = app.workspace_sidebar.workspace_id.clone().unwrap();

        app.handle_sidebar_action(SidebarAction::DeleteWorkspace(ws_id));
        assert!(!app.workspace_sidebar.visible);
    }

    #[test]
    fn test_app_handle_sidebar_action_confirm_new_file() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        app.create_workspace("File Action");
        app.add_folder_path_to_workspace(folder.path());

        app.handle_sidebar_action(SidebarAction::ConfirmNewFile(
            folder.path().to_path_buf(),
            "created.txt".to_string(),
        ));
        assert!(folder.path().join("created.txt").exists());
    }

    #[test]
    fn test_app_handle_sidebar_action_confirm_new_folder() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        app.create_workspace("Folder Action");
        app.add_folder_path_to_workspace(folder.path());

        app.handle_sidebar_action(SidebarAction::ConfirmNewFolder(
            folder.path().to_path_buf(),
            "new_dir".to_string(),
        ));
        assert!(folder.path().join("new_dir").is_dir());
    }

    #[test]
    fn test_app_handle_sidebar_action_confirm_rename() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("original.rs");
        std::fs::write(&file, "").unwrap();

        app.create_workspace("Rename Action");
        app.add_folder_path_to_workspace(folder.path());

        app.handle_sidebar_action(SidebarAction::ConfirmRenameEntry(
            file.clone(),
            "renamed.rs".to_string(),
        ));
        assert!(!file.exists());
        assert!(folder.path().join("renamed.rs").exists());
    }

    #[test]
    fn test_app_handle_sidebar_action_none_is_noop() {
        let (mut app, _dir) = app_with_workspace();
        app.create_workspace("Noop");
        let name_before = app.workspace_sidebar.workspace_name.clone();
        app.handle_sidebar_action(SidebarAction::None);
        assert_eq!(app.workspace_sidebar.workspace_name, name_before);
    }

    #[test]
    fn test_app_handle_sidebar_action_remove_folder() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        app.create_workspace("Remove Action");
        app.add_folder_path_to_workspace(folder.path());
        assert_eq!(app.workspace_sidebar.tree.len(), 1);

        app.handle_sidebar_action(SidebarAction::RemoveFolder(folder.path().to_path_buf()));
        assert!(app.workspace_sidebar.tree.is_empty());
    }

    #[test]
    fn test_app_handle_sidebar_action_reload_from_disk_surfaces_new_dir() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        app.create_workspace("Reload Action");
        app.add_folder_path_to_workspace(folder.path());
        assert_eq!(app.workspace_sidebar.tree.len(), 1);
        assert!(app.workspace_sidebar.tree[0].entries.is_empty());

        // A folder appears on disk after the workspace was loaded, the case a
        // coalesced macOS FSEvents notification can leave unlisted.
        std::fs::create_dir(folder.path().join("appeared")).unwrap();
        app.handle_sidebar_action(SidebarAction::ReloadFromDisk(folder.path().to_path_buf()));

        assert_eq!(app.workspace_sidebar.tree[0].entries.len(), 1);
        assert_eq!(app.workspace_sidebar.tree[0].entries[0].name, "appeared");
    }

    #[test]
    fn test_app_handle_sidebar_action_reload_from_disk_nested_directory() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        let sub = folder.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        app.create_workspace("Reload Nested");
        app.add_folder_path_to_workspace(folder.path());

        // `sub` is listed but its children are still lazily unloaded.
        assert_eq!(app.workspace_sidebar.tree[0].entries[0].name, "sub");
        assert!(app.workspace_sidebar.tree[0].entries[0].children.is_empty());

        // Reloading the nested directory node surfaces its new content.
        std::fs::create_dir(sub.join("deep")).unwrap();
        app.handle_sidebar_action(SidebarAction::ReloadFromDisk(sub.clone()));

        let sub_entry = &app.workspace_sidebar.tree[0].entries[0];
        assert_eq!(sub_entry.children.len(), 1);
        assert_eq!(sub_entry.children[0].name, "deep");
    }

    #[test]
    fn test_app_tick_workspace_watcher_no_watcher() {
        let (mut app, _dir) = app_with_workspace();
        // No watcher, should be a no-op
        app.tick_workspace_watcher();
        assert!(app.workspace_sidebar.tree.is_empty());
    }

    #[test]
    fn test_app_tick_workspace_watcher_no_events() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        app.create_workspace("Watcher Test");
        app.add_folder_path_to_workspace(folder.path());

        // Poll immediately: no events expected
        app.tick_workspace_watcher();
        // Should not crash or change tree (beyond initial scan)
    }

    #[test]
    fn test_app_get_cached_workspace_list() {
        let (mut app, _dir) = app_with_workspace();
        app.create_workspace("WS A");
        app.create_workspace("WS B");

        let list = app.get_cached_workspace_list().clone();
        assert_eq!(list.len(), 2);
        assert!(app.cached_workspace_list.is_some());

        // Second call returns same cached data
        let list2 = app.get_cached_workspace_list().clone();
        assert_eq!(list, list2);
    }

    #[test]
    fn test_app_invalidate_workspace_cache() {
        let (mut app, _dir) = app_with_workspace();
        app.create_workspace("Cached");
        let _ = app.get_cached_workspace_list();
        assert!(app.cached_workspace_list.is_some());

        app.invalidate_workspace_cache();
        assert!(app.cached_workspace_list.is_none());
    }

    #[test]
    fn test_app_restore_workspace_on_startup() {
        let (mut app, _dir) = app_with_workspace();
        app.create_workspace("Restore Me");
        let ws_id = app.workspace_sidebar.workspace_id.clone().unwrap();

        // Close sidebar but leave active in store
        app.workspace_sidebar.visible = false;
        app.workspace_sidebar.workspace_id = None;
        app.workspace_sidebar.workspace_name.clear();

        app.restore_workspace_on_startup();
        assert!(app.workspace_sidebar.visible);
        assert_eq!(app.workspace_sidebar.workspace_name, "Restore Me");
        assert_eq!(
            app.workspace_sidebar.workspace_id.as_deref(),
            Some(ws_id.as_str())
        );
    }

    #[test]
    fn test_app_restore_workspace_on_startup_no_active() {
        let (mut app, _dir) = app_with_workspace();
        // No active workspace set: should be a no-op
        app.restore_workspace_on_startup();
        assert!(!app.workspace_sidebar.visible);
        assert!(app.workspace_sidebar.workspace_id.is_none());
    }

    #[test]
    fn test_is_valid_simple_name_accepts_normal_names() {
        assert!(is_valid_simple_name("file.txt"));
        assert!(is_valid_simple_name("README"));
        assert!(is_valid_simple_name("my_folder"));
        assert!(is_valid_simple_name(".gitignore"));
        assert!(is_valid_simple_name("a"));
    }

    #[test]
    fn test_is_valid_simple_name_rejects_traversal() {
        assert!(!is_valid_simple_name(""));
        assert!(!is_valid_simple_name("."));
        assert!(!is_valid_simple_name(".."));
        assert!(!is_valid_simple_name("../etc/passwd"));
        assert!(!is_valid_simple_name("/etc/passwd"));
        assert!(!is_valid_simple_name("foo/bar"));
        assert!(!is_valid_simple_name("foo\\bar"));
    }

    #[test]
    fn test_is_valid_simple_name_rejects_drive_prefix() {
        assert!(!is_valid_simple_name("C:"));
        assert!(!is_valid_simple_name("C:\\Windows"));
        assert!(!is_valid_simple_name("Z:foo"));
    }

    #[test]
    fn is_valid_simple_name_rejects_a_colon_anywhere() {
        assert!(!is_valid_simple_name("notes:v2"));
        assert!(!is_valid_simple_name("a:b"));
        assert!(!is_valid_simple_name("notes:"));
        assert!(!is_valid_simple_name("a::$DATA"));
    }

    #[test]
    fn is_valid_simple_name_rejects_a_trailing_dot_or_space() {
        assert!(!is_valid_simple_name("Notes.md."));
        assert!(!is_valid_simple_name("notes."));
        assert!(!is_valid_simple_name("..."));
        assert!(!is_valid_simple_name("a "));
        assert!(!is_valid_simple_name("a. "));
        assert!(!is_valid_simple_name("a ."));
        assert!(is_valid_simple_name(".gitignore"));
        assert!(is_valid_simple_name("a.b"));
        assert!(is_valid_simple_name(" a"));
    }

    #[test]
    fn test_is_valid_simple_name_rejects_control_chars() {
        assert!(!is_valid_simple_name("foo\0bar"));
        assert!(!is_valid_simple_name("foo\nbar"));
        assert!(!is_valid_simple_name("foo\tbar"));
        assert!(!is_valid_simple_name("foo\rbar"));
    }

    #[test]
    fn test_create_new_file_rejects_invalid_name() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        app.create_workspace("Validate File");
        app.add_folder_path_to_workspace(folder.path());

        app.create_new_file_in_workspace(folder.path(), "../escape.txt");
        assert!(!folder.path().join("..").join("escape.txt").exists());
        // The original tree should be unchanged.
        let tree_len_before = app.workspace_sidebar.tree[0].entries.len();
        app.create_new_file_in_workspace(folder.path(), "/abs.txt");
        assert_eq!(app.workspace_sidebar.tree[0].entries.len(), tree_len_before);
    }

    #[test]
    fn test_create_new_folder_rejects_invalid_name() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        app.create_workspace("Validate Folder");
        app.add_folder_path_to_workspace(folder.path());

        app.create_new_folder_in_workspace(folder.path(), "../escape");
        assert!(!folder.path().join("..").join("escape").exists());
    }

    #[test]
    fn test_rename_entry_rejects_invalid_name() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("ok.txt");
        std::fs::write(&file, "x").unwrap();
        app.create_workspace("Validate Rename");
        app.add_folder_path_to_workspace(folder.path());

        app.rename_entry_in_workspace(&file, "../escape.txt");
        assert!(
            file.exists(),
            "Original file must be preserved on rejection"
        );
    }

    #[test]
    fn test_app_create_workspace_no_store() {
        let mut app = super::super::tests::test_app();
        // workspace_store is None: should return early
        app.create_workspace("No Store");
        assert!(!app.workspace_sidebar.visible);
        assert!(app.workspace_sidebar.workspace_id.is_none());
    }

    #[test]
    fn test_app_open_workspace_no_store() {
        let mut app = super::super::tests::test_app();
        app.open_workspace("some-id");
        assert!(!app.workspace_sidebar.visible);
    }

    #[test]
    fn test_app_add_folder_no_store() {
        let mut app = super::super::tests::test_app();
        let folder = tempfile::tempdir().unwrap();
        app.add_folder_path_to_workspace(folder.path());
        assert!(app.workspace_sidebar.tree.is_empty());
    }

    #[test]
    fn test_app_add_folder_no_active_workspace() {
        let (mut app, _dir) = app_with_workspace();
        // Store exists but no workspace is active
        let folder = tempfile::tempdir().unwrap();
        app.add_folder_path_to_workspace(folder.path());
        assert!(app.workspace_sidebar.tree.is_empty());
    }

    #[test]
    fn test_app_remove_folder_no_store() {
        let mut app = super::super::tests::test_app();
        app.remove_folder_from_workspace(Path::new("/nonexistent"));
        // Should not panic
    }

    #[test]
    fn test_app_rename_workspace_no_store() {
        let mut app = super::super::tests::test_app();
        app.rename_workspace("id", "name");
        // Should not panic
    }

    #[test]
    fn test_app_delete_workspace_no_store() {
        let mut app = super::super::tests::test_app();
        app.delete_workspace("id");
        // Should not panic
    }

    #[test]
    fn test_app_close_workspace_no_store() {
        let mut app = super::super::tests::test_app();
        app.close_workspace();
        // Should not panic, and store error is silently ignored
    }

    #[test]
    fn test_app_handle_sidebar_action_switch() {
        let (mut app, _dir) = app_with_workspace();
        app.create_workspace("WS One");
        app.create_workspace("WS Two");
        let entries = app
            .workspace_store
            .as_ref()
            .unwrap()
            .list_workspaces()
            .unwrap();
        let ws_one_id = entries
            .iter()
            .find(|e| e.name == "WS One")
            .unwrap()
            .id
            .clone();

        app.handle_sidebar_action(SidebarAction::SwitchWorkspace(ws_one_id));
        assert_eq!(app.workspace_sidebar.workspace_name, "WS One");
    }

    #[test]
    fn test_app_add_folder_persists_to_store() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        app.create_workspace("Persist Folder");

        app.add_folder_path_to_workspace(folder.path());

        let entries = app
            .workspace_store
            .as_ref()
            .unwrap()
            .list_workspaces()
            .unwrap();
        let ws = entries.iter().find(|e| e.name == "Persist Folder").unwrap();
        assert_eq!(ws.folders.len(), 1);
        assert_eq!(ws.folders[0], folder.path().to_string_lossy().as_ref());
    }

    #[test]
    fn test_app_toggle_hidden_files() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join(".hidden"), "").unwrap();
        std::fs::write(folder.path().join("visible.txt"), "").unwrap();

        app.create_workspace("Hidden Toggle");
        app.add_folder_path_to_workspace(folder.path());

        // Default: hidden files excluded
        assert!(!app.workspace_sidebar.show_hidden);
        assert_eq!(app.workspace_sidebar.tree[0].entries.len(), 1);
        assert_eq!(app.workspace_sidebar.tree[0].entries[0].name, "visible.txt");

        // Toggle on: hidden files included
        app.toggle_hidden_files();
        assert!(app.workspace_sidebar.show_hidden);
        assert_eq!(app.workspace_sidebar.tree[0].entries.len(), 2);
        assert!(app.workspace_sidebar.tree[0]
            .entries
            .iter()
            .any(|e| e.name == ".hidden"));

        // Toggle off: hidden files excluded again
        app.toggle_hidden_files();
        assert!(!app.workspace_sidebar.show_hidden);
        assert_eq!(app.workspace_sidebar.tree[0].entries.len(), 1);
        assert_eq!(app.workspace_sidebar.tree[0].entries[0].name, "visible.txt");
    }

    #[test]
    fn test_app_handle_sidebar_action_expand_all_queues_bulk() {
        let (mut app, _dir) = app_with_workspace();
        app.create_workspace("Expand Action");
        assert!(app.workspace_sidebar.pending_bulk_collapse.is_none());
        app.handle_sidebar_action(SidebarAction::ExpandAll);
        assert_eq!(app.workspace_sidebar.pending_bulk_collapse, Some(true));
    }

    #[test]
    fn test_app_handle_sidebar_action_collapse_all_queues_bulk() {
        let (mut app, _dir) = app_with_workspace();
        app.create_workspace("Collapse Action");
        app.handle_sidebar_action(SidebarAction::CollapseAll);
        assert_eq!(app.workspace_sidebar.pending_bulk_collapse, Some(false));
    }

    #[test]
    fn test_expand_all_does_not_pre_mutate_descendant_flags() {
        // ExpandAll/CollapseAll only affect workspace roots; descendants
        // must not be touched at action-dispatch time. Cascading expansion
        // through render_directory_entry would lazy-load the entire tree
        // and freeze the UI on large workspaces.
        use crate::workspace::tree::{EntryKind, TreeEntry};

        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        std::fs::create_dir(folder.path().join("nested")).unwrap();

        app.create_workspace("Freeze Repro");
        app.add_folder_path_to_workspace(folder.path());

        // Force the nested directory entry into a collapsed state so we can
        // detect any spurious mutation of its `expanded` flag.
        let nested_idx = app.workspace_sidebar.tree[0]
            .entries
            .iter()
            .position(|e| e.kind == EntryKind::Directory && e.name == "nested")
            .expect("nested directory should be in the scanned tree");
        app.workspace_sidebar.tree[0].entries[nested_idx].expanded = false;

        // Sanity-check that descendant flag is false before the action.
        assert!(!app.workspace_sidebar.tree[0].entries[nested_idx].expanded);

        app.handle_sidebar_action(SidebarAction::ExpandAll);

        // Action only queues the bulk flag; descendant flag must remain
        // untouched until render_tree consumes it on the root only.
        assert_eq!(app.workspace_sidebar.pending_bulk_collapse, Some(true));
        let nested: &TreeEntry = &app.workspace_sidebar.tree[0].entries[nested_idx];
        assert!(
            !nested.expanded,
            "ExpandAll must not pre-mutate descendant directory flags"
        );
    }

    #[test]
    fn test_app_handle_sidebar_action_toggle_hidden() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join(".dotfile"), "").unwrap();
        std::fs::write(folder.path().join("normal.txt"), "").unwrap();

        app.create_workspace("Toggle Action");
        app.add_folder_path_to_workspace(folder.path());

        assert!(!app.workspace_sidebar.show_hidden);
        app.handle_sidebar_action(SidebarAction::ToggleHiddenFiles);
        assert!(app.workspace_sidebar.show_hidden);
        assert_eq!(app.workspace_sidebar.tree[0].entries.len(), 2);
    }

    // ── Copy Path / Copy Contents / Open in Explorer ───────

    use crate::workspace::sidebar::CopyPathScope;

    #[test]
    fn render_relative_path_strips_workspace_prefix() {
        let root = std::path::Path::new("/proj");
        let nested = std::path::Path::new("/proj/src/main.rs");
        let rel = render_relative_path(nested, root);
        // Output uses OS-native separator (Path::display). Both 'src/main.rs'
        // and 'src\\main.rs' are accepted depending on the platform.
        assert!(rel.ends_with("main.rs"));
        assert!(rel.starts_with("src"));
    }

    #[test]
    fn render_relative_path_root_entry_returns_folder_name() {
        let root = std::path::Path::new("/proj");
        let rel = render_relative_path(root, root);
        assert_eq!(rel, "proj");
    }

    #[test]
    fn render_relative_path_falls_back_to_absolute_when_outside() {
        let root = std::path::Path::new("/workspace");
        let elsewhere = std::path::Path::new("/etc/passwd");
        let rel = render_relative_path(elsewhere, root);
        // The fallback is the absolute display string.
        assert!(rel.contains("etc") && rel.contains("passwd"));
    }

    #[test]
    fn handle_copy_path_name_scope_runs_without_panic() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("notes.md");
        std::fs::write(&file, "hello").unwrap();
        // Returns no clipboard handle in test_app; we are exercising the
        // dispatch path and confirming it completes cleanly.
        app.handle_copy_path(&file, folder.path(), CopyPathScope::Name);
    }

    #[test]
    fn handle_copy_path_refuses_control_chars_via_helper() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        let weird = folder.path().join("ok.txt");
        // The Path itself is safe; we are checking that handle_copy_path
        // is wired through copy_text_to_clipboard which rejects bad input.
        // Here we feed a hand-crafted output by going via the helper
        // directly, since file system rules prevent control chars in
        // filenames on Windows.
        let written =
            app.copy_text_to_clipboard("bad\npath", super::super::clipboard::ContentKind::Path);
        assert!(!written);
        let _ = weird; // silence unused
    }

    #[test]
    fn handle_open_in_file_explorer_refuses_non_directory() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("not_a_dir.txt");
        std::fs::write(&file, "").unwrap();
        // Should refuse silently (problem log emits warning). The fact
        // that it doesn't panic, doesn't actually invoke `opener::open`,
        // and returns is the contract.
        app.handle_open_in_file_explorer(&file);
    }

    #[test]
    fn copy_contents_below_warning_threshold_sends_worker_request() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("tiny.txt");
        std::fs::write(&file, "x").unwrap();

        app.copy_contents_warning_bytes = 1024;
        let pending_reads_before = app.io_activity.pending_reads;
        app.handle_copy_file_contents(&file, folder.path());

        assert!(app.pending_copy_contents.is_none(), "no prompt expected");
        assert_eq!(
            app.io_activity.pending_reads,
            pending_reads_before + 1,
            "a worker read was dispatched",
        );
        assert_eq!(app.pending_clipboard_reads.len(), 1);
    }

    #[test]
    fn copy_contents_at_threshold_boundary_one_byte_under_no_prompt() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("boundary.txt");
        std::fs::write(&file, "x".repeat(99)).unwrap();

        app.copy_contents_warning_bytes = 100;
        app.handle_copy_file_contents(&file, folder.path());

        assert!(
            app.pending_copy_contents.is_none(),
            "99 bytes is one under the 100-byte threshold; no prompt",
        );
    }

    #[test]
    fn copy_contents_above_threshold_opens_prompt() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("oversize.txt");
        std::fs::write(&file, "x".repeat(101)).unwrap();

        app.copy_contents_warning_bytes = 100;
        let pending_reads_before = app.io_activity.pending_reads;
        app.handle_copy_file_contents(&file, folder.path());

        assert!(app.pending_copy_contents.is_some(), "prompt expected");
        assert_eq!(
            app.io_activity.pending_reads, pending_reads_before,
            "no worker read until user confirms",
        );
    }

    #[test]
    fn copy_contents_above_hard_cap_refused_outright() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("huge.txt");
        std::fs::write(&file, "x".repeat(200)).unwrap();

        // The copy-contents cap (NOT the editor open limit) governs refusal.
        app.copy_contents_max_bytes = Some(100);
        app.copy_contents_warning_bytes = 50;
        app.handle_copy_file_contents(&file, folder.path());

        assert!(app.pending_copy_contents.is_none(), "no prompt");
        assert_eq!(app.pending_clipboard_reads.len(), 0, "no worker read");
    }

    #[test]
    fn copy_contents_above_editor_limit_but_under_copy_cap_prompts() {
        // Regression for Section 6: a file larger than the editor open limit
        // must still be copyable (with a confirm prompt) when it is under the
        // separate copy-contents cap. Previously the editor limit was reused
        // as the copy cap and refused the copy outright.
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("bigger_than_editor.txt");
        std::fs::write(&file, "x".repeat(500)).unwrap();

        app.max_file_size_bytes = Some(100); // editor open limit: must not apply
        app.copy_contents_max_bytes = Some(10_000); // copy cap: file is under it
        app.copy_contents_warning_bytes = 50; // above warn → prompt

        app.handle_copy_file_contents(&file, folder.path());

        assert!(
            app.pending_copy_contents.is_some(),
            "file under the copy cap but over the editor limit should prompt, not refuse",
        );
        assert_eq!(
            app.pending_clipboard_reads.len(),
            0,
            "not dispatched until confirmed"
        );
    }

    #[test]
    fn copy_contents_zero_warning_threshold_always_prompts() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("tiny2.txt");
        std::fs::write(&file, "x").unwrap();

        app.copy_contents_warning_bytes = 0;
        app.handle_copy_file_contents(&file, folder.path());

        assert!(
            app.pending_copy_contents.is_some(),
            "0 means always prompt — even a 1-byte file should trigger",
        );
    }

    #[test]
    fn copy_contents_directory_is_refused() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        let sub = folder.path().join("subdir");
        std::fs::create_dir(&sub).unwrap();

        app.handle_copy_file_contents(&sub, folder.path());
        // Directory is not a regular file → CC03 refusal, no worker, no prompt.
        assert!(app.pending_copy_contents.is_none());
        assert_eq!(app.pending_clipboard_reads.len(), 0);
    }

    #[test]
    fn copy_contents_nonexistent_path_is_refused() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        let missing = folder.path().join("does_not_exist.txt");

        app.handle_copy_file_contents(&missing, folder.path());
        assert!(app.pending_copy_contents.is_none());
        assert_eq!(app.pending_clipboard_reads.len(), 0);
    }

    #[test]
    fn send_copy_contents_read_tracks_in_flight_path() {
        let (mut app, _dir) = app_with_workspace();
        let path = std::path::PathBuf::from("/tmp/something.txt");
        let pending_reads_before = app.io_activity.pending_reads;
        app.send_copy_contents_read(path.clone());
        assert_eq!(app.io_activity.pending_reads, pending_reads_before + 1);
        assert!(app.pending_clipboard_reads.contains(&path));
    }

    #[cfg(unix)]
    #[test]
    fn copy_contents_symlink_escaping_workspace_is_refused() {
        let (mut app, _dir) = app_with_workspace();
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();

        let secret = outside.path().join("secret.txt");
        std::fs::write(&secret, "credentials").unwrap();

        let link = workspace.path().join("link.txt");
        std::os::unix::fs::symlink(&secret, &link).unwrap();

        app.handle_copy_file_contents(&link, workspace.path());

        assert!(app.pending_copy_contents.is_none(), "no prompt");
        assert_eq!(
            app.pending_clipboard_reads.len(),
            0,
            "containment gate must refuse before any worker request",
        );
    }

    #[cfg(unix)]
    #[test]
    fn copy_contents_symlink_inside_workspace_is_allowed() {
        let (mut app, _dir) = app_with_workspace();
        let workspace = tempfile::tempdir().unwrap();
        let target = workspace.path().join("target.txt");
        std::fs::write(&target, "ok").unwrap();
        let link = workspace.path().join("link.txt");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        app.copy_contents_warning_bytes = 1024;
        app.handle_copy_file_contents(&link, workspace.path());

        assert_eq!(
            app.pending_clipboard_reads.len(),
            1,
            "symlinks inside the workspace pass the containment check",
        );
    }

    // ── security_gate_for_copy_contents direct tests ──────────────────

    #[test]
    fn security_gate_for_copy_contents_returns_none_for_non_existent_path() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        let missing = folder.path().join("missing.txt");

        // [CC01] is the canonicalize-failure code emitted for a missing path.
        let result = assert_emits_problem_code("[CC01]", || {
            app.security_gate_for_copy_contents(&missing, folder.path())
        });
        assert!(result.is_none());
    }

    #[test]
    fn security_gate_for_copy_contents_returns_none_for_directory() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        let sub = folder.path().join("subdir");
        std::fs::create_dir(&sub).unwrap();

        // [CC03]: refused because it is not a regular file.
        let result = assert_emits_problem_code("[CC03]", || {
            app.security_gate_for_copy_contents(&sub, folder.path())
        });
        assert!(result.is_none());
    }

    #[test]
    fn security_gate_for_copy_contents_returns_none_for_path_outside_workspace() {
        let (mut app, _dir) = app_with_workspace();
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let file = outside.path().join("not_in_workspace.txt");
        std::fs::write(&file, "content").unwrap();

        // [CC02]: outside workspace containment.
        let result = assert_emits_problem_code("[CC02]", || {
            app.security_gate_for_copy_contents(&file, workspace.path())
        });
        assert!(result.is_none());
    }

    #[test]
    fn security_gate_for_copy_contents_returns_some_for_valid_file() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("ok.txt");
        std::fs::write(&file, "hello").unwrap();

        let result = app.security_gate_for_copy_contents(&file, folder.path());
        let canonical = result.expect("gate must succeed for valid in-workspace file");
        assert!(canonical.is_absolute());
        assert!(canonical.is_file());
        // The returned path is canonicalised; must equal what fs::canonicalize sees.
        assert_eq!(canonical, std::fs::canonicalize(&file).unwrap());
    }

    // ── enforce_size_caps_and_dispatch direct tests ───────────────────

    #[test]
    fn enforce_size_caps_and_dispatch_refuses_oversize() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("big.txt");
        std::fs::write(&file, "x".repeat(200)).unwrap();
        let canonical = std::fs::canonicalize(&file).unwrap();

        app.copy_contents_max_bytes = Some(100);
        app.copy_contents_warning_bytes = 50;
        // [CC04]: hard-cap refusal for an oversize file.
        let decision =
            assert_emits_problem_code("[CC04]", || app.enforce_size_caps_and_dispatch(canonical));
        assert!(matches!(decision, CopyContentsDecision::Refused));
        assert!(app.pending_copy_contents.is_none());
        assert_eq!(app.pending_clipboard_reads.len(), 0);
    }

    #[test]
    fn enforce_size_caps_and_dispatch_prompts_above_warning() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("warn.txt");
        std::fs::write(&file, "x".repeat(500)).unwrap();
        let canonical = std::fs::canonicalize(&file).unwrap();

        app.max_file_size_bytes = Some(10_000);
        app.copy_contents_warning_bytes = 100;
        let decision = app.enforce_size_caps_and_dispatch(canonical);
        assert!(matches!(decision, CopyContentsDecision::NeedsPrompt));
        assert!(app.pending_copy_contents.is_some());
        assert_eq!(
            app.pending_clipboard_reads.len(),
            0,
            "no worker read until confirm"
        );
    }

    #[test]
    fn enforce_size_caps_and_dispatch_dispatches_below_warning() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("empty.txt");
        std::fs::write(&file, "").unwrap();
        let canonical = std::fs::canonicalize(&file).unwrap();

        app.max_file_size_bytes = Some(10_000);
        app.copy_contents_warning_bytes = 1024;
        let pending_reads_before = app.io_activity.pending_reads;
        let decision = app.enforce_size_caps_and_dispatch(canonical);
        assert!(matches!(decision, CopyContentsDecision::Dispatched));
        assert!(app.pending_copy_contents.is_none());
        assert_eq!(app.pending_clipboard_reads.len(), 1);
        assert_eq!(app.io_activity.pending_reads, pending_reads_before + 1);
    }

    // ── rewrite_root_paths / rewrite_folder_strings (folder-rename reconcile) ──

    fn dir_root(path: &str) -> FolderRoot {
        FolderRoot {
            path: PathBuf::from(path),
            entries: Vec::new(),
            expanded: true,
        }
    }

    // ── copy_path_root_for (Relative-scope root resolution) ──

    #[test]
    fn copy_path_root_for_finds_single_containing_root() {
        let roots = vec![dir_root("/ws/A"), dir_root("/ws/B")];
        let got = copy_path_root_for(&roots, Path::new("/ws/A/src/main.rs"));
        assert_eq!(got, Some(Path::new("/ws/A")));
    }

    #[test]
    fn copy_path_root_for_prefers_longest_prefix_when_nested() {
        // Both /ws/A and /ws/A/sub are open; a file under sub resolves to sub.
        let roots = vec![dir_root("/ws/A"), dir_root("/ws/A/sub")];
        let got = copy_path_root_for(&roots, Path::new("/ws/A/sub/file.txt"));
        assert_eq!(got, Some(Path::new("/ws/A/sub")));
    }

    #[test]
    fn copy_path_root_for_returns_none_when_outside_all_roots() {
        let roots = vec![dir_root("/ws/A")];
        let got = copy_path_root_for(&roots, Path::new("/etc/passwd"));
        assert_eq!(got, None);
    }

    #[test]
    fn copy_path_root_for_empty_roots_is_none() {
        let roots: Vec<FolderRoot> = Vec::new();
        let got = copy_path_root_for(&roots, Path::new("/ws/A/x"));
        assert_eq!(got, None);
    }

    #[test]
    fn copy_path_root_for_matches_root_path_exactly() {
        // The file path *is* a root path (degenerate, but well-defined).
        let roots = vec![dir_root("/ws/A")];
        let got = copy_path_root_for(&roots, Path::new("/ws/A"));
        assert_eq!(got, Some(Path::new("/ws/A")));
    }

    #[test]
    fn copy_path_root_for_ignores_sibling_prefix() {
        // `/ws/ab` is not under `/ws/a` (component-wise `starts_with`).
        let roots = vec![dir_root("/ws/a")];
        let got = copy_path_root_for(&roots, Path::new("/ws/ab/file.txt"));
        assert_eq!(got, None);
    }

    #[test]
    fn rewrite_root_paths_updates_exact_root_only() {
        let mut roots = vec![dir_root("/ws/C"), dir_root("/ws/D")];
        let changed = rewrite_root_paths(&mut roots, Path::new("/ws/C"), Path::new("/ws/X"));
        assert_eq!(changed, 1);
        assert_eq!(roots[0].path, PathBuf::from("/ws/X"));
        assert_eq!(
            roots[1].path,
            PathBuf::from("/ws/D"),
            "unrelated root untouched"
        );
    }

    #[test]
    fn rewrite_root_paths_rewrites_nested_root() {
        // Renaming A also moves the C root that lives under it (A/C → X/C).
        let mut roots = vec![dir_root("/ws/A/C")];
        let changed = rewrite_root_paths(&mut roots, Path::new("/ws/A"), Path::new("/ws/X"));
        assert_eq!(changed, 1);
        assert_eq!(roots[0].path, Path::new("/ws/X").join("C"));
    }

    #[test]
    fn rewrite_root_paths_ignores_sibling_prefix() {
        // `/ws/ab` must not match a rename of `/ws/a` (component-wise prefix).
        let mut roots = vec![dir_root("/ws/ab")];
        let changed = rewrite_root_paths(&mut roots, Path::new("/ws/a"), Path::new("/ws/z"));
        assert_eq!(changed, 0);
        assert_eq!(roots[0].path, PathBuf::from("/ws/ab"));
    }

    #[test]
    fn rewrite_folder_strings_matches_root_path_semantics() {
        let mut folders = vec![
            "/ws/C".to_string(),
            "/ws/A/C".to_string(),
            "/ws/ab".to_string(),
        ];
        rewrite_folder_strings(&mut folders, Path::new("/ws/A"), Path::new("/ws/X"));
        assert_eq!(folders[0], "/ws/C", "not under A");
        assert_eq!(
            folders[1],
            Path::new("/ws/X").join("C").to_string_lossy(),
            "nested rewritten",
        );
        assert_eq!(folders[2], "/ws/ab", "sibling prefix untouched");
    }

    /// An App over a workspace store on `SharedMemoryStorage`, with a
    /// workspace named `name` created and active.
    fn app_on_switchable_store(name: &str) -> (App, SharedMemoryStorage, String) {
        let storage = SharedMemoryStorage::new();
        let mut app = super::super::tests::test_app();
        app.workspace_store =
            Some(WorkspaceStore::from_database(storage.open_database().unwrap()).unwrap());
        app.create_workspace(name);
        let ws_id = app.workspace_sidebar.workspace_id.clone().unwrap();
        (app, storage, ws_id)
    }

    /// Drops the App's store (poisoned by an injected failure), switches
    /// reads back on and returns workspace `id` as a fresh database reads it.
    fn stored_workspace(app: &mut App, storage: &SharedMemoryStorage, id: &str) -> WorkspaceEntry {
        drop(app.workspace_store.take());
        storage.fail_reads(false);
        WorkspaceStore::from_database(storage.open_database().unwrap())
            .unwrap()
            .list_workspaces()
            .unwrap()
            .into_iter()
            .find(|e| e.id == id)
            .unwrap()
    }

    #[test]
    fn add_folder_is_not_shown_when_the_workspace_cant_be_saved() {
        let (mut app, storage, ws_id) = app_on_switchable_store("AddUnsaved");
        let kept = tempfile::tempdir().unwrap();
        let added = tempfile::tempdir().unwrap();
        app.add_folder_path_to_workspace(kept.path());
        let needle = format!(
            "'{}' was not added: the workspace couldn't be saved",
            added.path().display()
        );
        storage.fail_reads(true);

        assert_emits_problem_code(&needle, || app.add_folder_path_to_workspace(added.path()));

        assert_eq!(app.workspace_sidebar.tree.len(), 1);
        let stored = stored_workspace(&mut app, &storage, &ws_id);
        assert_eq!(stored.folders, vec![kept.path().to_string_lossy()]);
    }

    #[test]
    fn remove_folder_keeps_the_folder_when_the_workspace_cant_be_saved() {
        let (mut app, storage, ws_id) = app_on_switchable_store("RemoveUnsaved");
        let folder = tempfile::tempdir().unwrap();
        app.add_folder_path_to_workspace(folder.path());
        let needle = format!("'{}' was not removed", folder.path().display());
        storage.fail_reads(true);

        assert_emits_problem_code(&needle, || app.remove_folder_from_workspace(folder.path()));

        assert_eq!(app.workspace_sidebar.tree.len(), 1);
        assert_eq!(app.workspace_sidebar.tree[0].path, folder.path());
        let stored = stored_workspace(&mut app, &storage, &ws_id);
        assert_eq!(stored.folders, vec![folder.path().to_string_lossy()]);
    }

    #[test]
    fn rename_workspace_keeps_the_old_name_when_it_cant_be_saved() {
        let (mut app, storage, ws_id) = app_on_switchable_store("RenameUnsaved");
        let new_name = "RenameUnsaved renamed while reads fail";
        storage.fail_reads(true);

        assert_emits_problem_code(&format!("was not renamed to '{new_name}'"), || {
            app.rename_workspace(&ws_id, new_name)
        });

        assert_eq!(app.workspace_sidebar.workspace_name, "RenameUnsaved");
        assert_eq!(
            stored_workspace(&mut app, &storage, &ws_id).name,
            "RenameUnsaved"
        );
    }

    // ── propagate_root_rename (folder that is a workspace root) ───────

    #[test]
    fn root_rename_reports_when_the_new_path_cant_be_saved() {
        let (mut app, storage, ws_id) = app_on_switchable_store("RootRenameUnsaved");
        let parent = tempfile::tempdir().unwrap();
        let old = parent.path().join("proj");
        std::fs::create_dir(&old).unwrap();
        app.add_folder_path_to_workspace(&old);
        let new = parent.path().join("renamed");
        let needle = format!(
            "earlier paths as unavailable; remove each unavailable folder and add '{}'.",
            new.display()
        );
        storage.fail_reads(true);

        assert_emits_problem_code(&needle, || app.rename_entry_in_workspace(&old, "renamed"));

        assert_eq!(app.workspace_sidebar.tree[0].path, new);
        let stored = stored_workspace(&mut app, &storage, &ws_id);
        assert_eq!(stored.folders, vec![old.to_string_lossy()]);
    }

    #[test]
    fn root_rename_names_every_moved_root_when_the_save_fails() {
        let (mut app, storage, ws_id) = app_on_switchable_store("NestedRootRenameUnsaved");
        let parent = tempfile::tempdir().unwrap();
        let sub = parent.path().join("sub");
        let roots = [parent.path().to_path_buf(), sub.join("a"), sub.join("b")];
        std::fs::create_dir_all(&roots[1]).unwrap();
        std::fs::create_dir_all(&roots[2]).unwrap();
        for root in &roots {
            app.add_folder_path_to_workspace(root);
        }
        app.workspace_sidebar.watcher = None;
        let moved = parent.path().join("sub2");
        let needle = format!(
            "add '{}', '{}'.",
            moved.join("a").display(),
            moved.join("b").display()
        );
        storage.fail_reads(true);

        assert_emits_problem_code(&needle, || app.rename_entry_in_workspace(&sub, "sub2"));

        let stored = stored_workspace(&mut app, &storage, &ws_id);
        assert_eq!(
            stored.folders,
            roots
                .iter()
                .map(|r| r.to_string_lossy())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn rename_root_folder_repoints_tree_selection_and_store() {
        let (mut app, _dir) = app_with_workspace();
        let parent = tempfile::tempdir().unwrap();
        let old = parent.path().join("proj");
        std::fs::create_dir(&old).unwrap();
        std::fs::write(old.join("a.txt"), "x").unwrap();

        app.create_workspace("RenameRoot");
        let ws_id = app.workspace_sidebar.workspace_id.clone().unwrap();
        app.add_folder_path_to_workspace(&old);
        app.workspace_sidebar.selected = Some(crate::workspace::sidebar::SelectedNode {
            root_index: 0,
            path: old.clone(),
        });

        app.rename_entry_in_workspace(&old, "renamed");
        let new = parent.path().join("renamed");

        assert!(new.is_dir() && !old.exists(), "renamed on disk");
        assert_eq!(
            app.workspace_sidebar.tree[0].path, new,
            "live root re-pointed"
        );
        assert_eq!(
            app.workspace_sidebar.selected.as_ref().unwrap().path,
            new,
            "selection follows the renamed root",
        );

        // The persisted folder list is rewritten through the same store.
        let store = app.workspace_store.as_ref().unwrap();
        let ws = store
            .list_workspaces()
            .unwrap()
            .into_iter()
            .find(|e| e.id == ws_id)
            .unwrap();
        assert!(
            ws.folders.iter().any(|f| Path::new(f) == new),
            "store reflects the new root path",
        );
    }

    #[test]
    fn rename_root_folder_rebases_child_selection() {
        let (mut app, _dir) = app_with_workspace();
        let parent = tempfile::tempdir().unwrap();
        let old = parent.path().join("proj");
        std::fs::create_dir(&old).unwrap();
        std::fs::write(old.join("a.txt"), "x").unwrap();

        app.create_workspace("RebaseChild");
        app.add_folder_path_to_workspace(&old);
        app.workspace_sidebar.selected = Some(crate::workspace::sidebar::SelectedNode {
            root_index: 0,
            path: old.join("a.txt"),
        });

        app.rename_entry_in_workspace(&old, "renamed");
        let new = parent.path().join("renamed");

        assert_eq!(
            app.workspace_sidebar.selected.as_ref().unwrap().path,
            new.join("a.txt"),
            "a child of the renamed root is re-based under the new path",
        );
    }

    // ── open tabs follow a sidebar rename ─────────────────────────────

    /// Builds an app whose active workspace holds a fresh folder containing
    /// the file `name`. Returns the app, its store dir, the folder, and the
    /// file path; both temp dirs must outlive the test.
    fn app_with_workspace_file(name: &str) -> (App, tempfile::TempDir, tempfile::TempDir, PathBuf) {
        let (mut app, store_dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join(name);
        std::fs::write(&file, "original").unwrap();
        app.create_workspace("Open Tab Rename");
        app.add_folder_path_to_workspace(folder.path());
        (app, store_dir, folder, file)
    }

    /// File paths of every open tab, in tab order (untitled tabs skipped).
    fn open_tab_paths(app: &App) -> Vec<PathBuf> {
        app.tabs
            .documents
            .iter()
            .filter_map(|d| d.file_path.clone())
            .collect()
    }

    #[test]
    fn rename_entry_retargets_open_tab_so_save_writes_new_file() {
        let (mut app, _store, folder, old) = app_with_workspace_file("notes.md");
        app.tabs.open_file(&old).unwrap();
        app.tabs.active_doc_mut().insert_text("edited ");

        app.rename_entry_in_workspace(&old, "ideas.md");
        app.tabs.active_doc_mut().save().unwrap();

        assert!(!old.exists(), "saving must not recreate the old file");
        assert_eq!(
            std::fs::read_to_string(folder.path().join("ideas.md")).unwrap(),
            "edited original",
        );
    }

    #[test]
    fn renaming_from_the_sidebar_never_asks_about_the_old_path() {
        let (mut app, _store, _folder, old) = app_with_workspace_file("asked.md");
        app.tabs.open_file(&old).unwrap();
        let mut monitor = crate::app::LiveMonitorController::due();

        app.rename_entry_in_workspace(&old, "renamed.md");
        monitor.tick(&mut app.tabs, &[], None);

        assert_eq!(app.tabs.active_doc().external_change, None);
        assert!(!monitor.wants_poll_soon());
    }

    fn dir_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn case_insensitive(dir: &Path) -> bool {
        std::fs::write(dir.join("probe"), b"").unwrap();
        let insensitive = dir.join("PROBE").exists();
        std::fs::remove_file(dir.join("probe")).unwrap();
        insensitive
    }

    #[test]
    fn rename_entry_changes_only_the_case_and_the_tab_follows() {
        let (mut app, _store, folder, old) = app_with_workspace_file("notes.md");
        app.tabs.open_file(&old).unwrap();

        app.rename_entry_in_workspace(&old, "Notes.md");

        assert_eq!(dir_names(folder.path()), vec!["Notes.md".to_string()]);
        assert_eq!(app.tabs.active_doc().title, "Notes.md");
    }

    #[test]
    fn rename_entry_onto_a_name_another_entry_holds_is_refused() {
        let (mut app, _store, folder, notes) = app_with_workspace_file("notes.md");
        let (source, holder) = if case_insensitive(folder.path()) {
            (folder.path().join("bar.md"), notes.clone())
        } else {
            (notes.clone(), folder.path().join("Notes.md"))
        };
        std::fs::write(&source, "source").unwrap();
        std::fs::write(&holder, "holder").unwrap();

        app.rename_entry_in_workspace(&source, "Notes.md");

        assert_eq!(std::fs::read_to_string(&source).unwrap(), "source");
        assert_eq!(std::fs::read_to_string(&holder).unwrap(), "holder");
    }

    #[test]
    fn rename_entry_refuses_a_name_ending_in_a_dot() {
        let (mut app, _store, folder, notes) = app_with_workspace_file("notes.md");
        app.tabs.open_file(&notes).unwrap();

        assert_emits_problem_code("end with '.' or a space", || {
            app.rename_entry_in_workspace(&notes, "Notes.md.");
        });

        assert_eq!(dir_names(folder.path()), vec!["notes.md".to_string()]);
        assert_eq!(open_tab_paths(&app), vec![notes]);
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn rename_entry_refuses_when_the_existing_target_cant_be_compared() {
        let (mut app, _store, folder, notes) = app_with_workspace_file("notes.md");
        let missing = folder.path().join("gone.md");
        assert!(case_insensitive(folder.path()));

        assert_emits_problem_code("Couldn't check", || {
            app.rename_entry_in_workspace(&missing, "NOTES.md");
        });
        assert_eq!(std::fs::read_to_string(&notes).unwrap(), "original");
    }

    #[cfg(windows)]
    #[test]
    fn rename_entry_refuses_a_name_windows_cant_check() {
        let (mut app, _store, _folder, notes) = app_with_workspace_file("notes.md");

        assert_emits_problem_code("Couldn't check", || {
            app.rename_entry_in_workspace(&notes, "what?.md");
        });
        assert!(notes.exists());
    }

    #[cfg(unix)]
    #[test]
    fn rename_entry_refuses_when_the_target_cant_be_stat_ed() {
        use std::os::unix::fs::PermissionsExt;

        struct RestoreMode<'a>(&'a Path);
        impl Drop for RestoreMode<'_> {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(self.0, std::fs::Permissions::from_mode(0o700));
            }
        }

        let (mut app, _store, folder, notes) = app_with_workspace_file("notes.md");
        std::fs::set_permissions(folder.path(), std::fs::Permissions::from_mode(0o600)).unwrap();
        let _restore = RestoreMode(folder.path());
        assert!(folder.path().join("ideas.md").try_exists().is_err());

        assert_emits_problem_code("Couldn't check", || {
            app.rename_entry_in_workspace(&notes, "ideas.md");
        });
    }

    #[test]
    fn rename_entry_moves_its_recent_files_entry() {
        let (mut app, _store, folder, old) = app_with_workspace_file("notes.md");
        app.recent_files.track(&old);

        app.rename_entry_in_workspace(&old, "ideas.md");

        let expected = std::fs::canonicalize(folder.path().join("ideas.md")).unwrap();
        assert_eq!(app.recent_files.files, vec![expected]);
    }

    #[test]
    fn complete_case_only_rename_reports_a_rename_that_didnt_happen() {
        let old = Path::new("/w/notes.md");

        assert!(complete_case_only_rename(old, Ok(true)));
        assert!(!complete_case_only_rename(old, Ok(false)));
        assert!(!complete_case_only_rename(
            old,
            Err(std::io::Error::other("listing failed"))
        ));
    }

    #[test]
    fn rename_entry_updates_open_tab_title() {
        let (mut app, _store, _folder, old) = app_with_workspace_file("notes.md");
        app.tabs.open_file(&old).unwrap();

        app.rename_entry_in_workspace(&old, "ideas.md");

        assert_eq!(app.tabs.active_doc().title, "ideas.md");
    }

    #[test]
    fn rename_folder_retargets_open_tab_under_it() {
        let (mut app, _store) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        let docs = folder.path().join("docs");
        std::fs::create_dir(&docs).unwrap();
        std::fs::write(docs.join("a.md"), "a").unwrap();
        app.create_workspace("Folder Rename");
        app.add_folder_path_to_workspace(folder.path());
        app.tabs.open_file(&docs.join("a.md")).unwrap();

        app.rename_entry_in_workspace(&docs, "renamed");

        assert_eq!(
            open_tab_paths(&app),
            vec![folder.path().join("renamed").join("a.md")],
        );
    }

    #[test]
    fn rename_entry_retargets_tab_opened_by_canonical_path() {
        let (mut app, _store, folder, old) = app_with_workspace_file("notes.md");
        app.tabs
            .open_file(&std::fs::canonicalize(&old).unwrap())
            .unwrap();

        app.rename_entry_in_workspace(&old, "ideas.md");

        assert_eq!(
            open_tab_paths(&app),
            vec![std::fs::canonicalize(folder.path())
                .unwrap()
                .join("ideas.md")],
        );
    }

    #[test]
    fn rename_entry_refused_when_target_open_in_tab() {
        let (mut app, _store, folder, old) = app_with_workspace_file("notes.md");
        let target = folder.path().join("ideas.md");
        std::fs::write(&target, "other").unwrap();
        app.tabs.open_file(&target).unwrap();
        app.tabs.open_file(&old).unwrap();
        std::fs::remove_file(&target).unwrap();

        assert_emits_problem_code("is open in a tab", || {
            app.rename_entry_in_workspace(&old, "ideas.md");
        });

        assert!(old.exists(), "a refused rename leaves the file in place");
        assert_eq!(open_tab_paths(&app), vec![target, old]);
    }

    #[test]
    fn rename_entry_refused_when_target_open_in_tab_by_canonical_path() {
        let (mut app, _store, folder, old) = app_with_workspace_file("notes.md");
        let target = folder.path().join("ideas.md");
        std::fs::write(&target, "other").unwrap();
        let canonical_target = std::fs::canonicalize(&target).unwrap();
        app.tabs.open_file(&canonical_target).unwrap();
        app.tabs.open_file(&old).unwrap();
        std::fs::remove_file(&target).unwrap();

        assert_emits_problem_code("is open in a tab", || {
            app.rename_entry_in_workspace(&old, "ideas.md");
        });

        assert!(old.exists(), "a refused rename leaves the file in place");
        assert_eq!(open_tab_paths(&app), vec![canonical_target, old]);
    }

    #[test]
    fn rename_entry_failure_leaves_open_tab_on_old_path() {
        let (mut app, _store, folder, old) = app_with_workspace_file("notes.md");
        std::fs::write(folder.path().join("ideas.md"), "taken").unwrap();
        app.tabs.open_file(&old).unwrap();

        app.rename_entry_in_workspace(&old, "ideas.md");

        assert_eq!(open_tab_paths(&app), vec![old]);
    }

    #[test]
    fn rebased_path_equal_path_returns_new_without_trailing_separator() {
        let rebased = rebased_path(
            Path::new("/ws/notes.md"),
            Path::new("/ws/notes.md"),
            Path::new("/ws/ideas.md"),
        );

        assert_eq!(rebased.unwrap().as_os_str(), OsStr::new("/ws/ideas.md"));
    }

    #[test]
    fn rebased_path_child_is_rejoined_under_new() {
        let rebased = rebased_path(
            Path::new("/ws/docs/a.md"),
            Path::new("/ws/docs"),
            Path::new("/ws/renamed"),
        );

        assert_eq!(rebased, Some(Path::new("/ws/renamed").join("a.md")));
    }

    #[test]
    fn rebased_path_sibling_sharing_a_name_prefix_is_unaffected() {
        let rebased = rebased_path(
            Path::new("/ws/notes.md.bak"),
            Path::new("/ws/notes.md"),
            Path::new("/ws/ideas.md"),
        );

        assert_eq!(rebased, None);
    }

    #[test]
    fn rebased_path_unrelated_path_is_unaffected() {
        let rebased = rebased_path(
            Path::new("/other/a.md"),
            Path::new("/ws/notes.md"),
            Path::new("/ws/ideas.md"),
        );

        assert_eq!(rebased, None);
    }

    #[test]
    fn canonical_rename_pair_joins_names_onto_canonical_parent() {
        let pair = canonical_rename_pair(
            Path::new("/raw"),
            Ok(PathBuf::from("/canon")),
            OsStr::new("notes.md"),
            "ideas.md",
        );

        assert_eq!(
            pair,
            (
                Path::new("/canon").join("notes.md"),
                Path::new("/canon").join("ideas.md"),
            ),
        );
    }

    #[test]
    fn canonical_rename_pair_falls_back_to_raw_parent_on_error() {
        let pair = canonical_rename_pair(
            Path::new("/raw"),
            Err(std::io::Error::other("canonicalize failed")),
            OsStr::new("notes.md"),
            "ideas.md",
        );

        assert_eq!(
            pair,
            (
                Path::new("/raw").join("notes.md"),
                Path::new("/raw").join("ideas.md"),
            ),
        );
    }

    #[test]
    fn handle_copy_path_full_scope_runs_without_panic() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("notes.md");
        std::fs::write(&file, "hello").unwrap();
        // `test_app` returns no clipboard handle; we exercise the Full-scope
        // dispatch path and confirm it completes cleanly.
        app.handle_copy_path(&file, folder.path(), CopyPathScope::Full);
    }

    #[test]
    fn handle_copy_path_relative_scope_runs_without_panic() {
        let (mut app, _dir) = app_with_workspace();
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("sub").join("notes.md");
        // Relative scope routes through `render_relative_path`.
        app.handle_copy_path(&file, folder.path(), CopyPathScope::Relative);
    }
}
