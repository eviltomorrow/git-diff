use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::align::{AlignedRow, align_rows, fold_runs, hunk_index, hunk_starts, plain_rows};
use crate::git::GitFacade;
use crate::model::{ChangedFile, CommitEntry, ComparisonMode};
use crate::tree::{self, SortMode, TreeNode, VisibleRow};

pub const LINE_LIMIT: usize = 50_000;
pub const FOLD_MIN: usize = 10;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Focus {
    FileList,
    Diff,
}

pub enum Overlay {
    CommitPicker {
        commits: Vec<CommitEntry>,
        cursor: usize,
        /// Scroll offset of the preview pane showing the selected commit's
        /// full message (PageUp/PageDown).
        preview_scroll: usize,
    },
    Help,
}

/// One rendered row in the diff area after unchanged-run folding. `Content`
/// points at a raw `diff_rows` index; `Fold` is the `⋯ N 行未改动` marker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectedRow {
    Content(usize),
    Fold { hidden: usize },
}

/// Per-mode navigation snapshot. Owns the field list and the capture/apply
/// behaviour, so adding a navigation field means one edit here plus its
/// capture/apply arms — the mapping never lives in two places.
#[derive(Clone, Default)]
pub struct ModeState {
    /// Path of the selected visible row (file or directory). Indexes are
    /// meaningless across modes since the file sets differ.
    selected_path: Option<String>,
    list_scroll: usize,
    collapsed: HashSet<String>,
    selected_commit: Option<String>,
    diff_vscroll: usize,
    diff_hscroll: usize,
    diff_cursor: usize,
    fold_unchanged: bool,
}

impl ModeState {
    fn capture(&self, ctrl: &Controller<'_>) -> ModeState {
        let selected_path = ctrl.visible_rows().get(ctrl.cursor).map(|r| match r {
            VisibleRow::File { file, .. } => file.path.clone(),
            VisibleRow::Dir { path, .. } => path.clone(),
        });
        ModeState {
            selected_path,
            list_scroll: ctrl.list_scroll,
            collapsed: ctrl.collapsed.clone(),
            selected_commit: ctrl.selected_commit.clone(),
            diff_vscroll: ctrl.diff_vscroll,
            diff_hscroll: ctrl.diff_hscroll,
            diff_cursor: ctrl.diff_cursor,
            fold_unchanged: ctrl.fold_unchanged,
        }
    }

    fn apply(&self, ctrl: &mut Controller<'_>) {
        ctrl.collapsed = self.collapsed.clone();
        let saved_path = self.selected_path.clone();
        if let Some(path) = saved_path {
            let rows = ctrl.visible_rows();
            if let Some(ri) = rows.iter().position(|r| match r {
                VisibleRow::File { file, .. } => file.path == path,
                VisibleRow::Dir { path: p, .. } => *p == path,
            }) {
                ctrl.cursor = ri;
                ctrl.list_scroll = self.list_scroll;
            }
        }
        ctrl.diff_vscroll = self.diff_vscroll;
        ctrl.diff_hscroll = self.diff_hscroll;
        ctrl.diff_cursor = self.diff_cursor;
        ctrl.fold_unchanged = self.fold_unchanged;
    }
}

pub struct Controller<'a> {
    pub facade: GitFacade<'a>,
    pub repo_path: PathBuf,
    pub has_commits: bool,
    /// Current git branch (e.g. `main`), or `None` on a detached HEAD.
    pub branch: Option<String>,
    pub mode: ComparisonMode,
    pub selected_commit: Option<String>,
    mode_state: [ModeState; 4],
    pub files: Vec<ChangedFile>,
    /// Cached file tree, rebuilt only when `files` changes (on reload).
    tree_cache: Vec<TreeNode>,
    pub collapsed: HashSet<String>,
    pub cursor: usize,
    pub list_scroll: usize,
    pub diff_rows: Vec<AlignedRow>,
    pub diff_file: Option<ChangedFile>,
    pub diff_vscroll: usize,
    pub diff_hscroll: usize,
    pub diff_cursor: usize,
    pub fold_unchanged: bool,
    /// Unchanged runs (keyed by their raw start row) that were explicitly
    /// revealed while global folding is on, e.g. by `g` or diff search.
    expanded_runs: HashSet<usize>,
    pub hunk_idx: usize,
    pub hunk_count: usize,
    pub filter: Option<String>,
    /// Selection to restore when the current filter is cancelled (Esc).
    filter_restore: Option<Option<String>>,
    /// Diff-internal search buffer (feature `f`), None when not searching.
    pub search: Option<String>,
    /// Line-number jump buffer (feature `g`), None when not active.
    pub goto: Option<String>,
    /// Skip whitespace-only changes when aligning the diff (`w`).
    pub ignore_whitespace: bool,
    /// Sibling ordering for the file list.
    pub sort: SortMode,
    /// Whether the file-list sidebar is shown. The list keeps its selection
    /// while hidden, so toggling it back restores the same file.
    pub sidebar_visible: bool,
    pub overlay: Option<Overlay>,
    /// Full commit messages fetched for the commit picker preview, keyed by
    /// short hash, so moving through the list doesn't re-run git.
    pub commit_messages: HashMap<String, String>,
    /// Visible rows of the commit-picker preview pane, used as the PgUp/PgDn
    /// scroll step. Set by the renderer each frame the picker is open.
    pub commit_preview_viewport: usize,
    /// Largest valid preview scroll offset (content rows minus viewport), set
    /// by the renderer so PgDn can't scroll past the end.
    pub commit_preview_max_scroll: usize,
    pub focus: Focus,
    pub diff_viewport: usize,
    pub diff_hviewport: usize,
    pub diff_max_line_w: usize,
    pub list_viewport: usize,
    pub loading: bool,
    pub status: String,
    /// Whether `status` is an error (red) or an informational message (green).
    pub status_is_error: bool,
}

