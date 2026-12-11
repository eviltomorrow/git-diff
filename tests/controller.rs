use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use git_diff::controller::{Controller, Focus, Overlay};
use git_diff::git::{GitFacade, GitRunner};
use git_diff::model::ComparisonMode;

/// Fake git that returns a canned file list and blank content for any ref.
struct FakeRunner;

impl GitRunner for FakeRunner {
    fn run(&self, args: &[&str]) -> anyhow::Result<String> {
        match args {
            ["diff", "--numstat", "-M", "HEAD"] => Ok("2\t1\tmain.rs\n1\t0\tlib.rs\n".into()),
            ["diff", "--name-status", "-M", "HEAD"] => Ok("M\tmain.rs\nM\tlib.rs\n".into()),
            ["diff", "--cached", "--numstat", "-M", "HEAD"] => Ok(String::new()),
            ["diff", "--cached", "--name-status", "-M", "HEAD"] => Ok(String::new()),
            ["diff", "--numstat", "-M"] => Ok(String::new()),
            ["diff", "--name-status", "-M"] => Ok(String::new()),
            ["ls-files", "--others", "--exclude-standard"] => Ok(String::new()),
            [
                "log",
                "-n",
                "200",
                "--pretty=format:%h|%s|%ad|%an|%D",
                "--date=format:%Y-%m-%d %H:%M:%S",
            ] => Ok("abc1234|Add feature|2026-01-01 12:34:56|Alice|main\n".into()),
            ["show", "HEAD:main.rs"] => Ok("line1\nline2\nline3\n".into()),
            ["show", "HEAD:lib.rs"] => Ok("x\ny\n".into()),
            _ => Ok(String::new()),
        }
    }
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn setup() -> Controller<'static> {
    let facade = GitFacade::new(&FakeRunner, &PathBuf::from("/tmp"));
    Controller::new(facade, PathBuf::from("/tmp"), true, None).unwrap()
}

/// Fake git returning nested paths so the tree has dirs.
struct NestedRunner;

impl GitRunner for NestedRunner {
    fn run(&self, args: &[&str]) -> anyhow::Result<String> {
        match args {
            ["diff", "--numstat", "-M", "HEAD"] => {
                Ok("1\t0\tsrc/main.rs\n1\t0\tsrc/deep/lib.rs\n1\t0\ttop.rs\n".into())
            }
            ["diff", "--name-status", "-M", "HEAD"] => {
                Ok("M\tsrc/main.rs\nM\tsrc/deep/lib.rs\nM\ttop.rs\n".into())
            }
            ["ls-files", "--others", "--exclude-standard"] => Ok(String::new()),
            _ => Ok(String::new()),
        }
    }
}

fn setup_nested() -> Controller<'static> {
    let facade = GitFacade::new(&NestedRunner, &PathBuf::from("/tmp"));
    Controller::new(facade, PathBuf::from("/tmp"), true, None).unwrap()
}

/// Empty repository: no HEAD, one staged file and one untracked file.
struct EmptyRepoRunner;

impl GitRunner for EmptyRepoRunner {
    fn run(&self, args: &[&str]) -> anyhow::Result<String> {
        match args {
            ["rev-parse", "--verify", "HEAD"] => Err(anyhow::anyhow!("no commits")),
            ["diff", "--numstat", "-M", git_diff::git::EMPTY_TREE] => {
                Ok("1\t0\tstaged.rs\n".into())
            }
            ["diff", "--name-status", "-M", git_diff::git::EMPTY_TREE] => {
                Ok("A\tstaged.rs\n".into())
            }
            ["ls-files", "--others", "--exclude-standard"] => Ok("untracked.rs\n".into()),
            _ => Ok(String::new()),
        }
    }
}

#[test]
fn empty_repo_mode_a_shows_staged_and_untracked_files() {
    let facade = GitFacade::new(&EmptyRepoRunner, &PathBuf::from("/tmp"));
    let ctrl = Controller::new(facade, PathBuf::from("/tmp"), false, None).unwrap();
    assert_eq!(ctrl.mode, ComparisonMode::WorkingVsHead);
    assert!(!ctrl.has_commits);
    let paths: Vec<&str> = ctrl.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, vec!["staged.rs", "untracked.rs"]);
}

#[test]
fn loads_mode_a_files_and_selects_first() {
    let ctrl = setup();
    assert_eq!(ctrl.mode, ComparisonMode::WorkingVsHead);
    assert_eq!(ctrl.files.len(), 2);
    assert_eq!(ctrl.files[0].path, "main.rs");
    // cursor 0 is the wrapped repo-root dir, not a file
    assert_eq!(ctrl.cursor, 0);
    match &ctrl.visible_rows()[0] {
        git_diff::tree::VisibleRow::Dir { path, depth, .. } => {
            assert_eq!(depth, &0);
            assert!(!path.is_empty());
        }
        _ => panic!("expected root dir row"),
    }
}

