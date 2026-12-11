use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use git_diff::align::{AlignedRow, Cell, LineKind};
use git_diff::controller::{Controller, Focus, ProjectedRow};
use git_diff::git::{GitFacade, GitRunner};

struct FakeRunner;
impl GitRunner for FakeRunner {
    fn run(&self, _args: &[&str]) -> anyhow::Result<String> {
        Ok(String::new())
    }
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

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

/// A change at the top, a 39-row unchanged middle, a change at the bottom.
fn mid_run_controller() -> Controller<'static> {
    let facade = GitFacade::new(&FakeRunner, &PathBuf::from("/tmp"));
    let mut ctrl = Controller::new(facade, PathBuf::from("/tmp"), true, None).unwrap();
    let mut rows = vec![changed_row(1)];
    rows.extend((2..=40).map(equal_row));
    rows.push(changed_row(41));
    ctrl.diff_rows = rows;
    ctrl.diff_cursor = 0;
    ctrl.focus = Focus::Diff;
    ctrl.diff_viewport = 10;
    ctrl
}

fn fold_markers(ctrl: &Controller<'_>) -> usize {
    ctrl.projected_rows()
        .iter()
        .filter(|r| matches!(r, ProjectedRow::Fold { .. }))
        .count()
}

#[test]
fn z_folds_the_leading_unchanged_run() {
    let facade = GitFacade::new(&FakeRunner, &PathBuf::from("/tmp"));
    let mut ctrl = Controller::new(facade, PathBuf::from("/tmp"), true, None).unwrap();
    // realistic shape: 40 unchanged lines, one change at the bottom
    let mut rows: Vec<AlignedRow> = (1..=40).map(equal_row).collect();
    rows.push(changed_row(41));
    ctrl.diff_rows = rows;
    ctrl.diff_cursor = 0;
    ctrl.focus = Focus::Diff;

    let before = ctrl.projected_rows().len();
    ctrl.handle_key(key(KeyCode::Char('z')));
    assert!(ctrl.fold_unchanged);
    assert_eq!(fold_markers(&ctrl), 1, "z must fold the leading run");
    assert!(
        ctrl.projected_rows().len() < before,
        "z must visibly shrink the view even when the cursor starts inside the run"
    );
}

#[test]
fn z_snaps_the_cursor_out_of_a_newly_folded_run() {
    let mut ctrl = mid_run_controller();
    ctrl.diff_cursor = 10; // raw row hidden by the fold
    ctrl.handle_key(key(KeyCode::Char('z')));
    assert_eq!(fold_markers(&ctrl), 1);
    assert_eq!(
        ctrl.diff_cursor, 1,
        "cursor snaps to the nearest visible boundary"
    );
    assert!(ctrl.projected_rows().contains(&ProjectedRow::Content(1)));
}

#[test]
fn arrow_navigation_skips_over_a_folded_run() {
    let mut ctrl = mid_run_controller();
    ctrl.handle_key(key(KeyCode::Char('z')));
    assert_eq!(fold_markers(&ctrl), 1);

    ctrl.handle_key(key(KeyCode::Down));
    assert_eq!(ctrl.diff_cursor, 1, "lands on the run's first context line");
    assert_eq!(fold_markers(&ctrl), 1, "down must not unfold the run");

    ctrl.handle_key(key(KeyCode::Down));
    assert_eq!(
        ctrl.diff_cursor, 39,
        "skips the hidden middle to the last line"
    );
    assert_eq!(fold_markers(&ctrl), 1);

    ctrl.handle_key(key(KeyCode::Up));
    assert_eq!(ctrl.diff_cursor, 1, "up skips back across the folded run");
    assert_eq!(fold_markers(&ctrl), 1);
}

#[test]
fn pagedown_steps_screen_rows_not_raw_rows() {
    let mut ctrl = mid_run_controller();
    ctrl.diff_viewport = 3;
    ctrl.handle_key(key(KeyCode::Char('z')));
    // projection: Content(0), Content(1), Fold, Content(39), Content(40)
    assert_eq!(fold_markers(&ctrl), 1);

    ctrl.handle_key(key(KeyCode::PageDown));
    assert_eq!(
        ctrl.diff_cursor, 39,
        "a page must move three *visible* rows, not three raw rows"
    );
    assert_eq!(fold_markers(&ctrl), 1, "paging must not unfold");

    ctrl.handle_key(key(KeyCode::PageDown));
    assert_eq!(ctrl.diff_cursor, 40);
    ctrl.handle_key(key(KeyCode::PageUp));
    assert_eq!(ctrl.diff_cursor, 1);
}

#[test]
fn goto_reveals_a_hidden_target_row() {
    let mut ctrl = mid_run_controller();
    ctrl.handle_key(key(KeyCode::Char('z')));
    assert_eq!(fold_markers(&ctrl), 1);
    // jump to changed-side line 21, which sits inside the folded run (raw 20)
    ctrl.handle_key(key(KeyCode::Char('g')));
    for ch in "21".chars() {
        ctrl.handle_key(key(KeyCode::Char(ch)));
    }
    ctrl.handle_key(key(KeyCode::Enter));
    assert_eq!(ctrl.diff_cursor, 20);
    assert_eq!(fold_markers(&ctrl), 0, "the revealed run must be expanded");
}

#[test]
fn search_reveals_a_hidden_match() {
    let mut ctrl = mid_run_controller();
    ctrl.handle_key(key(KeyCode::Char('z')));
    assert_eq!(fold_markers(&ctrl), 1);
    ctrl.handle_key(key(KeyCode::Char('f')));
    for ch in "line 21".chars() {
        ctrl.handle_key(key(KeyCode::Char(ch)));
    }
    assert_eq!(ctrl.diff_cursor, 20);
    assert_eq!(fold_markers(&ctrl), 0, "the matching run must be expanded");
}

#[test]
fn fold_state_is_remembered_per_comparison_mode() {
    let mut ctrl = mid_run_controller();
    ctrl.handle_key(key(KeyCode::Char('z')));
    assert!(ctrl.fold_unchanged);

    ctrl.handle_key(key(KeyCode::Char('2'))); // staged vs HEAD: fresh mode
    assert!(!ctrl.fold_unchanged);

    ctrl.handle_key(key(KeyCode::Char('1'))); // back to working vs HEAD
    assert!(
        ctrl.fold_unchanged,
        "fold state should be restored with the mode"
    );
}