impl<'a> Controller<'a> {
    pub fn new(
        facade: GitFacade<'a>,
        repo_path: PathBuf,
        has_commits: bool,
        initial_commit: Option<String>,
    ) -> Result<Self> {
        let mut ctrl = Self {
            facade,
            repo_path,
            has_commits,
            branch: None,
            mode: if initial_commit.is_some() {
                ComparisonMode::CommitVsHead
            } else {
                ComparisonMode::WorkingVsHead
            },
            selected_commit: initial_commit.clone(),
            mode_state: std::array::from_fn(|_| ModeState::default()),
            files: Vec::new(),
            tree_cache: Vec::new(),
            collapsed: HashSet::new(),
            cursor: 0,
            list_scroll: 0,
            diff_rows: Vec::new(),
            diff_file: None,
            diff_vscroll: 0,
            diff_hscroll: 0,
            diff_cursor: 0,
            fold_unchanged: false,
            expanded_runs: HashSet::new(),
            hunk_idx: 0,
            hunk_count: 0,
            filter: None,
            filter_restore: None,
            search: None,
            goto: None,
            ignore_whitespace: false,
            sort: SortMode::Path,
            sidebar_visible: true,
            overlay: None,
            commit_messages: HashMap::new(),
            commit_preview_viewport: 0,
            commit_preview_max_scroll: 0,
            focus: Focus::FileList,
            diff_viewport: 0,
            diff_hviewport: 0,
            diff_max_line_w: 0,
            list_viewport: 0,
            loading: false,
            status: String::new(),
            status_is_error: false,
        };
        if let Some(c) = &ctrl.selected_commit {
            ctrl.mode_state[ctrl.mode_index(ComparisonMode::CommitVsHead)].selected_commit =
                Some(c.clone());
        }
        ctrl.branch = ctrl.facade.current_branch().ok().flatten();
        ctrl.reload(false)?;
        Ok(ctrl)
    }

    pub fn reload(&mut self, keep_state: bool) -> Result<()> {
        self.loading = true;
        self.status = "loading...".into();
        self.status_is_error = false;
        // the branch can change while the tool is running (external checkout)
        self.branch = self.facade.current_branch().ok().flatten();
        self.has_commits = self.facade.has_commits();
        let prev = self.selected_path();
        let result = match self.mode {
            ComparisonMode::CommitVsHead => {
                if let Some(commit) = &self.selected_commit {
                    self.facade.changed_files_between(commit)
                } else {
                    Ok(Vec::new())
                }
            }
            ComparisonMode::WorkingVsHead if !self.has_commits => {
                let mut files = self.facade.changed_files_from_empty_tree()?;
                let untracked = self.facade.untracked_files()?;
                files.extend(untracked);
                Ok(files)
            }
            ComparisonMode::WorkingVsHead => {
                let mut files = self.facade.changed_files(self.mode)?;
                let untracked = self.facade.untracked_files()?;
                files.extend(untracked);
                Ok(files)
            }
            _ => self.facade.changed_files(self.mode),
        };
        self.loading = false;
        match result {
            Ok(files) => {
                self.files = files;
                self.rebuild_tree();
                if keep_state {
                    if !self.restore_selection(prev.as_deref()) {
                        self.cursor = 0;
                        self.list_scroll = 0;
                    }
                } else {
                    self.cursor = 0;
                    self.list_scroll = 0;
                    self.collapsed.clear();
                }
                self.status.clear();
                self.status_is_error = false;
                self.load_diff();
                Ok(())
            }
            Err(e) => {
                self.status = format!("刷新失败: {}", e);
                self.status_is_error = true;
                Ok(())
            }
        }
    }

    /// Path of the selected visible row, file or directory.
    fn selected_path(&self) -> Option<String> {
        self.visible_rows().get(self.cursor).map(|r| match r {
            VisibleRow::File { file, .. } => file.path.clone(),
            VisibleRow::Dir { path, .. } => path.clone(),
        })
    }

    /// Move the cursor back to `path` (file or directory). Returns false when
    /// the row no longer exists.
    fn restore_selection(&mut self, path: Option<&str>) -> bool {
        let Some(path) = path else {
            self.cursor = 0;
            self.list_scroll = 0;
            return true;
        };
        let rows = self.visible_rows();
        if let Some(idx) = rows.iter().position(|r| match r {
            VisibleRow::File { file, .. } => file.path == path,
            VisibleRow::Dir { path: p, .. } => p == path,
        }) {
            self.cursor = idx;
            self.list_scroll = idx.saturating_sub(10);
            true
        } else {
            false
        }
    }

