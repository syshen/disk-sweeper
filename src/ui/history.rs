//! History 分頁：依日期的垂直 stacked bar chart。

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;

use super::{display_path, pad};
use crate::app::App;
use crate::history::view::{self, DayCol};
use crate::size::format_size;

const SEG_COLORS: [Color; 5] = [
    Color::Blue,
    Color::Green,
    Color::Yellow,
    Color::Magenta,
    Color::Cyan,
];
const OTHER_COLOR: Color = Color::DarkGray;
const AXIS_W: u16 = 7;
const SIDE_W: u16 = 30;
const NAME_W: usize = 14;
const MIN_COLS: usize = 7;
const MIN_HEIGHT: u16 = 8;
/// 圖下方的列：X 軸、清理標記、日期
const FOOT_ROWS: u16 = 3;

/// 每段的列數：以累積邊界四捨五入，總和等於整根的高度
pub(crate) fn stack_rows(values: &[u64], max: u64, height: u16) -> Vec<u16> {
    if max == 0 {
        return vec![0; values.len()];
    }
    let mut cum = 0u64;
    let mut prev = 0u16;
    values
        .iter()
        .map(|v| {
            cum += v;
            let row = ((cum as f64 / max as f64) * height as f64).round() as u16;
            let n = row.saturating_sub(prev);
            prev = prev.max(row);
            n
        })
        .collect()
}

fn color(i: usize, n_segs: usize) -> Color {
    if i >= n_segs {
        OTHER_COLOR
    } else {
        SEG_COLORS[i % SEG_COLORS.len()]
    }
}

fn delta(d: i64) -> String {
    let s = format_size(d.unsigned_abs());
    if d < 0 {
        format!("-{s}")
    } else {
        format!("+{s}")
    }
}

fn md(d: chrono::NaiveDate) -> String {
    d.format("%-m/%-d").to_string()
}

pub fn draw(f: &mut Frame, area: Rect, app: &App) {
    let dir = app.hist_dir();
    let block = |n: usize| {
        let path = display_path(&app.ctx.home.join(dir), &app.ctx.home);
        Block::default()
            .borders(Borders::ALL)
            .title(format!(" 空間歷史 · {path} · 近 {n} 天 "))
    };
    let inner = Block::default().borders(Borders::ALL).inner(area);
    let chart_w = inner.width.saturating_sub(AXIS_W + SIDE_W + 1);
    let n = ((chart_w as usize) + 1) / 3;
    app.hist.cols.set(n.max(1));
    if inner.height < MIN_HEIGHT || n < MIN_COLS {
        f.render_widget(Paragraph::new(" 視窗太小").block(block(0)), area);
        return;
    }
    if app.history.snaps.is_empty() {
        f.render_widget(
            Paragraph::new(" 還沒有紀錄。開著 disk-sweeper 時，每天會自動記錄一次。")
                .block(block(n)),
            area,
        );
        return;
    }
    f.render_widget(block(n), area);
    let [chart, _, side] = Layout::horizontal([
        Constraint::Min(0),
        Constraint::Length(1),
        Constraint::Length(SIDE_W),
    ])
    .areas(inner);

    let cols = app.hist_columns();
    let segs = view::segments(&app.history, &cols, dir);
    let stacks: Vec<Option<Vec<u64>>> = cols
        .iter()
        .map(|c| view::stack(&app.history, c, dir, &segs))
        .collect();
    draw_chart(f, chart, app, &cols, &stacks, segs.len());
    draw_side(f, side, app, &cols, &stacks, &segs);
}