#[test]
fn down_moves_cursor_and_loads_diff() {
    let mut ctrl = setup();
    // rows: root dir(0), lib.rs(1), main.rs(2)
    ctrl.handle_key(key(KeyCode::Down));
    assert_eq!(ctrl.cursor, 1);
    assert_eq!(ctrl.diff_file.as_ref().unwrap().path, "lib.rs");
    ctrl.handle_key(key(KeyCode::Down));
    assert_eq!(ctrl.cursor, 2);
    assert_eq!(ctrl.diff_file.as_ref().unwrap().path, "main.rs");
    // clamps at bottom
    ctrl.handle_key(key(KeyCode::Down));
    assert_eq!(ctrl.cursor, 2);
}

#[test]
fn mode_switch_preserves_navigation_per_mode() {
    let mut ctrl = setup();
    // move to the second file in mode A
    ctrl.handle_key(key(KeyCode::Down));
    assert_eq!(ctrl.cursor, 1);
    // switch to mode B (empty file set)
    ctrl.handle_key(key(KeyCode::Char('2')));
    assert_eq!(ctrl.mode, ComparisonMode::StagedVsHead);
    assert!(ctrl.files.is_empty());
    // switch back to mode A: cursor should be restored to the second file
    ctrl.handle_key(key(KeyCode::Char('1')));
    assert_eq!(ctrl.mode, ComparisonMode::WorkingVsHead);
    assert_eq!(ctrl.cursor, 1, "mode A nav should be restored");
}

#[test]
fn filtering_limits_rows_and_enter_focuses_diff() {
    let mut ctrl = setup();
    ctrl.handle_key(key(KeyCode::Char('/')));
    for ch in ['m', 'a', 'i', 'n'] {
        ctrl.handle_key(key(KeyCode::Char(ch)));
    }
    let rows = ctrl.visible_rows();
    // root dir row + the matched file
    assert_eq!(rows.len(), 2, "filter should keep root dir + main.rs");
    match &rows[1] {
        git_diff::tree::VisibleRow::File { file, .. } => assert_eq!(file.path, "main.rs"),
        _ => panic!("expected file row"),
    }
    assert_eq!(ctrl.focus, Focus::FileList);
    ctrl.handle_key(key(KeyCode::Enter));
    assert_eq!(ctrl.filter, None);
    assert_eq!(ctrl.focus, Focus::Diff);
}

#[test]
fn overlay_help_ignores_navigation() {
    let mut ctrl = setup();
    ctrl.handle_key(key(KeyCode::Char('?')));
    assert!(matches!(ctrl.overlay, Some(Overlay::Help)));
    // navigation keys must not fire while an overlay is open
    ctrl.handle_key(key(KeyCode::Down));
    assert_eq!(ctrl.cursor, 0);
    ctrl.handle_key(key(KeyCode::Esc));
    assert!(ctrl.overlay.is_none());
}

#[test]
fn mode_d_opens_picker_then_loads_commit() {
    let mut ctrl = setup();
    ctrl.handle_key(key(KeyCode::Char('4')));
    assert!(matches!(ctrl.overlay, Some(Overlay::CommitPicker { .. })));
    ctrl.handle_key(key(KeyCode::Enter));
    assert_eq!(ctrl.mode, ComparisonMode::CommitVsHead);
    assert_eq!(ctrl.selected_commit.as_deref(), Some("abc1234"));
    assert!(ctrl.overlay.is_none());
}