    pub fn visible_rows(&self) -> Vec<VisibleRow> {
        let filter = self.filter.as_deref();
        let collapsed = if filter.is_some() {
            &HashSet::new()
        } else {
            &self.collapsed
        };
        match filter.filter(|f| !f.trim().is_empty()) {
            None => tree::visible_rows(&self.tree_cache, collapsed),
            Some(f) => {
                // optional leading `!` inverts the match; otherwise a
                // case-insensitive substring match on the file path. Directories
                // are kept only when a descendant matches (empty dirs hide).
                let (negate, pat) = match f.strip_prefix('!') {
                    Some(rest) => (true, rest),
                    None => (false, f),
                };
                let pat = pat.to_lowercase();
                tree::filtered_rows(&self.tree_cache, &|file: &ChangedFile| {
                    let m = file.path.to_lowercase().contains(&pat);
                    if negate { !m } else { m }
                })
            }
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        if self.loading {
            return;
        }
        if self.overlay.is_some() {
            self.handle_overlay_key(key);
            return;
        }
        // while filtering, printable characters feed the filter instead of
        // triggering global shortcuts (l/n/z/r/1/2/3...)
        if self.filter.is_some() {
            match (key.code, key.modifiers) {
                (KeyCode::Char(c), KeyModifiers::NONE) => {
                    self.filter.as_mut().unwrap().push(c);
                    self.preview_first_filtered_file();
                    return;
                }
                (KeyCode::Backspace, _) => {
                    self.filter.as_mut().unwrap().pop();
                    self.preview_first_filtered_file();
                    return;
                }
                (KeyCode::Esc, _) => {
                    self.filter = None;
                    let restore = self.filter_restore.take().flatten();
                    if !self.restore_selection(restore.as_deref()) {
                        self.cursor = 0;
                        self.list_scroll = 0;
                    }
                    self.load_diff();
                    return;
                }
                (KeyCode::Enter, _) => {
                    // confirm the filter result: exit filter mode and focus the
                    // diff panel to view the first matched file
                    let filtered = self.visible_rows();
                    let target = filtered.iter().find_map(|r| match r {
                        VisibleRow::File { file, .. } => Some(file.path.clone()),
                        _ => None,
                    });
                    self.filter = None;
                    let restore = self.filter_restore.take().flatten();
                    if let Some(path) = target {
                        self.restore_selection(Some(&path));
                    } else if !self.restore_selection(restore.as_deref()) {
                        self.cursor = 0;
                        self.list_scroll = 0;
                    }
                    self.load_diff();
                    if self.diff_file.is_some() {
                        self.focus = Focus::Diff;
                    }
                    return;
                }
                _ => {}
            }
        }
        // line-number jump (`g`): collect digits, Enter jumps
        if self.goto.is_some() {
            match (key.code, key.modifiers) {
                (KeyCode::Char(c), KeyModifiers::NONE) if c.is_ascii_digit() => {
                    self.goto.as_mut().unwrap().push(c);
                    return;
                }
                // any other printable key is swallowed so it can't trigger a
                // global shortcut (e.g. `r`) while typing a line number
                (KeyCode::Char(_), KeyModifiers::NONE) => return,
                (KeyCode::Backspace, _) => {
                    self.goto.as_mut().unwrap().pop();
                    return;
                }
                (KeyCode::Esc, _) => {
                    self.goto = None;
                    return;
                }
                (KeyCode::Enter, _) => {
                    let line: usize = self.goto.take().unwrap().parse().unwrap_or(0);
                    if line > 0 && !self.diff_rows.is_empty() {
                        self.diff_cursor = self.row_for_line(line);
                        self.reveal_diff_row(self.diff_cursor);
                        self.focus = Focus::Diff;
                        self.keep_cursor_visible();
                        self.sync_hunk_idx();
                    }
                    return;
                }
                _ => {}
            }
        }
        // diff-internal search (`f`): match text in diff rows
        if self.search.is_some() {
            match (key.code, key.modifiers) {
                (KeyCode::Char(c), KeyModifiers::NONE) => {
                    self.search.as_mut().unwrap().push(c);
                    self.jump_to_search_match();
                    return;
                }
                (KeyCode::Backspace, _) => {
                    self.search.as_mut().unwrap().pop();
                    self.jump_to_search_match();
                    return;
                }
                (KeyCode::Esc, _) => {
                    self.search = None;
                    return;
                }
                (KeyCode::Enter, _) => {
                    // confirm the search: jump to the match and leave search mode
                    self.jump_to_search_match();
                    self.search = None;
                    self.focus = Focus::Diff;
                    return;
                }
                _ => {}
            }
        }
        match (key.code, key.modifiers) {
            (KeyCode::Char('q'), KeyModifiers::NONE) => {
                // handled by caller to exit
            }
            (KeyCode::Char('l'), KeyModifiers::NONE) => self.enter_mode_d(),
            (KeyCode::Char('1'), KeyModifiers::NONE) => {
                self.set_mode(ComparisonMode::WorkingVsHead)
            }
            (KeyCode::Char('2'), KeyModifiers::NONE) => self.set_mode(ComparisonMode::StagedVsHead),
            (KeyCode::Char('3'), KeyModifiers::NONE) => {
                self.set_mode(ComparisonMode::StagedVsWorking)
            }
            (KeyCode::Char('4'), KeyModifiers::NONE) => self.enter_mode_d(),
            (KeyCode::Char('r'), KeyModifiers::NONE) => {
                let _ = self.reload(true);
            }
            (KeyCode::Char('/'), KeyModifiers::NONE) => {
                self.filter_restore = Some(self.selected_path());
                self.filter = Some(String::new());
                self.preview_first_filtered_file();
            }
            (KeyCode::Char('?'), KeyModifiers::NONE) => {
                self.overlay = Some(Overlay::Help);
            }
            (KeyCode::Enter, _) => {
                // in the file list, Enter switches to the diff panel to view the
                // currently selected file's comparison
                if self.focus == Focus::FileList && self.diff_file.is_some() {
                    self.focus = Focus::Diff;
                }
            }
            (KeyCode::Tab, _) => self.toggle_focus(),
            (KeyCode::Char('n'), KeyModifiers::NONE) => self.jump_hunk(1),
            (KeyCode::Char('m'), KeyModifiers::NONE) => self.jump_hunk(-1),
            (KeyCode::Char('z'), KeyModifiers::NONE) => {
                self.fold_unchanged = !self.fold_unchanged;
                // A fresh fold state starts with every long run collapsed;
                // per-run reveals from `g`/search don't outlive a `z`.
                self.expanded_runs.clear();
                self.snap_diff_cursor_visible();
                self.keep_cursor_visible();
                self.sync_hunk_idx();
            }
            (KeyCode::Char('w'), KeyModifiers::NONE) => self.toggle_ignore_whitespace(),
            (KeyCode::Char('g'), KeyModifiers::NONE) => {
                self.goto = Some(String::new());
            }
            (KeyCode::Char('f'), KeyModifiers::NONE) => {
                self.search = Some(String::new());
            }
            (KeyCode::Char('s'), KeyModifiers::NONE) => self.cycle_sort(),
            (KeyCode::Char('b'), KeyModifiers::NONE) => self.toggle_sidebar(),
            (KeyCode::Char('['), KeyModifiers::NONE) => self.collapse_all_dirs(),
            (KeyCode::Char(']'), KeyModifiers::NONE) => self.expand_all_dirs(),
            (KeyCode::Right, KeyModifiers::CONTROL) => self.scroll_horizontal(1),
            (KeyCode::Left, KeyModifiers::CONTROL) => self.scroll_horizontal(-1),
            (KeyCode::Char('k'), KeyModifiers::CONTROL) => self.move_diff_cursor(-1),
            (KeyCode::Char('j'), KeyModifiers::CONTROL) => self.move_diff_cursor(1),
            (KeyCode::Up, _) => match self.focus {
                Focus::FileList => self.move_cursor(-1),
                Focus::Diff => self.move_diff_cursor(-1),
            },
            (KeyCode::Down, _) => match self.focus {
                Focus::FileList => self.move_cursor(1),
                Focus::Diff => self.move_diff_cursor(1),
            },
            (KeyCode::Right, _) => match self.focus {
                Focus::FileList => self.expand_dir(),
                Focus::Diff => self.scroll_horizontal(1),
            },
            (KeyCode::Left, _) => match self.focus {
                Focus::FileList => self.collapse_dir(),
                Focus::Diff => self.scroll_horizontal(-1),
            },
            (KeyCode::PageUp, _) => match self.focus {
                Focus::FileList => self.move_cursor(-(self.list_page() as isize)),
                Focus::Diff => self.move_diff_cursor(-(self.diff_page() as isize)),
            },
            (KeyCode::PageDown, _) => match self.focus {
                Focus::FileList => self.move_cursor(self.list_page() as isize),
                Focus::Diff => self.move_diff_cursor(self.diff_page() as isize),
            },
            _ => {}
        }
    }

    fn handle_overlay_key(&mut self, key: KeyEvent) {
        let page = self.commit_preview_viewport.max(1);
        let max_scroll = self.commit_preview_max_scroll;
        let action = match &mut self.overlay {
            Some(Overlay::CommitPicker {
                commits,
                cursor,
                preview_scroll,
            }) => match key.code {
                KeyCode::Up => {
                    if *cursor > 0 {
                        *cursor -= 1;
                        *preview_scroll = 0;
                    }
                    None
                }
                KeyCode::Down => {
                    if *cursor + 1 < commits.len() {
                        *cursor += 1;
                        *preview_scroll = 0;
                    }
                    None
                }
                KeyCode::PageUp => {
                    *preview_scroll = preview_scroll.saturating_sub(page);
                    None
                }
                KeyCode::PageDown => {
                    *preview_scroll = preview_scroll.saturating_add(page).min(max_scroll);
                    None
                }
                KeyCode::Enter => Some(commits.get(*cursor).cloned()),
                KeyCode::Esc => None,
                _ => None,
            },
            Some(Overlay::Help) => None,
            None => None,
        };
        // the preview pane shows the selected commit's full message; fetch and
        // cache it once per commit so navigating the list stays snappy
        self.fetch_commit_preview();
        if let Some(selected) = action.flatten() {
            // save the mode we're leaving so switching back restores it
            self.save_mode_state();
            self.selected_commit = Some(selected.short_hash.clone());
            self.mode = ComparisonMode::CommitVsHead;
            self.overlay = None;
            self.filter = None;
            self.filter_restore = None;
            // remember the chosen commit so `l` can re-enter this comparison
            let idx = self.mode_index(ComparisonMode::CommitVsHead);
            self.mode_state[idx].selected_commit = self.selected_commit.clone();
            let _ = self.reload(false);
        } else if matches!(key.code, KeyCode::Esc) || key.code == KeyCode::Char('?') {
            self.overlay = None;
        }
    }

    /// Fetch and cache the full message of the commit under the picker cursor,
    /// so the preview pane always has something to show.
    fn fetch_commit_preview(&mut self) {
        if let Some(Overlay::CommitPicker {
            commits, cursor, ..
        }) = &self.overlay
        {
            let entry = commits.get(*cursor).cloned();
            if let Some(entry) = entry
                && !self.commit_messages.contains_key(&entry.short_hash)
            {
                let msg = self
                    .facade
                    .commit_message(&entry.short_hash)
                    .unwrap_or_default();
                self.commit_messages.insert(entry.short_hash, msg);
            }
        }
    }

    /// Enter mode D (selected commit → HEAD). Re-uses the last selected commit
    /// if one exists; otherwise opens the commit picker.
    fn enter_mode_d(&mut self) {
        self.has_commits = self.facade.has_commits();
        let idx = self.mode_index(ComparisonMode::CommitVsHead);
        let has_saved = self.mode_state[idx].selected_commit.is_some();
        if self.mode != ComparisonMode::CommitVsHead && has_saved {
            self.save_mode_state();
            self.mode = ComparisonMode::CommitVsHead;
            self.selected_commit = self.mode_state[idx].selected_commit.clone();
            self.filter = None;
            self.filter_restore = None;
            let _ = self.reload(false);
            self.restore_mode_nav(idx);
        } else if self.has_commits {
            match self.facade.commits() {
                Ok(commits) => {
                    self.overlay = Some(Overlay::CommitPicker {
                        commits,
                        cursor: 0,
                        preview_scroll: 0,
                    });
                    self.fetch_commit_preview();
                }
                Err(e) => {
                    self.status = format!("加载 commit 失败: {}", e);
                    self.status_is_error = true;
                }
            }
        } else {
            self.status = "仓库还没有 commit".into();
            self.status_is_error = true;
        }
    }

    fn set_mode(&mut self, mode: ComparisonMode) {
        if self.mode == mode {
            return;
        }
        // save the current mode's navigation state
        self.save_mode_state();
        self.mode = mode;
        self.selected_commit = self.mode_state[self.mode_index(mode)]
            .selected_commit
            .clone();
        self.filter = None;
        self.filter_restore = None;
        let idx = self.mode_index(mode);
        // reload to load the target mode's file set, then restore its state
        let _ = self.reload(false);
        self.restore_mode_nav(idx);
    }

    fn restore_mode_nav(&mut self, idx: usize) {
        self.mode_state[idx].clone().apply(self);
        self.load_diff();
        self.keep_cursor_visible();
        self.sync_hunk_idx();
    }

    fn mode_index(&self, mode: ComparisonMode) -> usize {
        match mode {
            ComparisonMode::WorkingVsHead => 0,
            ComparisonMode::StagedVsHead => 1,
            ComparisonMode::StagedVsWorking => 2,
            ComparisonMode::CommitVsHead => 3,
        }
    }

    fn save_mode_state(&mut self) {
        let idx = self.mode_index(self.mode);
        let snap = ModeState::default();
        self.mode_state[idx] = snap.capture(self);
    }

    fn move_cursor(&mut self, delta: isize) {
        let rows = self.visible_rows();
        if rows.is_empty() {
            return;
        }
        let len = rows.len() as isize;
        let mut new = self.cursor as isize + delta;
        new = new.clamp(0, len - 1);
        if new != self.cursor as isize {
            self.cursor = new as usize;
            self.load_diff();
        }
    }

    fn expand_dir(&mut self) {
        let rows = self.visible_rows();
        if let Some(VisibleRow::Dir {
            path, depth: 1.., ..
        }) = rows.get(self.cursor)
        {
            self.collapsed.remove(path);
        }
    }

    fn collapse_dir(&mut self) {
        let rows = self.visible_rows();
        let current = rows.get(self.cursor).cloned();
        let collapse_path = match current {
            Some(VisibleRow::Dir { path, depth, .. }) if depth > 0 => Some(path),
            Some(VisibleRow::File { file, .. }) => {
                file.path.rsplit_once('/').map(|(d, _)| d.to_string())
            }
            _ => None,
        };
        if let Some(path) = collapse_path {
            self.collapsed.insert(path.clone());
            let rows = self.visible_rows();
            if let Some(idx) = rows.iter().position(|r| match r {
                VisibleRow::Dir { path: p, .. } => *p == path,
                _ => false,
            }) {
                self.cursor = idx;
                self.load_diff();
            }
        }
    }

    fn toggle_focus(&mut self) {
        // a hidden file list has nothing to focus; keep keys on the diff
        if !self.sidebar_visible {
            self.focus = Focus::Diff;
            return;
        }
        self.focus = match self.focus {
            Focus::FileList => Focus::Diff,
            Focus::Diff => Focus::FileList,
        };
    }

    fn toggle_sidebar(&mut self) {
        self.sidebar_visible = !self.sidebar_visible;
        // hiding the list must not leave arrow keys driving an invisible cursor
        if !self.sidebar_visible {
            self.focus = Focus::Diff;
        }
    }

    pub fn set_focus(&mut self, focus: Focus) {
        self.focus = focus;
    }

    fn toggle_ignore_whitespace(&mut self) {
        self.ignore_whitespace = !self.ignore_whitespace;
        self.load_diff();
        self.status = if self.ignore_whitespace {
            "忽略空白: 开".into()
        } else {
            "忽略空白: 关".into()
        };
        self.status_is_error = false;
    }

    /// After the search buffer changes, jump the diff cursor to the first row
    /// (at or after the current cursor) whose text matches.
    fn jump_to_search_match(&mut self) {
        let Some(query) = self.search.as_deref().map(str::to_lowercase) else {
            return;
        };
        if query.is_empty() || self.diff_rows.is_empty() {
            return;
        }
        let start = self.diff_cursor;
        let len = self.diff_rows.len();
        for offset in 0..len {
            let idx = (start + offset) % len;
            if row_matches(&self.diff_rows[idx], &query) {
                self.diff_cursor = idx;
                // A match may sit inside a collapsed run; reveal that run so
                // the cursor can actually land on the matching line.
                self.reveal_diff_row(idx);
                self.focus = Focus::Diff;
                self.keep_cursor_visible();
                self.sync_hunk_idx();
                return;
            }
        }
    }

    /// While the filter input changes, select the first matching file so the
    /// diff pane previews it immediately instead of going blank on the root row.
    fn preview_first_filtered_file(&mut self) {
        let target = self.visible_rows().iter().find_map(|r| match r {
            VisibleRow::File { file, .. } => Some(file.path.clone()),
            _ => None,
        });
        if let Some(path) = target {
            self.restore_selection(Some(&path));
        } else {
            self.cursor = 0;
            self.list_scroll = 0;
        }
        self.load_diff();
    }

    /// Row index for a line number typed with `g`. Uses the 变更侧 when it has
    /// content, otherwise the 原始侧 (e.g. a deleted file).
    fn row_for_line(&self, line: usize) -> usize {
        let use_changed = self.diff_rows.iter().any(|r| r.changed.is_some());
        self.diff_rows
            .iter()
            .position(|row| {
                let cell = if use_changed {
                    row.changed.as_ref()
                } else {
                    row.original.as_ref()
                };
                cell.is_some_and(|c| c.num >= line as u64)
            })
            .unwrap_or(self.diff_rows.len() - 1)
    }

    fn cycle_sort(&mut self) {
        let prev = self.selected_path();
        self.sort = match self.sort {
            SortMode::Path => SortMode::Status,
            SortMode::Status => SortMode::Added,
            SortMode::Added => SortMode::Path,
        };
        self.rebuild_tree();
        if !self.restore_selection(prev.as_deref()) {
            self.cursor = 0;
            self.list_scroll = 0;
        }
        // keep the same file selected across the reorder and refresh its diff
        self.load_diff();
        self.status = match self.sort {
            SortMode::Path => "排序: 路径".into(),
            SortMode::Status => "排序: 状态".into(),
            SortMode::Added => "排序: 增行数".into(),
        };
        self.status_is_error = false;
    }

    /// Rebuild the cached tree from the current files, wrapped under a root
    /// directory named after the repo's own directory.
    fn rebuild_tree(&mut self) {
        let children = tree::build_tree(&self.files, self.sort);
        self.tree_cache = vec![tree::wrap_root(children, self.repo_root_name())];
    }

    fn repo_root_name(&self) -> String {
        self.repo_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.repo_path.display().to_string())
    }

