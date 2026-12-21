use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;

use super::{bar, display_path, pad, popup};
use crate::app::App;
use crate::size::format_size;

const MAX_ERRORS_SHOWN: usize = 200;

pub fn draw_scanning(f: &mut Frame, area: Rect, app: &App) {
    let p = &app.progress;
    let mut lines = vec![
        Line::from(Span::styled(
            " 掃描中…",
            Style::default().add_modifier(Modifier::BOLD),
        )),
        Line::from(format!(
            " 已掃描 {} 個項目 · {} · 無法讀取 {}",
            p.files,
            format_size(p.bytes),
            p.errors
        )),
        Line::from(Span::styled(
            format!(" {}", display_path(&p.current, &app.ctx.home)),
            Style::default().fg(Color::DarkGray),
        )),
    ];
    if app.scan_stalled() {
        lines.push(Line::from(Span::styled(
            " 可能正在等待 macOS 權限對話框（請切到對話框允許或拒絕）",
            Style::default().fg(Color::Yellow),
        )));
    }
    lines.push(Line::from(""));
    let max = p.top.first().map_or(0, |t| t.1);
    for (name, size) in &p.top {
        lines.push(Line::from(format!(
            " {} {:>7} {}",
            pad(name, 30),
            format_size(*size),
            bar(*size, max, 20)
        )));
    }
    f.render_widget(
        Paragraph::new(lines).block(Block::default().borders(Borders::ALL).title(" 掃描 ")),
        area,
    );
}

pub fn draw_running(f: &mut Frame, area: Rect) {
    let rect = popup(area, 70, 20);
    f.render_widget(Clear, rect);
    f.render_widget(
        Paragraph::new(vec![
            Line::from(" 執行中，請稍候…"),
            Line::from(Span::styled(
                " 第一次移到垃圾桶時，macOS 可能會詢問是否允許控制 Finder",
                Style::default().fg(Color::DarkGray),
            )),
        ])
        .wrap(Wrap { trim: false })
        .block(Block::default().borders(Borders::ALL).title(" 清理 ")),
        rect,
    );
}

pub fn draw_help(f: &mut Frame, area: Rect) {
    let lines: Vec<Line> = [
        " Explore：瀏覽目錄大小；space 可標記任何項目（未比對到規則的一律移到垃圾桶）",
        " Suggest：依內建規則列出可清理項目；在類別上按 space 整組標記",
        " Git worktree：乾淨且 commit 都還在其他 branch / remote / tag 的才可移除（移到垃圾桶＋prune，branch 保留）",
        " Docker：只列沒有 container 使用的 image / volume、已停止的 container",
        " History：每天自動記錄 ≥ 1 GB 的目錄，看哪個目錄在長大；⏎ 往下一層",
        "",
        " ↑↓ / j k    移動",
        " → / l / ⏎   進入目錄（Suggest：展開或收合類別）",
        " ← / h       返回上層",
        " space       標記 / 取消標記",
        " a           顯示 / 隱藏小於 10MB 的建議",
        " tab         切換 Explore / Suggest / History",
        " d           檢視並執行清理",
        " r           重新掃描（會清除目前的標記）",
        " u           無法讀取的路徑",
        " q / Ctrl-C  離開",
        "",
        " 可重建＝直接刪除 · 使用者資料＝移到垃圾桶 · 工具管理＝執行官方指令 · 受保護＝不可刪除",
        " worktree＝再檢查一次後移到垃圾桶並 git worktree prune",
        " 無法復原＝Docker 的 volume / container：再檢查一次後用 docker 指令移除（需逐列標記並輸入 yes）",
        "",
        " 按任意鍵返回",
    ]
    .into_iter()
    .map(Line::from)
    .collect();
    f.render_widget(Clear, area);
    f.render_widget(
        Paragraph::new(lines).block(Block::default().borders(Borders::ALL).title(" 說明 ")),
        area,
    );
}

pub fn draw_errors(f: &mut Frame, area: Rect, app: &App) {
    let mut lines = Vec::new();
    if app.needs_fda {
        lines.push(Line::from(Span::styled(
            " 部分受 macOS 保護的目錄無法讀取。若要完整掃描：系統設定 → 隱私權與安全性 → 完全取用磁碟，加入你的終端機 App 後重新啟動。",
            Style::default().fg(Color::Yellow),
        )));
        lines.push(Line::from(""));
    }
    for e in app.errors.iter().take(MAX_ERRORS_SHOWN) {
        lines.push(Line::from(format!(
            " {}：{}",
            display_path(&e.path, &app.ctx.home),
            e.message
        )));
    }
    if app.errors.len() > MAX_ERRORS_SHOWN {
        lines.push(Line::from(format!(
            " … 還有 {} 項",
            app.errors.len() - MAX_ERRORS_SHOWN
        )));
    }
    let title = format!(" 無法讀取的路徑（{}） · 按任意鍵返回 ", app.errors.len());
    f.render_widget(Clear, area);
    f.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(Block::default().borders(Borders::ALL).title(title)),
        area,
    );
}
