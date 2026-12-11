use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use git_diff::git::{GitFacade, GitRunner};
use git_diff::tui::App;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::style::Color;

/// Mode C fixture: the index has `one/two/three`, the worktree changes the
/// middle line. Both side labels (`暂存区` / `工作区`) are double-width CJK.
struct ModeCRunner;

impl GitRunner for ModeCRunner {
    fn run(&self, args: &[&str]) -> anyhow::Result<String> {
        match args {
            ["diff", "--numstat", "-M", "HEAD"] => Ok("2\t0\tsrc/main.rs\n".into()),
            ["diff", "--name-status", "-M", "HEAD"] => Ok("M\tsrc/main.rs\n".into()),
            ["diff", "--numstat", "-M"] => Ok("2\t1\tsrc/main.rs\n".into()),
            ["diff", "--name-status", "-M"] => Ok("M\tsrc/main.rs\n".into()),
            ["ls-files", "--others", "--exclude-standard"] => Ok(String::new()),
            ["show", "HEAD:src/main.rs"] => Ok("one\ntwo\nthree\n".into()),
            ["show", ":src/main.rs"] => Ok("one\ntwo\nthree\n".into()),
            _ => Ok(String::new()),
        }
    }
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

/// Mirrors the real event loop: honour a requested full redraw before drawing.
fn draw(app: &mut App<'static>, terminal: &mut Terminal<TestBackend>) {
    if app.take_full_redraw() {
        terminal.clear().unwrap();
        terminal.swap_buffers();
    }
    terminal.draw(|f| app.render(f)).unwrap();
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

fn bg_at(terminal: &Terminal<TestBackend>, x: u16, y: u16) -> Color {
    terminal
        .backend()
        .buffer()
        .cell((x, y))
        .map(|c| c.bg)
        .unwrap_or(Color::Reset)
}

fn divider(terminal: &Terminal<TestBackend>) -> u16 {
    row_text(terminal, 4)
        .chars()
        .enumerate()
        .skip(44)
        .find_map(|(x, c)| (c == '│').then_some(x as u16))
        .unwrap_or(0)
}

/// Both side labels must keep one leading space after their pane edge. The
/// right label used to be drawn under the divider column, losing that space and
/// looking one column less indented than the left label.
fn assert_side_label_indent(terminal: &Terminal<TestBackend>) {
    let chars: Vec<char> = row_text(terminal, 3).chars().collect();
    // list seam at x=43, diff divider somewhere to its right
    assert_eq!(chars[43], '│', "list seam missing");
    assert_eq!(chars[44], ' ', "left label lost its leading space");
    assert_eq!(chars[45], '暂', "left label text moved");

    let divider = (44..chars.len())
        .find(|&x| chars[x] == '│')
        .expect("diff divider missing");
    assert_eq!(
        chars[divider + 1],
        ' ',
        "right label lost its leading space after the divider"
    );
    assert_eq!(
        chars[divider + 2],
        '工',
        "right label text is not aligned with the right pane"
    );
}

#[test]
fn dragging_divider_in_mode_c_keeps_side_labels_clean() {
    let root = std::env::temp_dir().join(format!("git-diff-divider-{}", std::process::id()));
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/main.rs"), "one\ntwo changed\nthree\n").unwrap();

    let facade = GitFacade::new(&ModeCRunner, &root);
    let mut app = App::new(facade, root.clone(), true, None).unwrap();
    app.handle_key(key(KeyCode::Char('3')));
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Down));
    let mut terminal = Terminal::new(TestBackend::new(120, 24)).unwrap();
    draw(&mut app, &mut terminal);

    // list is 44 wide, diff area 76 -> divider at x = 82
    assert!(app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 82, 10)));
    assert!(app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 100, 10)));
    draw(&mut app, &mut terminal);

    let labels = compact(&row_text(&terminal, 3));
    assert!(labels.contains("暂存区"), "row 3: {labels:?}");
    assert!(labels.contains("工作区"), "row 3: {labels:?}");
    assert!(
        !labels.contains("工─作─区"),
        "stale divider cells interleaved with the CJK label: {labels:?}"
    );
    assert_side_label_indent(&terminal);
    // moving the divider left widens the left pane; its deletion line must
    // paint its background all the way to the seam
    let div = divider(&terminal);
    assert_eq!(
        bg_at(&terminal, div - 1, 5),
        git_diff::styles::DEL_BG,
        "left changed row left a default strip before the divider"
    );
    assert!(app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 100, 10)));
    draw(&mut app, &mut terminal);

    // now drag right: the right pane becomes the wide one, and the addition
    // line must paint all the way to the right edge
    let start = divider(&terminal);
    assert!(
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), start, 10)),
        "could not grab divider at x={start}"
    );
    assert!(app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 60, 10)));
    draw(&mut app, &mut terminal);
    assert_eq!(
        bg_at(&terminal, 119, 5),
        git_diff::styles::ADD_BG,
        "right changed row left a default strip at the right edge"
    );

    assert!(app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 60, 10)));
    draw(&mut app, &mut terminal);
    let labels = compact(&row_text(&terminal, 3));
    assert!(
        !labels.contains("工─作─区"),
        "stale divider cells after release: {labels:?}"
    );
    assert_side_label_indent(&terminal);

    let _ = std::fs::remove_dir_all(&root);
}