    fn collapse_all_dirs(&mut self) {
        // the repo-root wrapper is display-only and never collapses
        let root = self.repo_root_name();
        for path in tree::all_dir_paths(&self.tree_cache) {
            if path != root {
                self.collapsed.insert(path);
            }
        }
        // collapsing can hide the selected file; clamp to a real row before
        // reloading the diff so the panel never keeps a hidden file
        let len = self.visible_rows().len();
        if self.cursor >= len {
            self.cursor = len.saturating_sub(1);
        }
        self.load_diff();
    }

    fn expand_all_dirs(&mut self) {
        self.collapsed.clear();
        self.load_diff();
    }

    fn list_page(&self) -> usize {
        self.list_viewport.max(1)
    }

    fn diff_page(&self) -> usize {
        self.diff_viewport.max(1)
    }

    fn move_diff_cursor(&mut self, delta: isize) {
        if self.diff_rows.is_empty() {
            return;
        }
        let projected = self.projected_rows();
        let Some(screen) = screen_of(&projected, self.diff_cursor) else {
            // A stale raw index must never strand the cursor inside a fold.
            self.snap_diff_cursor_visible();
            return;
        };
        // Step in *screen* rows, so a collapsed run counts for what the user
        // actually sees. Fold markers are decoration, not selectable lines:
        // skip them in the direction of travel.
        let target = (screen as isize + delta).clamp(0, projected.len() as isize - 1) as usize;
        let next = if delta >= 0 {
            projected[target..].iter().find_map(content_row)
        } else {
            projected[..=target].iter().rev().find_map(content_row)
        };
        let Some(next) = next else {
            return;
        };
        if next != self.diff_cursor {
            self.diff_cursor = next;
        }
        self.keep_cursor_visible();
        self.sync_hunk_idx();
    }