fn draw_chart(
    f: &mut Frame,
    area: Rect,
    app: &App,
    cols: &[DayCol],
    stacks: &[Option<Vec<u64>>],
    n_segs: usize,
) {
    let bar_h = area.height - FOOT_ROWS;
    let max = stacks
        .iter()
        .flatten()
        .map(|v| v.iter().sum::<u64>())
        .max()
        .unwrap_or(0);
    let buf = f.buffer_mut();
    // Y 軸：0、1/3、2/3、最大值
    for k in 0..=3u16 {
        let row = area.y + bar_h - (bar_h * k / 3).min(bar_h);
        let y = row.min(area.y + bar_h - 1).max(area.y);
        let label = format_size(max / 3 * k as u64);
        let label = if k == 0 { "0".to_string() } else { label };
        buf.set_string(area.x, y, format!("{label:>5} ┤"), Style::default());
    }
    for y in area.y..area.y + bar_h {
        if buf[(area.x + AXIS_W - 1, y)].symbol() == " " {
            buf.set_string(area.x + AXIS_W - 1, y, "│", Style::default());
        }
    }
    let x0 = area.x + AXIS_W;
    let axis_y = area.y + bar_h;
    let width = area.width - AXIS_W;
    buf.set_string(area.x + AXIS_W - 1, axis_y, "┼", Style::default());
    buf.set_string(x0, axis_y, "─".repeat(width as usize), Style::default());

    let cursor = app.hist.cursor;
    let mut labels: Vec<(u16, String, bool)> = Vec::new();
    for (i, (col, st)) in cols.iter().zip(stacks).enumerate() {
        let x = x0 + (i as u16) * 3;
        if let Some(vals) = st {
            let mut y = axis_y;
            for (k, rows) in stack_rows(vals, max, bar_h).into_iter().enumerate() {
                for _ in 0..rows {
                    y -= 1;
                    buf.set_string(x, y, "██", Style::default().fg(color(k, n_segs)));
                }
            }
        }
        if col.cleanup {
            buf.set_string(x, axis_y + 1, "▼", Style::default().fg(Color::Red));
        }
        let selected = Some(col.date) == cursor;
        if selected || i % 4 == 0 {
            let text = md(col.date);
            // 選取的日期靠右邊時往左挪，保證一定畫得出來
            let x = if selected {
                x.min((x0 + width).saturating_sub(text.len() as u16))
            } else {
                x
            };
            labels.push((x, text, selected));
        }
    }
    // 選取的日期一定標；其他標籤和它重疊就略過
    let sel = labels
        .iter()
        .find(|l| l.2)
        .map(|l| (l.0, l.0 + l.1.len() as u16));
    let right = x0 + width;
    let mut next_free = x0;
    for (x, text, selected) in &labels {
        let end = x + text.len() as u16;
        let overlaps = sel.is_some_and(|(a, b)| !selected && *x <= b && end >= a);
        if end > right || *x < next_free || overlaps {
            continue;
        }
        let style = if *selected {
            Style::default().add_modifier(Modifier::REVERSED)
        } else {
            Style::default().fg(Color::DarkGray)
        };
        buf.set_string(*x, axis_y + 2, text, style);
        next_free = end + 1;
    }
}

fn draw_side(
    f: &mut Frame,
    area: Rect,
    app: &App,
    cols: &[DayCol],
    stacks: &[Option<Vec<u64>>],
    segs: &[view::Segment],
) {
    let name = |k: usize| -> String {
        segs.get(k).map_or("其他".to_string(), |s| {
            s.dir.rsplit('/').next().unwrap_or(&s.dir).to_string()
        })
    };
    let recorded: Vec<&Vec<u64>> = stacks.iter().flatten().collect();
    let other_growth = match (recorded.first(), recorded.last()) {
        (Some(a), Some(b)) if recorded.len() > 1 => {
            Some(*b.last().unwrap() as i64 - *a.last().unwrap() as i64)
        }
        _ => None,
    };
    let mut lines = vec![Line::from(Span::styled(
        " 增加（可見範圍內）",
        Style::default().add_modifier(Modifier::BOLD),
    ))];
    for k in 0..=segs.len() {
        let growth = if recorded.len() < 2 {
            "—".to_string()
        } else if k < segs.len() {
            delta(segs[k].growth)
        } else {
            other_growth.map_or("—".to_string(), delta)
        };
        let mut style = Style::default();
        if k == app.hist.seg && k < segs.len() {
            style = style.add_modifier(Modifier::REVERSED);
        }
        lines.push(Line::from(vec![
            Span::styled(" █ ", Style::default().fg(color(k, segs.len()))),
            Span::styled(format!("{}{growth:>9}", pad(&name(k), NAME_W)), style),
        ]));
    }
    lines.push(Line::from(""));
    let sel = cols.iter().position(|c| Some(c.date) == app.hist.cursor);
    if let Some(i) = sel {
        let col = &cols[i];
        let mut head = format!(" {}", md(col.date));
        if col.cleanup {
            head.push_str("（▼ 清理後）");
        }
        lines.push(Line::from(Span::styled(
            head,
            Style::default().add_modifier(Modifier::BOLD),
        )));
        let prev = stacks[..i].iter().rev().flatten().next();
        match &stacks[i] {
            Some(vals) => {
                for (k, v) in vals.iter().enumerate() {
                    let d = prev.map_or(String::new(), |p| delta(*v as i64 - p[k] as i64));
                    lines.push(Line::from(format!(
                        " {}{:>7}{d:>8}",
                        pad(&name(k), NAME_W),
                        format_size(*v)
                    )));
                }
            }
            None => lines.push(Line::from(" 沒有紀錄")),
        }
    }
    f.render_widget(Paragraph::new(lines), area);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stack_rows_sum_matches_total() {
        assert_eq!(stack_rows(&[60, 10, 30], 100, 20), vec![12, 2, 6]);
        assert_eq!(stack_rows(&[1, 1, 1], 3, 2).iter().sum::<u16>(), 2);
        assert_eq!(stack_rows(&[50, 0], 100, 10), vec![5, 0]);
    }

    #[test]
    fn stack_rows_zero_max_is_all_zero() {
        assert_eq!(stack_rows(&[0, 0], 0, 10), vec![0, 0]);
    }
}