#[test]
fn commit_picker_pages_preview_and_clamps() {
    struct TwoCommitRunner;
    impl GitRunner for TwoCommitRunner {
        fn run(&self, args: &[&str]) -> anyhow::Result<String> {
            match args {
                ["diff", "--numstat", "-M", "HEAD"] => Ok("1\t0\tmain.rs\n".into()),
                ["diff", "--name-status", "-M", "HEAD"] => Ok("M\tmain.rs\n".into()),
                ["log", "-n", "200", "--pretty=format:%h|%s|%ad|%an|%D", "--date=format:%Y-%m-%d %H:%M:%S"] => {
                    Ok("aaa1111|First|2026-01-01 12:00:00|Alice|main\nbbb2222|Second|2026-01-02 13:00:00|Bob\n".into())
                }
                _ => Ok(String::new()),
            }
        }
    }
    let facade = GitFacade::new(&TwoCommitRunner, &PathBuf::from("/tmp"));
    let mut ctrl = Controller::new(facade, PathBuf::from("/tmp"), true, None).unwrap();
    // the renderer reports a 5-row preview viewport with 12 rows of content,
    // so the largest valid scroll offset is 7
    ctrl.commit_preview_viewport = 5;
    ctrl.commit_preview_max_scroll = 7;
    ctrl.handle_key(key(KeyCode::Char('4')));
    let scroll = |c: &Controller<'_>| match &c.overlay {
        Some(Overlay::CommitPicker { preview_scroll, .. }) => *preview_scroll,
        _ => panic!("picker not open"),
    };
    assert_eq!(scroll(&ctrl), 0);
    // PgDn scrolls a full page, and stops at the content end
    ctrl.handle_key(key(KeyCode::PageDown));
    assert_eq!(scroll(&ctrl), 5);
    ctrl.handle_key(key(KeyCode::PageDown));
    assert_eq!(scroll(&ctrl), 7, "clamped to max scroll");
    // one PgUp from the bottom returns a full page (no unwinding needed)
    ctrl.handle_key(key(KeyCode::PageUp));
    assert_eq!(scroll(&ctrl), 2);
    ctrl.handle_key(key(KeyCode::PageUp));
    assert_eq!(scroll(&ctrl), 0);
    // moving the selection resets the preview scroll
    ctrl.handle_key(key(KeyCode::PageDown));
    assert_eq!(scroll(&ctrl), 5);
    ctrl.handle_key(key(KeyCode::Down));
    assert_eq!(scroll(&ctrl), 0);
}

#[test]
fn filter_negation_excludes_matches() {
    let mut ctrl = setup();
    ctrl.handle_key(key(KeyCode::Char('/')));
    for ch in ['!', 'm', 'a', 'i', 'n'] {
        ctrl.handle_key(key(KeyCode::Char(ch)));
    }
    let rows = ctrl.visible_rows();
    // root dir row + the surviving file
    assert_eq!(rows.len(), 2, "!main should keep root dir + lib.rs");
    match &rows[1] {
        git_diff::tree::VisibleRow::File { file, .. } => assert_eq!(file.path, "lib.rs"),
        _ => panic!("expected file row"),
    }
}

#[test]
fn sort_cycles_through_modes() {
    use git_diff::tree::SortMode;
    let mut ctrl = setup();
    assert_eq!(ctrl.sort, SortMode::Path);
    ctrl.handle_key(key(KeyCode::Char('s')));
    assert_eq!(ctrl.sort, SortMode::Status);
    ctrl.handle_key(key(KeyCode::Char('s')));
    assert_eq!(ctrl.sort, SortMode::Added);
    ctrl.handle_key(key(KeyCode::Char('s')));
    assert_eq!(ctrl.sort, SortMode::Path);
}

#[test]
fn sorting_keeps_the_selected_file() {
    let mut ctrl = setup();
    // path sort keeps lib.rs (alphabetically first) on row 1
    ctrl.handle_key(key(KeyCode::Down));
    assert_eq!(ctrl.diff_file.as_ref().unwrap().path, "lib.rs");
    // two `s`: path -> status -> added; main.rs (2 added) now sorts before
    // lib.rs (1 added), but the cursor must stay on lib.rs
    ctrl.handle_key(key(KeyCode::Char('s')));
    ctrl.handle_key(key(KeyCode::Char('s')));
    assert_eq!(ctrl.sort, git_diff::tree::SortMode::Added);
    match &ctrl.visible_rows()[ctrl.cursor] {
        git_diff::tree::VisibleRow::File { file, .. } => assert_eq!(file.path, "lib.rs"),
        _ => panic!("expected a file row"),
    }
    assert_eq!(
        ctrl.diff_file.as_ref().map(|f| f.path.as_str()),
        Some("lib.rs"),
        "sorting must keep the selected file, not jump to whatever row now sits at the old index"
    );
}

#[test]
fn cancelling_filter_restores_the_previous_selection() {
    let mut ctrl = setup();
    ctrl.handle_key(key(KeyCode::Down)); // -> lib.rs
    assert_eq!(ctrl.diff_file.as_ref().unwrap().path, "lib.rs");
    // start filtering then cancel: the pre-filter selection must come back,
    // not the root row with an empty diff panel
    ctrl.handle_key(key(KeyCode::Char('/')));
    for ch in ['l', 'i', 'b'] {
        ctrl.handle_key(key(KeyCode::Char(ch)));
    }
    ctrl.handle_key(key(KeyCode::Esc));
    assert!(ctrl.filter.is_none());
    assert_eq!(ctrl.cursor, 1);
    assert_eq!(
        ctrl.diff_file.as_ref().map(|f| f.path.as_str()),
        Some("lib.rs")
    );
}

#[test]
fn set_focus_switches_panels() {
    let mut ctrl = setup();
    assert_eq!(ctrl.focus, Focus::FileList);
    ctrl.set_focus(Focus::Diff);
    assert_eq!(ctrl.focus, Focus::Diff);
    ctrl.set_focus(Focus::FileList);
    assert_eq!(ctrl.focus, Focus::FileList);
}