    /// Mouse-wheel scrolling: move the diff cursor (the shared viewport
    /// follows it) by `lines` rows, clamped to the diff content.
    pub fn scroll_diff(&mut self, lines: isize) {
        self.move_diff_cursor(lines);
    }

    /// Mouse-wheel horizontal scrolling, in 8-column steps like Ctrl+←/→.
    pub fn scroll_diff_horizontal(&mut self, dir: isize) {
        self.scroll_horizontal(dir);
    }

    /// Mouse-wheel scrolling over the file list: move the cursor by `rows`
    /// entries (the diff follows the new selection).
    pub fn scroll_list(&mut self, rows: isize) {
        self.move_cursor(rows);
    }

    /// Reveal the folded run containing `raw`, if any, so an explicit jump
    /// (`g`, diff search) can land on a line that global folding hides.
    fn reveal_diff_row(&mut self, raw: usize) {
        if !self.fold_unchanged {
            return;
        }
        for run in fold_runs(&self.diff_rows) {
            if run.end - run.start > FOLD_MIN && raw > run.start && raw + 1 < run.end {
                self.expanded_runs.insert(run.start);
            }
        }
    }

    /// Move the cursor to the nearest visible content row when folding hides
    /// its current raw row.
    fn snap_diff_cursor_visible(&mut self) {
        let projected = self.projected_rows();
        if screen_of(&projected, self.diff_cursor).is_some() {
            return;
        }
        if let Some(nearest) = projected
            .iter()
            .filter_map(content_row)
            .min_by_key(|i| i.abs_diff(self.diff_cursor))
        {
            self.diff_cursor = nearest;
        }
    }

