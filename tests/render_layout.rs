use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use git_diff::git::{GitFacade, GitRunner};
use git_diff::tui::App;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

struct OneFileRunner;

impl GitRunner for OneFileRunner {
    fn run(&self, args: &[&str]) -> anyhow::Result<String> {
        match args {
            ["diff", "--numstat", "-M", "HEAD"] => Ok("4\t1\tsrc/main.rs\n".into()),
            ["diff", "--name-status", "-M", "HEAD"] => Ok("M\tsrc/main.rs\n".into()),
            ["show", "HEAD:src/main.rs"] => Ok("old\nfile\n".into()),
            _ => Ok(String::new()),
        }
    }
}

fn setup() -> (App<'static>, Terminal<TestBackend>) {
    let root = PathBuf::from("/tmp/opencode/does-not-exist");
    let facade = GitFacade::new(&OneFileRunner, &root);
    let mut app = App::new(facade, root, true, None).unwrap();
    // rows: root dir -> src dir -> main.rs
    for _ in 0..2 {
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    }
    (app, Terminal::new(TestBackend::new(110, 24)).unwrap())
}

fn row_text(terminal: &Terminal<TestBackend>, y: u16) -> String {
    let buf = terminal.backend().buffer();
    (0..buf.area.width)
        .filter_map(|x| buf.cell((x, y)).map(|c| c.symbol().to_string()))
        .collect()
}

fn compact(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

#[test]
fn editor_layout_has_shared_header_side_labels_and_seams() {
    let (mut app, mut terminal) = setup();
    terminal.draw(|f| app.render(f)).unwrap();

    // top line: mode chip + left→right pairing
    let header = compact(&row_text(&terminal, 0));
    assert!(header.starts_with("[A]"), "header: {header:?}");
    assert!(header.contains("HEAD→工作区"), "header: {header:?}");

    // list header and shared diff file header share the first middle row
    let middle = compact(&row_text(&terminal, 2));
    assert!(middle.contains("变更文件"), "row 2: {middle:?}");
    assert!(middle.contains("src/main.rs"), "row 2: {middle:?}");

    // side labels sit on their own row, split by the draggable seam
    let labels = compact(&row_text(&terminal, 3));
    assert!(labels.contains("HEAD"), "row 3: {labels:?}");
    assert!(labels.contains("工作区"), "row 3: {labels:?}");

    // status bar keeps the mode tag and a contextual hint set
    let status = compact(&row_text(&terminal, 23));
    assert!(status.contains("[A]"), "status: {status:?}");
    assert!(status.contains("帮助"), "status: {status:?}");
}

#[test]
fn no_outer_borders_remain_on_the_panes() {
    let (mut app, mut terminal) = setup();
    terminal.draw(|f| app.render(f)).unwrap();
    let buf = terminal.backend().buffer();

    // The old cards had rounded corners; editor layout has none.
    let has_rounded = (0..buf.area.height).any(|y| {
        (0..buf.area.width).any(|x| {
            buf.cell((x, y))
                .is_some_and(|c| matches!(c.symbol(), "╭" | "╮" | "╰" | "╯"))
        })
    });
    assert!(
        !has_rounded,
        "editor layout must not draw rounded pane borders"
    );
}
