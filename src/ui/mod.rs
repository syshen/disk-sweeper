mod confirm;
mod explore;
mod history;
mod overlay;
mod result;
mod suggest;

use std::path::Path;

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::{App, Mode, Screen};
use crate::risk::Risk;
use crate::size::format_size;

pub fn draw(f: &mut Frame, app: &App) {
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(2),
    ])
    .areas(f.area());
    draw_header(f, header, app);
    match app.mode {
        Mode::History => history::draw(f, body, app),
        _ if app.tree.is_none() => overlay::draw_scanning(f, body, app),
        Mode::Explore => explore::draw(f, body, app),
        Mode::Suggest => suggest::draw(f, body, app),
    }
    draw_footer(f, footer, app);
    match app.screen {
        Screen::Main => {}
        Screen::Confirm => confirm::draw(f, body, app),
        Screen::Running => overlay::draw_running(f, body),
        Screen::Result => result::draw(f, body, app),
        Screen::Help => overlay::draw_help(f, body),
        Screen::Errors => overlay::draw_errors(f, body, app),
    }
}

fn draw_header(f: &mut Frame, area: Rect, app: &App) {
    let root = app.tree.as_ref().map_or_else(
        || "…".to_string(),
        |t| display_path(t.root_path(), &app.ctx.home),
    );
    let disk = app
        .disk
        .map(|d| {
            format!(
                " · 共 {} · 可用 {}",
                format_size(d.total),
                format_size(d.free)
            )
        })
        .unwrap_or_default();
    let tab = |m: Mode, label: &'static str| {
        if app.mode == m {
            Span::styled(
                format!("[{label}]"),
                Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED),
            )
        } else {
            Span::raw(format!(" {label} "))
        }
    };
    let mut spans = vec![
        Span::styled(
            " disk-sweeper ",
            Style::default().add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!("{root}{disk}  ")),
        tab(Mode::Explore, "Explore"),
        Span::raw(" "),
        tab(Mode::Suggest, "Suggest"),
        Span::raw(" "),
        tab(Mode::History, "History"),
    ];
    if app.dry_run {
        spans.push(Span::styled(
            "  模擬模式",
            Style::default()
                .fg(Color::Magenta)
                .add_modifier(Modifier::BOLD),
        ));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_footer(f: &mut Frame, area: Rect, app: &App) {
    let mut info = vec![Span::raw(format!(
        " 已標記 {} 項 · {}",
        app.marked_count(),
        format_size(app.marked_total())
    ))];
    if !app.errors.is_empty() {
        info.push(Span::styled(
            format!("   ⚠ {} 個路徑無法讀取 (u)", app.errors.len()),
            Style::default().fg(Color::Yellow),
        ));
    }
    if app.needs_fda {
        info.push(Span::styled(
            "   需要「完全取用磁碟」權限 (u)",
            Style::default().fg(Color::Yellow),
        ));
    }
    if app.bg_hint() {
        info.push(Span::styled(
            "   背景記錄空間中…",
            Style::default().fg(Color::DarkGray),
        ));
    }
    if let Some(e) = &app.history_error {
        info.push(Span::styled(
            format!("   {e}"),
            Style::default().fg(Color::Yellow),
        ));
    }
    if let Some(s) = &app.status {
        info.push(Span::styled(
            format!("   {s}"),
            Style::default().fg(Color::Cyan),
        ));
    }
    let keys = match app.mode {
        Mode::Explore => {
            " ↑↓/jk 移動  →/l 進入  ←/h 返回  space 標記  tab 切換  d 清理  r 重新掃描  ? 說明  q 離開"
        }
        Mode::Suggest => {
            " ↑↓/jk 移動  ⏎ 展開  space 標記  a 小項目  tab 切換  d 清理  r 重新掃描  ? 說明  q 離開"
        }
        Mode::History => {
            " ←→/hl 日期  ↑↓/jk 選取  ⏎ 進入  esc 返回  tab 切換  r 重新掃描  ? 說明  q 離開"
        }
    };
    let lines = vec![
        Line::from(info),
        Line::from(Span::styled(keys, Style::default().fg(Color::DarkGray))),
    ];
    f.render_widget(Paragraph::new(lines), area);
}

pub(crate) fn risk_style(r: Risk) -> Style {
    Style::default().fg(match r {
        Risk::Regenerable => Color::Green,
        Risk::UserData => Color::Yellow,
        Risk::Protected => Color::Red,
        Risk::ToolManaged => Color::Cyan,
        Risk::Worktree => Color::Blue,
        Risk::DockerData => Color::LightMagenta,
    })
}

pub(crate) fn bar(size: u64, total: u64, width: usize) -> String {
    let filled = if total == 0 {
        0
    } else {
        ((size as f64 / total as f64) * width as f64).round() as usize
    };
    let filled = filled.min(width);
    format!("{}{}", "█".repeat(filled), "░".repeat(width - filled))
}

/// 依終端機顯示寬度補空白或截斷（以 … 結尾），CJK 字元算兩欄。
pub(crate) fn pad(s: &str, width: usize) -> String {
    let w = s.width();
    if w <= width {
        return format!("{s}{}", " ".repeat(width - w));
    }
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let cw = c.width().unwrap_or(0);
        if used + cw + 1 > width {
            break;
        }
        out.push(c);
        used += cw;
    }
    out.push('…');
    used += 1;
    out.push_str(&" ".repeat(width.saturating_sub(used)));
    out
}