    /// The diff rows after folding long unchanged runs, in screen order. Both
    /// the renderer and navigation use this one projection so the viewport,
    /// cursor visibility and scrollbar agree about what is on screen.
    pub fn projected_rows(&self) -> Vec<ProjectedRow> {
        projected_rows(&self.diff_rows, self.fold_unchanged, &self.expanded_runs)
    }

    /// `(total_screen_rows, screen_start)` for the shared diff scrollbar.
    /// `diff_vscroll` is a screen-row offset, the same units navigation and
    /// the renderer use, so folding can never desynchronise the three.
    pub fn projected_metrics(&self) -> (usize, usize) {
        let projected = self.projected_rows();
        let max_start = projected.len().saturating_sub(self.diff_viewport.max(1));
        (projected.len(), self.diff_vscroll.min(max_start))
    }

    fn keep_cursor_visible(&mut self) {
        if self.diff_rows.is_empty() {
            return;
        }
        let projected = self.projected_rows();
        let Some(cursor_screen) = screen_of(&projected, self.diff_cursor) else {
            return;
        };
        let viewport = self.diff_viewport.max(1);
        let max_start = projected.len().saturating_sub(viewport);
        let mut start = self.diff_vscroll.min(max_start);
        if cursor_screen < start {
            start = cursor_screen;
        } else if cursor_screen >= start + viewport {
            start = cursor_screen + 1 - viewport;
        }
        self.diff_vscroll = start.min(max_start);
    }