#[test]
fn goto_line_jumps_diff_cursor() {
    let mut ctrl = setup();
    // select a file so diff_rows loads (lib.rs has 2 rows: x, y)
    ctrl.handle_key(key(KeyCode::Down)); // to lib.rs
    assert!(!ctrl.diff_rows.is_empty());
    let total = ctrl.diff_rows.len();
    assert!(total >= 2);
    ctrl.handle_key(key(KeyCode::Char('g')));
    ctrl.handle_key(key(KeyCode::Char('2')));
    ctrl.handle_key(key(KeyCode::Enter));
    assert_eq!(ctrl.diff_cursor, 1);
    assert_eq!(ctrl.focus, Focus::Diff);
    // goto clamps to the last row
    ctrl.handle_key(key(KeyCode::Char('g')));
    for ch in format!("{}", total + 100).chars() {
        ctrl.handle_key(key(KeyCode::Char(ch)));
    }
    ctrl.handle_key(key(KeyCode::Enter));
    assert_eq!(ctrl.diff_cursor, total - 1);
}

#[test]
fn goto_ignores_global_shortcuts_while_typing() {
    let mut ctrl = setup();
    ctrl.handle_key(key(KeyCode::Char('g')));
    // `s` is a global sort shortcut but must be swallowed during goto input
    ctrl.handle_key(key(KeyCode::Char('s')));
    assert_eq!(ctrl.sort, git_diff::tree::SortMode::Path);
    assert!(ctrl.goto.is_some(), "goto input should still be active");
    ctrl.handle_key(key(KeyCode::Esc));
    assert!(ctrl.goto.is_none());
}

#[test]
fn search_jumps_to_matching_row() {
    let mut ctrl = setup();
    ctrl.handle_key(key(KeyCode::Down)); // to lib.rs
    assert!(!ctrl.diff_rows.is_empty());
    // lib.rs content is "x\ny\n" (original only); search "y" hits row 1
    ctrl.handle_key(key(KeyCode::Char('f')));
    ctrl.handle_key(key(KeyCode::Char('y')));
    assert_eq!(ctrl.focus, Focus::Diff);
    let hit = ctrl.diff_rows[ctrl.diff_cursor]
        .original
        .as_ref()
        .map(|c| c.text.as_str())
        .unwrap_or("");
    assert!(hit.contains('y'));
    // Enter confirms: cursor stays on the match and search mode exits
    ctrl.handle_key(key(KeyCode::Enter));
    assert!(ctrl.search.is_none());
    assert_eq!(ctrl.focus, Focus::Diff);
    let after = ctrl.diff_rows[ctrl.diff_cursor]
        .original
        .as_ref()
        .map(|c| c.text.as_str())
        .unwrap_or("");
    assert!(after.contains('y'));
}

#[test]
fn search_enter_without_match_keeps_cursor() {
    let mut ctrl = setup();
    ctrl.handle_key(key(KeyCode::Down)); // to lib.rs
    let before = ctrl.diff_cursor;
    ctrl.handle_key(key(KeyCode::Char('f')));
    ctrl.handle_key(key(KeyCode::Char('z'))); // no match in lib.rs
    ctrl.handle_key(key(KeyCode::Enter));
    assert!(ctrl.search.is_none());
    assert_eq!(ctrl.diff_cursor, before);
}

#[test]
fn ignore_whitespace_toggle_reloads_diff() {
    let mut ctrl = setup();
    assert!(!ctrl.ignore_whitespace);
    ctrl.handle_key(key(KeyCode::Char('w')));
    assert!(ctrl.ignore_whitespace);
    ctrl.handle_key(key(KeyCode::Char('w')));
    assert!(!ctrl.ignore_whitespace);
}

#[test]
fn collapse_all_then_expand_all() {
    let mut ctrl = setup_nested();
    // dirs visible initially: src, src/deep, top.rs
    let before = ctrl.visible_rows();
    assert!(
        before
            .iter()
            .any(|r| matches!(r, git_diff::tree::VisibleRow::Dir { .. }))
    );
    ctrl.handle_key(key(KeyCode::Char('[')));
    let collapsed = ctrl.visible_rows();
    // only root dirs remain; nested files hidden
    assert!(
        collapsed
            .iter()
            .any(|r| matches!(r, git_diff::tree::VisibleRow::Dir { .. }))
    );
    assert!(!collapsed.iter().any(
        |r| matches!(r, git_diff::tree::VisibleRow::File { file, .. } if file.path.contains('/'))
    ));
    ctrl.handle_key(key(KeyCode::Char(']')));
    let expanded = ctrl.visible_rows();
    assert!(expanded.len() >= before.len());
}