/// 依終端機顯示寬度折行（CJK 字元算兩欄），每段寬度都不超過 width。
/// 比 width 還寬的單一字元自成一段。
pub(crate) fn wrap_to_width(s: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut used = 0;
    for c in s.chars() {
        let cw = c.width().unwrap_or(0);
        if used + cw > width && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
            used = 0;
        }
        cur.push(c);
        used += cw;
    }
    out.push(cur);
    out
}

pub(crate) fn display_path(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rel) if rel.as_os_str().is_empty() => "~".into(),
        Ok(rel) => format!("~/{}", rel.display()),
        Err(_) => path.display().to_string(),
    }
}

pub(crate) fn popup(area: Rect, width_pct: u16, height_pct: u16) -> Rect {
    let [_, v, _] = Layout::vertical([
        Constraint::Percentage((100 - height_pct) / 2),
        Constraint::Percentage(height_pct),
        Constraint::Min(0),
    ])
    .areas(area);
    let [_, h, _] = Layout::horizontal([
        Constraint::Percentage((100 - width_pct) / 2),
        Constraint::Percentage(width_pct),
        Constraint::Min(0),
    ])
    .areas(v);
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::{ActionResult, Outcome};
    use crate::app::{ConfirmItem, ConfirmState};
    use crate::context::Context;
    use crate::disk::DiskInfo;
    use crate::risk::Handling;
    use crate::safety::{self, Candidate, Verdict};
    use crate::scan::{Progress, ScanEvent, ScanResult};
    use crate::tree::testutil::{find, tree_from};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;
    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::time::Duration;

    fn base_app() -> App {
        let ctx = Context {
            home: PathBuf::from("/h"),
            home_dev: 0,
            path_var: OsString::new(),
        };
        App::new(
            ctx,
            false,
            Some(DiskInfo {
                total: 228 << 30,
                free: 10 << 30,
            }),
            1_800_000_000,
        )
    }

    fn sample_app() -> App {
        let mut app = base_app();
        let tree = tree_from(
            "/h",
            &[
                ("Library/Caches/com.spotify.client/data", 3 << 30),
                ("Projects/web/package.json", 4096),
                ("Projects/web/node_modules/react/index.js", 800 << 20),
                ("Downloads/中文 安裝檔.dmg", 1 << 30),
                ("Movies/raw.mov", 2 << 30),
            ],
        );
        app.on_scan_event(ScanEvent::Done(ScanResult {
            git_dirs: vec![],
            tree,
            errors: vec![],
            elapsed: Duration::ZERO,
        }));
        app.mode = Mode::Explore; // 快照以 Explore 為底層畫面
        app
    }

    fn render(app: &App) -> Terminal<TestBackend> {
        let mut t = Terminal::new(TestBackend::new(110, 24)).unwrap();
        t.draw(|f| draw(f, app)).unwrap();
        t
    }

    #[test]
    fn pad_uses_display_width() {
        assert_eq!(pad("ab", 4), "ab  ");
        assert_eq!(pad("中文", 6), "中文  ");
        // 輸出寬度一律剛好等於 width：「中文」4 欄 + 「…」1 欄 + 補 1 個空白
        assert_eq!(pad("中文字很長", 6), "中文… ");
        assert_eq!(pad("中文字很長", 6).width(), 6);
    }

    #[test]
    fn bar_is_proportional() {
        assert_eq!(bar(5, 10, 4), "██░░");
        assert_eq!(bar(1, 0, 3), "░░░");
    }

    #[test]
    fn display_path_abbreviates_home() {
        let home = Path::new("/h");
        assert_eq!(display_path(Path::new("/h"), home), "~");
        assert_eq!(display_path(Path::new("/h/a b"), home), "~/a b");
        assert_eq!(display_path(Path::new("/etc"), home), "/etc");
    }

    #[test]
    fn scanning_screen() {
        let mut app = base_app();
        app.on_scan_event(ScanEvent::Progress(Progress {
            files: 12_345,
            bytes: 5 << 30,
            errors: 2,
            current: "/h/Library/Caches".into(),
            top: vec![("Library".into(), 3 << 30), ("Projects".into(), 1 << 30)],
        }));
        insta::assert_snapshot!(render(&app).backend());
    }

    #[test]
    fn explore_screen() {
        insta::assert_snapshot!(render(&sample_app()).backend());
    }

    #[test]
    fn suggest_screen() {
        let mut app = sample_app();
        app.mode = Mode::Suggest;
        insta::assert_snapshot!(render(&app).backend());
    }

    #[test]
    fn confirm_screen_shows_rejections_and_warnings() {
        let mut app = sample_app();
        let lib = find(app.tree.as_ref().unwrap(), "Library");
        app.confirm = Some(ConfirmState {
            docker: vec![],
            items: vec![ConfirmItem {
                node: lib,
                risk: Risk::UserData,
                verdict: Verdict::Rejected {
                    path: "/h/Library".into(),
                    reason: "系統或使用者的根目錄本身不可刪除".into(),
                },
            }],
            warnings: vec!["Xcode 正在執行，建議先關閉再清理".into()],
            need_typed: true,
            input: "ye".into(),
            scroll: 0,
        });
        app.screen = Screen::Confirm;
        insta::assert_snapshot!(render(&app).backend());
    }

    /// 在真的 temp home 裡建立檔案並經過 safety::review，產生可顯示的核准項目。
    /// 畫面上的路徑一律以 `~/...` 顯示，所以快照與 temp 目錄位置無關。
    fn confirm_app_with_many_items(home: &Path, scroll: usize) -> App {
        let ctx = Context::new(home, OsString::new()).unwrap();
        let mut app = App::new(ctx, false, None, 1_800_000_000);
        let tree = tree_from("/h", &[("Projects/x", 1)]);
        let node = tree.root();
        app.on_scan_event(ScanEvent::Done(ScanResult {
            git_dirs: vec![],
            tree,
            errors: vec![],
            elapsed: Duration::ZERO,
        }));
        app.mode = Mode::Explore; // 快照以 Explore 為底層畫面
        let mut items = Vec::new();
        for i in 0..22 {
            let p = app
                .ctx
                .home
                .join(format!("Projects/app{i:02}/node_modules"));
            std::fs::create_dir_all(&p).unwrap();
            let (risk, rule) = if i % 3 == 0 {
                (Risk::UserData, None)
            } else {
                (Risk::Regenerable, Some("node-modules"))
            };
            let c = Candidate {
                path: p,
                risk,
                rule_id: rule,
                command: None,
                size: (i + 1) << 20,
                inode: 0,
                mtime: 0,
            };
            let verdict = safety::review(c, &app.ctx);
            assert!(matches!(verdict, Verdict::Approved(_)), "{verdict:?}");
            items.push(ConfirmItem {
                node,
                risk,
                verdict,
            });
        }
        items.push(ConfirmItem {
            node,
            risk: Risk::UserData,
            verdict: Verdict::Rejected {
                path: app.ctx.home.join("Library"),
                reason: "系統或使用者的根目錄本身不可刪除".into(),
            },
        });
        app.confirm = Some(ConfirmState {
            docker: vec![],
            items,
            warnings: vec![
                "Xcode 正在執行，建議先關閉再清理".into(),
                "Simulator 正在執行，建議先關閉再清理".into(),
            ],
            need_typed: true,
            input: String::new(),
            scroll,
        });
        app.screen = Screen::Confirm;
        app
    }

    #[test]
    fn confirm_screen_with_many_items_scrolls_and_keeps_prompt() {
        let home = tempfile::tempdir().unwrap();
        let app = confirm_app_with_many_items(home.path(), 0);
        insta::assert_snapshot!(render(&app).backend());
    }

    #[test]
    fn confirm_screen_scrolled_to_the_end_shows_last_item() {
        let home = tempfile::tempdir().unwrap();
        let app = confirm_app_with_many_items(home.path(), 22);
        let text = format!("{}", render(&app).backend());
        assert!(text.contains("第 23–23 項，共 23 項"), "{text}");
        assert!(
            text.contains("✗ 略過：系統或使用者的根目錄本身不可刪除"),
            "{text}"
        );
        assert!(text.contains("~/Library"), "{text}");
        assert!(text.contains("輸入 yes 並按 Enter 執行"), "{text}");
    }

    #[test]
    fn wrap_to_width_splits_by_display_width() {
        assert_eq!(wrap_to_width("abc", 3), ["abc"]);
        assert_eq!(wrap_to_width("abcdef", 3), ["abc", "def"]);
        assert_eq!(wrap_to_width("abcdefg", 3), ["abc", "def", "g"]);
        assert_eq!(wrap_to_width("中文字", 4), ["中文", "字"]);
        assert_eq!(wrap_to_width("a中文", 3), ["a中", "文"]);
        assert_eq!(wrap_to_width("", 5), [""]);
        // 比寬度還寬的單一字元自成一行，不會無限迴圈
        assert_eq!(wrap_to_width("中", 1), ["中"]);
    }

    #[test]
    fn confirm_screen_shows_full_long_path_on_narrow_terminal() {
        let home = tempfile::tempdir().unwrap();
        let ctx = Context::new(home.path(), OsString::new()).unwrap();
        let mut app = App::new(ctx, false, None, 1_800_000_000);
        let tree = tree_from("/h", &[("x", 1)]);
        let node = tree.root();
        app.on_scan_event(ScanEvent::Done(ScanResult {
            git_dirs: vec![],
            tree,
            errors: vec![],
            elapsed: Duration::ZERO,
        }));
        let rel = "Projects/personal/some-long-client-name/frontend/node_modules";
        let p = app.ctx.home.join(rel);
        std::fs::create_dir_all(&p).unwrap();
        let verdict = safety::review(
            Candidate {
                path: p,
                risk: Risk::Regenerable,
                rule_id: Some("docker"),
                command: None,
                size: 800 << 20,
                inode: 0,
                mtime: 0,
            },
            &app.ctx,
        );
        assert!(matches!(verdict, Verdict::Approved(_)), "{verdict:?}");
        app.confirm = Some(ConfirmState {
            docker: vec![],
            items: vec![ConfirmItem {
                node,
                risk: Risk::Regenerable,
                verdict,
            }],
            warnings: vec![],
            need_typed: false,
            input: String::new(),
            scroll: 0,
        });
        app.screen = Screen::Confirm;
        let mut t = Terminal::new(TestBackend::new(80, 24)).unwrap();
        t.draw(|f| draw(f, &app)).unwrap();
        let text = format!("{}", t.backend());
        // 路徑可能被折成多行，但結尾一定要看得到；最長的規則說明也不能被切掉
        assert!(text.contains("frontend/node_modules"), "{text}");
        assert!(text.contains("build cache"), "{text}");
        insta::assert_snapshot!(t.backend());
    }

    #[test]
    fn tiny_terminal_never_shows_indicator_without_an_item() {
        let home = tempfile::tempdir().unwrap();
        let app = confirm_app_with_many_items(home.path(), 1);
        // 清單區小到放不下一個完整項目時，仍要畫出該項目的前幾行
        for h in 10..=24 {
            let mut t = Terminal::new(TestBackend::new(110, h)).unwrap();
            t.draw(|f| draw(f, &app)).unwrap();
            let text = format!("{}", t.backend());
            if text.contains("第 2–") {
                assert!(text.contains("✓ 可重建"), "height {h}:\n{text}");
            }
        }
        // 清單區完全沒有空間時改顯示提示，而不是誤導的「第 a–b 項」
        let mut t = Terminal::new(TestBackend::new(110, 12)).unwrap();
        t.draw(|f| draw(f, &app)).unwrap();
        let text = format!("{}", t.backend());
        assert!(text.contains("視窗太小"), "{text}");
        assert!(!text.contains("第 2–"), "{text}");
    }

    #[test]
    fn scanning_screen_shows_permission_hint_when_stalled() {
        let mut app = base_app();
        assert!(!format!("{}", render(&app).backend()).contains("權限對話框"));
        app.last_progress_change -= Duration::from_secs(10);
        let text = format!("{}", render(&app).backend());
        assert!(text.contains("可能正在等待 macOS 權限對話框"), "{text}");
    }

    #[test]
    fn running_screen_mentions_finder_automation_prompt() {
        let mut app = sample_app();
        app.screen = Screen::Running;
        let text = format!("{}", render(&app).backend());
        assert!(text.contains("執行中，請稍候"), "{text}");
        assert!(
            text.contains("第一次移到垃圾桶時，macOS 可能會詢問是否允許控制 Finder"),
            "{text}"
        );
    }

    #[test]
    fn result_screen() {
        let mut app = sample_app();
        app.results = vec![
            ActionResult {
                path: "/h/Projects/web/node_modules".into(),
                size: 800 << 20,
                handling: Handling::Delete,
                outcome: Outcome::Done,
                output: None,
            },
            ActionResult {
                path: "/h/Downloads/中文 安裝檔.dmg".into(),
                size: 1 << 30,
                handling: Handling::Trash,
                outcome: Outcome::Skipped("掃描後已變動".into()),
                output: None,
            },
        ];
        app.freed = Some(800 << 20);
        app.screen = Screen::Result;
        insta::assert_snapshot!(render(&app).backend());
    }

    #[test]
    fn dry_run_confirm_screen_uses_localized_label_not_english() {
        let ctx = Context {
            home: PathBuf::from("/h"),
            home_dev: 0,
            path_var: OsString::new(),
        };
        let mut app = App::new(
            ctx,
            true,
            Some(DiskInfo {
                total: 228 << 30,
                free: 10 << 30,
            }),
            1_800_000_000,
        );
        let tree = tree_from(
            "/h",
            &[("Projects/web/node_modules/react/index.js", 800 << 20)],
        );
        app.on_scan_event(ScanEvent::Done(ScanResult {
            git_dirs: vec![],
            tree,
            errors: vec![],
            elapsed: Duration::ZERO,
        }));
        app.confirm = Some(ConfirmState {
            docker: vec![],
            items: vec![],
            warnings: vec![],
            need_typed: false,
            input: String::new(),
            scroll: 0,
        });
        app.screen = Screen::Confirm;
        let terminal = render(&app);
        let rendered = format!("{}", terminal.backend());
        assert!(rendered.contains("模擬模式"), "{rendered}");
        assert!(!rendered.contains("DRY-RUN"), "{rendered}");
    }

    // ── Docker ──

    use crate::app::SuggestRow;
    use crate::docker;
    use crate::safety::{ApprovedDocker, DockerVerdict};

    fn docker_sample_app() -> App {
        let mut app = sample_app();
        app.on_scan_event(ScanEvent::Docker(docker::Scan::Ready {
            context: "orbstack".into(),
            items: docker::classify(&docker::testutil::sample_json()).unwrap(),
        }));
        app.mode = Mode::Suggest;
        app
    }

    #[test]
    fn suggest_screen_with_docker_items() {
        let mut app = docker_sample_app();
        let vols = app
            .docker_items()
            .iter()
            .position(|i| i.key() == "docker:volumes")
            .unwrap();
        app.docker_marks.insert(vols);
        app.suggest_cursor = app
            .suggest_rows()
            .iter()
            .position(|r| *r == SuggestRow::Docker(vols))
            .unwrap();
        let mut t = Terminal::new(TestBackend::new(110, 30)).unwrap();
        t.draw(|f| draw(f, &app)).unwrap();
        insta::assert_snapshot!(t.backend());
    }

    #[test]
    fn suggest_screen_shows_why_docker_is_unavailable() {
        let mut app = sample_app();
        app.mode = Mode::Suggest;
        app.expect_docker();
        let text = format!("{}", render(&app).backend());
        assert!(text.contains("Docker  0 項 · 0B  檢查中…"), "{text}");
        app.on_scan_event(ScanEvent::Docker(docker::Scan::Unavailable(
            "Docker 未啟動或無法連線".into(),
        )));
        let text = format!("{}", render(&app).backend());
        assert!(
            text.contains("Docker  0 項 · 0B  Docker 未啟動或無法連線"),
            "{text}"
        );
    }

    #[test]
    fn confirm_screen_with_docker_items() {
        let mut app = docker_sample_app();
        let docker: Vec<DockerVerdict> = app
            .docker_items()
            .iter()
            .filter(|i| {
                ["docker:volumes", "docker:image:alpine:latest"].contains(&i.key().as_str())
            })
            .map(|i| {
                DockerVerdict::Approved(ApprovedDocker::for_test(
                    i.clone(),
                    Path::new("/usr/local/bin/docker"),
                ))
            })
            .chain([DockerVerdict::Rejected {
                label: "Build cache".into(),
                reason: "找不到指令 `docker`".into(),
            }])
            .collect();
        app.confirm = Some(ConfirmState {
            items: vec![],
            docker,
            warnings: vec![],
            need_typed: true,
            input: "ye".into(),
            scroll: 0,
        });
        app.screen = Screen::Confirm;
        insta::assert_snapshot!(render(&app).backend());
    }

    mod history_screens {
        use super::*;
        use crate::app::Mode;
        use crate::history::{Kind, Snapshot};
        use chrono::{FixedOffset, NaiveDate, TimeZone};

        const G: u64 = 1 << 30;

        fn tz() -> FixedOffset {
            FixedOffset::east_opt(8 * 3600).unwrap()
        }

        fn noon(day: u32) -> i64 {
            tz().with_ymd_and_hms(2026, 12, day, 12, 0, 0)
                .unwrap()
                .timestamp()
        }

        fn snap(ts: i64, kind: Kind, total: u64, dirs: &[(&str, u64)]) -> Snapshot {
            Snapshot {
                ts,
                kind,
                total,
                errors: 0,
                dirs: dirs.iter().map(|(p, s)| (p.to_string(), *s)).collect(),
            }
        }

        /// 掃描還沒完成（tree 為 None）、停在 History 分頁、今天是 12/10
        fn hist_app(snaps: Vec<Snapshot>) -> App {
            let mut app = base_app();
            app.tz = tz();
            for s in snaps {
                app.history.push(s);
            }
            app.tick(noon(10) + 60);
            let d10 = NaiveDate::from_ymd_opt(2026, 12, 10);
            app.hist.cursor = d10;
            app.hist.last = d10;
            app.mode = Mode::History;
            app
        }

        /// 12/06–12/10 每天一筆；12/08 有清理（.docker 變小）
        fn five_days() -> App {
            let snaps = (0..5u64)
                .map(|i| {
                    let lib = 200 + 5 * i;
                    let proj = 30 + 3 * i;
                    let docker = 10 + 2 * i - if i >= 2 { 8 } else { 0 };
                    let kind = if i == 2 {
                        Kind::Cleanup
                    } else {
                        Kind::Periodic
                    };
                    snap(
                        noon(6 + i as u32),
                        kind,
                        (lib + proj + docker + 20) * G,
                        &[
                            ("Library", lib * G),
                            ("Library/Developer", (80 + 4 * i) * G),
                            ("Library/Application Support", (40 + i) * G),
                            ("Library/Application Support/中文 App", (10 + i) * G),
                            ("Projects", proj * G),
                            (".docker", docker * G),
                        ],
                    )
                })
                .collect();
            hist_app(snaps)
        }

        #[test]
        fn history_screen() {
            insta::assert_snapshot!(render(&five_days()).backend());
        }

        #[test]
        fn history_drilled_into_library() {
            let mut app = five_days();
            app.hist.stack = vec!["Library".into()];
            insta::assert_snapshot!(render(&app).backend());
        }

        /// 日期標籤那一列（區塊下框的上一列）
        fn date_row(t: &Terminal<TestBackend>) -> String {
            let b = t.backend().buffer();
            let y = b.area.height - 4;
            (0..b.area.width).map(|x| b[(x, y)].symbol()).collect()
        }

        #[test]
        fn selected_date_label_always_shown() {
            let mut app = five_days();
            assert!(date_row(&render(&app)).contains("12/10"));
            app.hist.cursor = NaiveDate::from_ymd_opt(2026, 12, 9);
            assert!(date_row(&render(&app)).contains("12/9"));
        }

        #[test]
        fn history_drilled_shows_cjk_name() {
            let mut app = five_days();
            app.hist.stack = vec!["Library".into(), "Library/Application Support".into()];
            let t = render(&app);
            insta::assert_snapshot!(t.backend());
            assert!(format!("{:?}", t.backend()).contains("中文"));
        }

        #[test]
        fn history_empty() {
            let t = render(&hist_app(vec![]));
            insta::assert_snapshot!(t.backend());
            assert!(format!("{:?}", t.backend()).contains("還沒有紀錄"));
        }

        #[test]
        fn history_only_other_snapshot() {
            insta::assert_snapshot!(render(&hist_app(vec![snap(
                noon(10),
                Kind::Startup,
                5 * G,
                &[]
            )]))
            .backend());
        }

        #[test]
        fn history_too_small() {
            let app = five_days();
            let mut t = Terminal::new(TestBackend::new(30, 10)).unwrap();
            t.draw(|f| draw(f, &app)).unwrap();
            assert!(format!("{:?}", t.backend()).contains("視窗太小"));
        }

        #[test]
        fn history_visible_while_scanning() {
            let text = format!("{:?}", render(&five_days()).backend());
            assert!(text.contains("空間歷史"));
            assert!(!text.contains("掃描中"));
        }

        #[test]
        fn history_footer_and_hints() {
            let mut app = five_days();
            app.bg_running = true;
            app.history_error = Some("無法寫入空間歷史：磁碟已滿".into());
            let text = format!("{:?}", render(&app).backend());
            assert!(text.contains("背景記錄空間中"));
            assert!(text.contains("無法寫入空間歷史"));
            assert!(text.contains("esc 返回"));
        }

        #[test]
        fn drawing_records_visible_columns() {
            let app = five_days();
            render(&app);
            assert!(app.hist.cols.get() >= 7);
        }
    }
}