    fn scroll_horizontal(&mut self, delta: isize) {
        let viewport_w = self.diff_hviewport.max(1);
        let max_w = self.diff_max_line_w.max(viewport_w);
        let max = max_w.saturating_sub(viewport_w);
        let new = (self.diff_hscroll as isize + delta * 8).clamp(0, max as isize);
        self.diff_hscroll = new as usize;
    }

    fn jump_hunk(&mut self, dir: isize) {
        let starts = hunk_starts(&self.diff_rows);
        if starts.is_empty() {
            return;
        }
        let cur = self.diff_cursor;
        let target = if dir > 0 {
            starts.iter().find(|&&s| s > cur).copied().unwrap_or(cur)
        } else {
            starts
                .iter()
                .rev()
                .find(|&&s| s < cur)
                .copied()
                .unwrap_or(cur)
        };
        // hunk navigation targets the diff panel: bring focus there so the
        // cursor highlight is visible even when navigating from the file list
        self.focus = Focus::Diff;
        if target != cur {
            self.diff_cursor = target;
            self.keep_cursor_visible();
            self.sync_hunk_idx();
        }
    }

    fn sync_hunk_idx(&mut self) {
        let starts = hunk_starts(&self.diff_rows);
        self.hunk_count = starts.len();
        self.hunk_idx = hunk_index(&starts, self.diff_cursor);
    }

    fn load_diff(&mut self) {
        // Run starts are raw row indexes; they are meaningless for a new diff.
        self.expanded_runs.clear();
        let file: Option<ChangedFile> = match self.visible_rows().get(self.cursor).cloned() {
            Some(VisibleRow::File { file, .. }) => Some(file),
            _ => None,
        };
        match file {
            Some(file) => {
                let sides = match self.mode {
                    ComparisonMode::CommitVsHead => {
                        if let Some(commit) = &self.selected_commit {
                            self.facade.file_sides_between(commit, &file)
                        } else {
                            Ok(crate::model::FileSides {
                                original: None,
                                changed: None,
                            })
                        }
                    }
                    _ => self.facade.file_sides(self.mode, &file),
                };
                match sides {
                    Ok(sides) => {
                        let big = sides.original.as_deref().map(line_count).unwrap_or(0)
                            > LINE_LIMIT
                            || sides.changed.as_deref().map(line_count).unwrap_or(0) > LINE_LIMIT;
                        self.diff_rows = if file.is_binary {
                            Vec::new()
                        } else if big {
                            plain_rows(sides.original.as_deref(), sides.changed.as_deref())
                        } else {
                            align_rows(
                                sides.original.as_deref(),
                                sides.changed.as_deref(),
                                self.ignore_whitespace,
                            )
                        };
                        self.diff_file = Some(file);
                        self.diff_vscroll = 0;
                        self.diff_hscroll = 0;
                        self.diff_cursor = 0;
                        self.status.clear();
                        self.status_is_error = false;
                        self.sync_hunk_idx();
                    }
                    Err(e) => {
                        self.status = format!("加载对比失败: {}", e);
                        self.status_is_error = true;
                        self.diff_file = None;
                        self.diff_rows.clear();
                        self.diff_cursor = 0;
                        self.diff_vscroll = 0;
                        self.diff_hscroll = 0;
                    }
                }
            }
            None => {
                self.diff_file = None;
                self.diff_rows = Vec::new();
                self.diff_cursor = 0;
                self.diff_vscroll = 0;
                self.diff_hscroll = 0;
                self.status.clear();
                self.status_is_error = false;
            }
        }
    }

    /// Sets the viewport sizes computed from the rendered areas. Navigation
    /// clamps read these; render calls this once per frame so the controller
    /// stays pure (no render side-effects).
    pub fn update_viewports(
        &mut self,
        list_height: usize,
        diff_height: usize,
        diff_width: usize,
        max_line_w: usize,
    ) {
        self.list_viewport = list_height;
        self.diff_viewport = diff_height;
        self.diff_hviewport = diff_width;
        self.diff_max_line_w = max_line_w;
    }

    pub fn side_labels(&self) -> (String, String) {
        let pair = crate::model::SidePair::for_mode(self.mode, self.selected_commit.as_deref());
        (pair.original.label(), pair.changed.label())
    }
}

pub fn line_count(content: &[u8]) -> usize {
    content.iter().filter(|&&b| b == b'\n').count() + 1
}

/// Fold a row list for display: long runs of unchanged rows collapse to
/// `first`, `⋯ N`, `last`. Folding is independent of the cursor so `z` always
/// has a visible effect, and navigation can skip collapsed runs instead of
/// re-expanding them.
fn projected_rows(
    rows: &[AlignedRow],
    fold: bool,
    expanded_runs: &HashSet<usize>,
) -> Vec<ProjectedRow> {
    let mut out = Vec::new();
    let mut next = 0;
    if fold {
        for run in fold_runs(rows) {
            while next < run.start {
                out.push(ProjectedRow::Content(next));
                next += 1;
            }
            let len = run.end - run.start;
            if len > FOLD_MIN && !expanded_runs.contains(&run.start) {
                out.push(ProjectedRow::Content(run.start));
                out.push(ProjectedRow::Fold { hidden: len - 2 });
                out.push(ProjectedRow::Content(run.end - 1));
            } else {
                for idx in run.start..run.end {
                    out.push(ProjectedRow::Content(idx));
                }
            }
            next = run.end;
        }
    }
    while next < rows.len() {
        out.push(ProjectedRow::Content(next));
        next += 1;
    }
    out
}

/// Raw row behind a projected row, or `None` for a fold marker.
fn content_row(row: &ProjectedRow) -> Option<usize> {
    match row {
        ProjectedRow::Content(i) => Some(*i),
        ProjectedRow::Fold { .. } => None,
    }
}

/// Screen position of a raw row, if folding leaves it visible.
fn screen_of(projected: &[ProjectedRow], raw: usize) -> Option<usize> {
    projected
        .iter()
        .position(|r| *r == ProjectedRow::Content(raw))
}

/// Whether either side of a diff row contains the (lowercased) query.
fn row_matches(row: &AlignedRow, query: &str) -> bool {
    row.original
        .as_ref()
        .map(|c| c.text.to_lowercase().contains(query))
        .unwrap_or(false)
        || row
            .changed
            .as_ref()
            .map(|c| c.text.to_lowercase().contains(query))
            .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::align::{Cell, LineKind};

    fn equal_row(n: u64) -> AlignedRow {
        AlignedRow {
            original: Some(Cell {
                num: n,
                text: format!("line {n}"),
                kind: LineKind::Equal,
                inline: None,
            }),
            changed: Some(Cell {
                num: n,
                text: format!("line {n}"),
                kind: LineKind::Equal,
                inline: None,
            }),
        }
    }

    fn changed_row(n: u64) -> AlignedRow {
        AlignedRow {
            original: Some(Cell {
                num: n,
                text: "old".into(),
                kind: LineKind::Delete,
                inline: None,
            }),
            changed: Some(Cell {
                num: n,
                text: "new".into(),
                kind: LineKind::Insert,
                inline: None,
            }),
        }
    }

    #[test]
    fn projection_folds_long_unchanged_runs() {
        let mut rows: Vec<AlignedRow> = (1..=5).map(equal_row).collect();
        rows.push(changed_row(6));
        rows.extend((7..=18).map(equal_row));
        let projected = projected_rows(&rows, true, &HashSet::new());
        // first short run stays expanded; the 12-line run folds to first + marker + last
        assert_eq!(
            projected,
            vec![
                ProjectedRow::Content(0),
                ProjectedRow::Content(1),
                ProjectedRow::Content(2),
                ProjectedRow::Content(3),
                ProjectedRow::Content(4),
                ProjectedRow::Content(5),
                ProjectedRow::Content(6),
                ProjectedRow::Fold { hidden: 10 },
                ProjectedRow::Content(17),
            ]
        );
    }

    #[test]
    fn projection_respects_explicitly_revealed_runs() {
        let mut rows: Vec<AlignedRow> = (1..=5).map(equal_row).collect();
        rows.push(changed_row(6));
        rows.extend((7..=18).map(equal_row));
        let mut expanded = HashSet::new();
        expanded.insert(6); // raw start of the 12-line run
        let projected = projected_rows(&rows, true, &expanded);
        assert!(
            !projected
                .iter()
                .any(|r| matches!(r, ProjectedRow::Fold { .. })),
            "a revealed run must render all of its lines"
        );
        assert!(projected.contains(&ProjectedRow::Content(10)));
    }

    #[test]
    fn projection_without_folding_is_identity() {
        let rows = vec![equal_row(1), changed_row(2), equal_row(3)];
        let projected = projected_rows(&rows, false, &HashSet::new());
        assert_eq!(
            projected,
            vec![
                ProjectedRow::Content(0),
                ProjectedRow::Content(1),
                ProjectedRow::Content(2),
            ]
        );
    }
}
