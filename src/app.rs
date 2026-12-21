use std::borrow::Cow;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::{Duration, Instant};

use chrono::{Days, FixedOffset, Local, NaiveDate, Offset};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::action::{procs, ActionResult, Outcome};
use crate::context::Context;
use crate::disk::DiskInfo;
use crate::docker;
use crate::history::view::{self, DayCol};
use crate::history::{self, History, Kind, Snapshot};
use crate::risk::{Handling, Risk, ToolCommand};
use crate::rules::{self, Category, Suggestion};
use crate::safety::{self, ApprovedDocker, ApprovedTarget, Candidate, DockerVerdict, Verdict};
use crate::scan::{self, Progress, ScanError, ScanEvent};
use crate::tree::{NodeId, Tree};
use crate::worktree::{self, Worktree};

const TYPED_CONFIRM_THRESHOLD: u64 = 10 << 30;
const SMALL_ITEM: u64 = 10 << 20;
/// 掃描進度的目前路徑超過這麼久沒變，就提示可能在等 macOS 權限對話框
const SCAN_STALL: Duration = Duration::from_secs(3);
/// 確認清單 PgUp / PgDn 一次捲動的項目數
const CONFIRM_PAGE: usize = 10;
/// History 繪製前還不知道可見欄數時，按鍵以此計算
const DEFAULT_HIST_COLS: usize = 30;
/// 歷史檔寫不進去時，隔多久再試一次背景記錄
const HISTORY_RETRY_SECS: i64 = 3_600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Explore,
    Suggest,
    History,
}

/// History 分頁的瀏覽狀態
#[derive(Debug, Default)]
pub struct HistoryView {
    /// 往下鑽的目錄（相對於 home）；空的代表 `$HOME`
    pub stack: Vec<String>,
    /// 選取的日期
    pub cursor: Option<NaiveDate>,
    /// 可見範圍的最後一天
    pub last: Option<NaiveDate>,
    /// 選取的分段（不含「其他」）
    pub seg: usize,
    /// 繪製時寫入的可見欄數；0 代表還沒畫過
    pub cols: Cell<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Main,
    Confirm,
    Running,
    Result,
    Help,
    Errors,
}

#[derive(Debug, Clone, Copy)]
pub struct Mark {
    pub risk: Risk,
    pub rule_id: Option<&'static str>,
    pub command: Option<ToolCommand>,
}

#[derive(Debug)]
pub struct ConfirmItem {
    pub node: NodeId,
    /// 標記時的風險等級（顯示用；處理方式以 verdict 為準）
    pub risk: Risk,
    pub verdict: Verdict,
}

#[derive(Debug)]
pub struct ConfirmState {
    pub items: Vec<ConfirmItem>,
    /// 標記的 Docker 項目（排在路徑項目之後）
    pub docker: Vec<DockerVerdict>,
    pub warnings: Vec<String>,
    pub need_typed: bool,
    pub input: String,
    /// 清單最上面顯示的是第幾項（從 0 起算）
    pub scroll: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuggestRow {
    Header(Category),
    Item(usize),
    /// `App::docker_items()` 的索引
    Docker(usize),
}

pub enum Effect {
    Execute(Vec<(NodeId, ApprovedTarget)>, Vec<ApprovedDocker>),
    /// 重新掃描：呼叫端要啟動新的掃描執行緒，並呼叫 `App::begin_rescan`
    Rescan,
}

pub struct App {
    pub ctx: Context,
    pub dry_run: bool,
    pub disk: Option<DiskInfo>,
    pub progress: Progress,
    pub tree: Option<Tree>,
    pub errors: Vec<ScanError>,
    pub needs_fda: bool,
    pub suggestions: Vec<Suggestion>,
    pub worktrees: Vec<Worktree>,
    /// 掃描完成、git worktree 還在檢查中
    pub worktrees_pending: bool,
    /// 向 docker 查詢的結果；還沒查完或沒查是 None
    pub docker: Option<docker::Scan>,
    pub docker_pending: bool,
    /// 已標記的 Docker 項目（`docker_items()` 的索引）
    pub docker_marks: BTreeSet<usize>,
    sugg_by_node: HashMap<NodeId, usize>,
    pub mode: Mode,
    pub screen: Screen,
    /// 目錄堆疊：(目錄, 游標)，最後一個是目前所在目錄
    pub explore: Vec<(NodeId, usize)>,
    pub suggest_cursor: usize,
    pub expanded: [bool; Category::ALL.len()],
    pub show_small: bool,
    pub marks: BTreeMap<NodeId, Mark>,
    pub confirm: Option<ConfirmState>,
    pub results: Vec<ActionResult>,
    pub freed: Option<i64>,
    pub status: Option<String>,
    pub quit: bool,
    /// 最近一次掃描進度的目前路徑改變的時間
    pub last_progress_change: Instant,
    now: i64,
    pub history: History,
    /// 掃描根目錄是 home 時才記錄
    pub recording: bool,
    pub tz: FixedOffset,
    pub hist: HistoryView,
    /// 背景記錄掃描進行中
    pub bg_running: bool,
    /// 最近一次寫入歷史檔失敗的訊息；寫入成功時清掉
    pub history_error: Option<String>,
    next_done_kind: Kind,
    cleanup_pending: bool,
    retry_after: i64,
    pending_writes: Vec<Snapshot>,
    wall_now: i64,
}

impl App {
    pub fn new(ctx: Context, dry_run: bool, disk: Option<DiskInfo>, now: i64) -> Self {
        Self {
            ctx,
            dry_run,
            disk,
            progress: Progress::default(),
            tree: None,
            errors: Vec::new(),
            needs_fda: false,
            suggestions: Vec::new(),
            worktrees: Vec::new(),
            worktrees_pending: false,
            docker: None,
            docker_pending: false,
            docker_marks: BTreeSet::new(),
            sugg_by_node: HashMap::new(),
            mode: Mode::Explore,
            screen: Screen::Main,
            explore: Vec::new(),
            suggest_cursor: 0,
            expanded: [true; Category::ALL.len()],
            show_small: false,
            marks: BTreeMap::new(),
            confirm: None,
            results: Vec::new(),
            freed: None,
            status: None,
            quit: false,
            last_progress_change: Instant::now(),
            now,
            history: History::default(),
            recording: false,
            tz: Local::now().offset().fix(),
            hist: HistoryView::default(),
            bg_running: false,
            history_error: None,
            next_done_kind: Kind::Startup,
            cleanup_pending: false,
            retry_after: 0,
            pending_writes: Vec::new(),
            wall_now: 0,
        }
    }

    pub fn on_scan_event(&mut self, ev: ScanEvent) {
        match ev {
            ScanEvent::Progress(p) => {
                if p.current != self.progress.current {
                    self.last_progress_change = Instant::now();
                }
                self.progress = p;
            }
            ScanEvent::Done(r) => {
                if self.recording {
                    let errors = r.errors.len() as u64;
                    self.pending_writes.push(Snapshot::from_tree(
                        &r.tree,
                        self.now,
                        self.next_done_kind,
                        errors,
                    ));
                }
                self.needs_fda = scan::needs_full_disk_access(&r.errors, &self.ctx.home);
                self.errors = r.errors;
                self.worktrees.clear();
                self.worktrees_pending = !r.git_dirs.is_empty();
                self.explore = vec![(r.tree.root(), 0)];
                self.status = Some(format!("掃描完成，耗時 {:.1} 秒", r.elapsed.as_secs_f64()));
                self.tree = Some(r.tree);
                self.refresh_suggestions();
                // 掃描完成先顯示清理建議；Tab 可切回 Explore
                self.mode = Mode::Suggest;
                self.suggest_cursor = 0;
            }
            ScanEvent::Docker(scan) => {
                self.docker = Some(scan);
                self.docker_pending = false;
                self.docker_marks.clear();
                self.clamp_suggest_cursor();
            }
            ScanEvent::Worktrees(wts) => {
                self.worktrees = wts;
                self.worktrees_pending = false;
                self.refresh_suggestions();
                self.clamp_suggest_cursor();
            }
        }
    }

    /// 規則建議加上 worktree 建議。worktree 本身的節點以 worktree 判斷為準；
    /// 可移除的 worktree 會整個移除，裡面個別的建議（node_modules 等）不再列出。
    fn refresh_suggestions(&mut self) {
        if let Some(tree) = &self.tree {
            let wts: Vec<&Worktree> = self
                .worktrees
                .iter()
                .filter(|w| safety::protection_reason(&tree.path_of(w.node), &self.ctx).is_none())
                .collect();
            let wt_nodes: HashSet<NodeId> = wts.iter().map(|w| w.node).collect();
            let mut sugg = rules::evaluate(tree, &self.ctx, self.now);
            sugg.retain(|s| {
                !wt_nodes.contains(&s.node)
                    && !wts
                        .iter()
                        .any(|w| w.removable() && tree.is_ancestor(w.node, s.node))
            });
            sugg.extend(wts.iter().map(|w| Suggestion {
                node: w.node,
                rule_id: worktree::RULE_ID,
                category: Category::Worktree,
                risk: if w.removable() {
                    Risk::Worktree
                } else {
                    Risk::Protected
                },
                description: Cow::Owned(w.description()),
                command: None,
                size: tree.node(w.node).size,
            }));
            sugg.sort_by_key(|s| std::cmp::Reverse(s.size));
            self.suggestions = sugg;
            self.sugg_by_node = self
                .suggestions
                .iter()
                .enumerate()
                .map(|(i, s)| (s.node, i))
                .collect();
        }
    }

    /// 掃描中且目前路徑超過 3 秒沒變（可能卡在 macOS 權限對話框）
    pub fn scan_stalled(&self) -> bool {
        self.stalled_at(Instant::now())
    }

    pub(crate) fn stalled_at(&self, now: Instant) -> bool {
        self.tree.is_none() && now.saturating_duration_since(self.last_progress_change) > SCAN_STALL
    }

    pub fn explore_children(&self) -> Vec<NodeId> {
        match (&self.tree, self.explore.last()) {
            (Some(t), Some(&(dir, _))) => t.children_sorted_by_size(dir),
            _ => Vec::new(),
        }
    }

    pub fn suggestion_for(&self, id: NodeId) -> Option<&Suggestion> {
        self.sugg_by_node.get(&id).map(|&i| &self.suggestions[i])
    }

    pub fn visible_items(&self, cat: Category) -> impl Iterator<Item = usize> + '_ {
        self.suggestions
            .iter()
            .enumerate()
            .filter(move |(_, s)| s.category == cat && (self.show_small || s.size >= SMALL_ITEM))
            .map(|(i, _)| i)
    }

    pub fn suggest_rows(&self) -> Vec<SuggestRow> {
        let mut rows = Vec::new();
        for cat in Category::ALL {
            rows.push(SuggestRow::Header(cat));
            if self.expanded[cat as usize] {
                rows.extend(self.visible_items(cat).map(SuggestRow::Item));
                if cat == Category::Docker {
                    rows.extend(self.visible_docker().map(SuggestRow::Docker));
                }
            }
        }
        rows
    }

    /// 呼叫端已啟動 docker 查詢：結果送到之前，Docker 類別顯示「檢查中」
    pub fn expect_docker(&mut self) {
        self.docker_pending = true;
    }

    pub fn docker_items(&self) -> &[docker::Item] {
        match &self.docker {
            Some(docker::Scan::Ready { items, .. }) => items,
            _ => &[],
        }
    }

    /// 要顯示的 Docker 項目。小項目以完整大小判斷：獨占部分很小、
    /// 但和其他 image 共用很大的 image 不該被藏起來。
    pub fn visible_docker(&self) -> impl Iterator<Item = usize> + '_ {
        self.docker_items()
            .iter()
            .enumerate()
            .filter(|(_, i)| self.show_small || i.full_size >= SMALL_ITEM)
            .map(|(i, _)| i)
    }

    pub fn marked_count(&self) -> usize {
        self.marks.len() + self.docker_marks.len()
    }

    pub fn marked_total(&self) -> u64 {
        let paths: u64 = self
            .tree
            .as_ref()
            .map_or(0, |t| self.marks.keys().map(|&id| t.node(id).size).sum());
        let items = self.docker_items();
        paths
            + self
                .docker_marks
                .iter()
                .filter_map(|&i| items.get(i))
                .map(|i| i.size)
                .sum::<u64>()
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Option<Effect> {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.quit = true;
            return None;
        }
        self.status = None;
        match self.screen {
            Screen::Main => self.on_main_key(key),
            Screen::Confirm => self.on_confirm_key(key),
            Screen::Result => {
                // 只有明確的按鍵才關閉結果畫面，避免執行期間誤按的鍵把結果直接跳過
                if matches!(key.code, KeyCode::Enter | KeyCode::Esc | KeyCode::Char('q')) {
                    self.results.clear();
                    self.freed = None;
                    self.screen = Screen::Main;
                }
                None
            }
            Screen::Help | Screen::Errors => {
                self.screen = Screen::Main;
                None
            }
            Screen::Running => None,
        }
    }

    fn on_main_key(&mut self, key: KeyEvent) -> Option<Effect> {
        match key.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('?') => self.screen = Screen::Help,
            KeyCode::Char('u') => self.screen = Screen::Errors,
            KeyCode::Tab => {
                self.mode = match self.mode {
                    Mode::Explore => Mode::Suggest,
                    Mode::Suggest => Mode::History,
                    Mode::History => Mode::Explore,
                };
                if self.mode == Mode::History {
                    let today = self.today();
                    self.hist.cursor = Some(today);
                    self.hist.last = Some(today);
                }
            }
            KeyCode::Char('r') if self.tree.is_some() => return Some(Effect::Rescan),
            code if self.mode == Mode::History => self.on_history_key(code),
            _ if self.tree.is_none() => {}
            KeyCode::Char('d') => self.begin_confirm(),
            code => match self.mode {
                Mode::Explore => self.on_explore_key(code),
                Mode::Suggest => self.on_suggest_key(code),
                Mode::History => {}
            },
        }
        None
    }

    fn on_explore_key(&mut self, code: KeyCode) {
        let children = self.explore_children();
        let Some(&(_, cursor)) = self.explore.last() else {
            return;
        };
        let selected = children.get(cursor).copied();
        match code {
            KeyCode::Down | KeyCode::Char('j') => {
                self.set_explore_cursor((cursor + 1).min(children.len().saturating_sub(1)))
            }
            KeyCode::Up | KeyCode::Char('k') => self.set_explore_cursor(cursor.saturating_sub(1)),
            KeyCode::Right | KeyCode::Enter | KeyCode::Char('l') => {
                if let (Some(id), Some(tree)) = (selected, &self.tree) {
                    if !tree.node(id).children.is_empty() {
                        self.explore.push((id, 0));
                    }
                }
            }
            KeyCode::Left | KeyCode::Backspace | KeyCode::Char('h') => {
                if self.explore.len() > 1 {
                    self.explore.pop();
                }
            }
            KeyCode::Char(' ') => {
                if let Some(id) = selected {
                    self.toggle_mark(id);
                }
            }
            _ => {}
        }
    }

    fn on_history_key(&mut self, code: KeyCode) {
        let today = self.today();
        let cols = self.hist_cols() as u64;
        let (Some(cursor), Some(last)) = (self.hist.cursor, self.hist.last) else {
            return;
        };
        match code {
            KeyCode::Left | KeyCode::Char('h') => {
                let c = cursor - Days::new(1);
                self.hist.cursor = Some(c);
                if c < last - Days::new(cols - 1) {
                    self.hist.last = Some(c + Days::new(cols - 1));
                }
            }
            KeyCode::Right | KeyCode::Char('l') => {
                let c = (cursor + Days::new(1)).min(today);
                self.hist.cursor = Some(c);
                if c > last {
                    self.hist.last = Some(c);
                }
            }
            KeyCode::Up | KeyCode::Char('k') => self.hist.seg = self.hist.seg.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                let n = self.hist_segments().len();
                self.hist.seg = (self.hist.seg + 1).min(n.saturating_sub(1));
            }
            KeyCode::Enter => {
                if view::can_drill(self.hist_dir()) {
                    if let Some(seg) = self.hist_segments().into_iter().nth(self.hist.seg) {
                        self.hist.stack.push(seg.dir);
                        self.hist.seg = 0;
                    }
                }
            }
            KeyCode::Esc | KeyCode::Backspace => {
                self.hist.stack.pop();
                self.hist.seg = 0;
            }
            _ => {}
        }
        // 可見範圍改變後分段可能變少
        let n = self.hist_segments().len();
        self.hist.seg = self.hist.seg.min(n.saturating_sub(1));
    }

    fn today(&self) -> NaiveDate {
        let now = if self.wall_now == 0 {
            self.now
        } else {
            self.wall_now
        };
        view::date_of(now, &self.tz)
    }

    fn hist_cols(&self) -> usize {
        match self.hist.cols.get() {
            0 => DEFAULT_HIST_COLS,
            n => n,
        }
    }

    /// 目前檢視的目錄；`""` 代表 `$HOME`
    pub fn hist_dir(&self) -> &str {
        self.hist.stack.last().map_or("", String::as_str)
    }

    /// 可見範圍的每一天
    pub fn hist_columns(&self) -> Vec<DayCol> {
        let last = self.hist.last.unwrap_or_else(|| self.today());
        let first = last - Days::new(self.hist_cols() as u64 - 1);
        view::columns(&self.history, &self.tz, first, last)
    }

    pub fn hist_segments(&self) -> Vec<view::Segment> {
        view::segments(&self.history, &self.hist_columns(), self.hist_dir())
    }

    pub fn set_recording(&mut self, on: bool) {
        self.recording = on;
    }

    /// 主迴圈每一圈以牆上時鐘呼叫；回傳要啟動的背景記錄掃描
    pub fn tick(&mut self, now: i64) -> Option<Kind> {
        let before = self.today();
        self.wall_now = now;
        let today = self.today();
        // 開著跨過午夜：停在「今天」的圖跟著往前，游標原本在今天也跟著走
        if today > before && self.hist.last == Some(before) {
            self.hist.last = Some(today);
            if self.hist.cursor == Some(before) {
                self.hist.cursor = Some(today);
            }
        }
        if !self.recording || self.bg_running || self.tree.is_none() || now < self.retry_after {
            return None;
        }
        let kind = if self.cleanup_pending {
            self.cleanup_pending = false;
            Kind::Cleanup
        } else if history::should_record_periodic(self.last_recorded_ts(), now) {
            Kind::Periodic
        } else {
            return None;
        };
        self.bg_running = true;
        Some(kind)
    }

    /// 最後一筆紀錄的時間，含還沒寫進檔案的快照
    fn last_recorded_ts(&self) -> Option<i64> {
        let pending = self.pending_writes.iter().map(|s| s.ts).max();
        self.history.last_ts().max(pending)
    }

    /// 背景記錄掃描完成；不動畫面上的樹與標記
    pub fn on_snapshot(&mut self, s: Snapshot) {
        self.bg_running = false;
        self.pending_writes.push(s);
    }

    pub fn take_pending_writes(&mut self) -> Vec<Snapshot> {
        std::mem::take(&mut self.pending_writes)
    }

    pub fn on_history_written(&mut self, s: Snapshot) {
        self.history_error = None;
        self.history.push(s);
    }

    pub fn on_history_write_failed(&mut self, err: String, now: i64) {
        self.history_error = Some(format!("無法寫入空間歷史：{err}"));
        self.retry_after = now + HISTORY_RETRY_SECS;
    }

    pub fn bg_hint(&self) -> bool {
        self.bg_running
    }

    fn set_explore_cursor(&mut self, cursor: usize) {
        if let Some(level) = self.explore.last_mut() {
            level.1 = cursor;
        }
    }

    fn on_suggest_key(&mut self, code: KeyCode) {
        let rows = self.suggest_rows();
        match code {
            KeyCode::Down | KeyCode::Char('j') => {
                self.suggest_cursor = (self.suggest_cursor + 1).min(rows.len().saturating_sub(1))
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.suggest_cursor = self.suggest_cursor.saturating_sub(1)
            }
            KeyCode::Right | KeyCode::Enter | KeyCode::Char('l') => {
                if let Some(SuggestRow::Header(cat)) = rows.get(self.suggest_cursor) {
                    let i = *cat as usize;
                    self.expanded[i] = !self.expanded[i];
                    self.clamp_suggest_cursor();
                }
            }
            KeyCode::Char(' ') => match rows.get(self.suggest_cursor) {
                Some(SuggestRow::Header(cat)) => self.toggle_group(*cat),
                Some(SuggestRow::Item(i)) => {
                    let node = self.suggestions[*i].node;
                    self.toggle_mark(node);
                }
                Some(SuggestRow::Docker(i)) => self.toggle_docker_mark(*i),
                None => {}
            },
            KeyCode::Char('a') => {
                self.show_small = !self.show_small;
                self.clamp_suggest_cursor();
            }
            _ => {}
        }
    }

    fn clamp_suggest_cursor(&mut self) {
        let n = self.suggest_rows().len();
        self.suggest_cursor = self.suggest_cursor.min(n.saturating_sub(1));
    }

    fn toggle_docker_mark(&mut self, i: usize) {
        if self.docker_marks.remove(&i) {
            return;
        }
        match self.docker_items().get(i) {
            Some(item) if item.removable() => {
                self.docker_marks.insert(i);
            }
            Some(item) => self.status = Some(format!("無法標記：{}", item.description)),
            None => {}
        }
    }

    /// 整組標記只選可重建的項目；刪了救不回的 Docker 資料必須逐列標記
    fn toggle_docker_group(&mut self) {
        let items = self.docker_items();
        let regen: Vec<usize> = self
            .visible_docker()
            .filter(|&i| items[i].risk == Risk::Regenerable)
            .collect();
        if regen.is_empty() {
            if items.iter().any(|i| i.removable()) {
                self.status = Some("volume 與 container 刪除後無法復原，請逐列標記".into());
            }
            return;
        }
        if regen.iter().all(|i| self.docker_marks.contains(i)) {
            for i in regen {
                self.docker_marks.remove(&i);
            }
        } else {
            self.docker_marks.extend(regen);
        }
    }

    fn toggle_group(&mut self, cat: Category) {
        if cat == Category::Docker {
            self.toggle_docker_group();
            return;
        }
        let nodes: Vec<NodeId> = self
            .visible_items(cat)
            .filter(|&i| self.suggestions[i].risk != Risk::Protected)
            .map(|i| self.suggestions[i].node)
            .collect();
        if nodes.is_empty() {
            return;
        }
        if nodes.iter().all(|n| self.marks.contains_key(n)) {
            for n in nodes {
                self.marks.remove(&n);
            }
        } else {
            for n in nodes {
                if !self.marks.contains_key(&n) {
                    self.mark(n);
                }
            }
        }
    }

    fn toggle_mark(&mut self, id: NodeId) {
        if self.marks.remove(&id).is_none() {
            self.mark(id);
        }
    }

    /// 標記一個節點：受保護的拒絕；上層已標記的拒絕；已標記的子孫會被取代，避免重複計算與重複刪除。
    fn mark(&mut self, id: NodeId) {
        let Some(tree) = &self.tree else { return };
        if id == tree.root() {
            return;
        }
        if let Some(reason) = safety::protection_reason(&tree.path_of(id), &self.ctx) {
            self.status = Some(format!("無法標記：{reason}"));
            return;
        }
        if self.marks.keys().any(|&m| tree.is_ancestor(m, id)) {
            self.status = Some("上層目錄已標記".into());
            return;
        }
        let mark = match self.sugg_by_node.get(&id) {
            Some(&i) if self.suggestions[i].risk == Risk::Protected => {
                self.status = Some(format!("無法標記：{}", self.suggestions[i].description));
                return;
            }
            Some(&i) => {
                let s = &self.suggestions[i];
                Mark {
                    risk: s.risk,
                    rule_id: Some(s.rule_id),
                    command: s.command,
                }
            }
            None => Mark {
                risk: Risk::UserData,
                rule_id: None,
                command: None,
            },
        };
        self.marks.retain(|&m, _| !tree.is_ancestor(id, m));
        self.marks.insert(id, mark);
    }

    fn begin_confirm(&mut self) {
        let Some(tree) = &self.tree else { return };
        if self.marks.is_empty() && self.docker_marks.is_empty() {
            self.status = Some("尚未標記任何項目".into());
            return;
        }
        let docker: Vec<DockerVerdict> = self
            .docker_marks
            .iter()
            .filter_map(|&i| self.docker_items().get(i))
            .map(|item| safety::review_docker(item.clone(), &self.ctx))
            .collect();
        let docker_approved = || {
            docker.iter().filter_map(|v| match v {
                DockerVerdict::Approved(t) => Some(t.item()),
                DockerVerdict::Rejected { .. } => None,
            })
        };
        let docker_total: u64 = docker_approved().map(|i| i.size).sum();
        let docker_data = docker_approved().any(|i| i.risk == Risk::DockerData);
        let items: Vec<ConfirmItem> = self
            .marks
            .iter()
            .map(|(&id, m)| {
                let n = tree.node(id);
                let c = Candidate {
                    path: tree.path_of(id),
                    risk: m.risk,
                    rule_id: m.rule_id,
                    command: m.command,
                    size: n.size,
                    inode: n.inode,
                    mtime: n.mtime,
                };
                ConfirmItem {
                    node: id,
                    risk: m.risk,
                    verdict: safety::review(c, &self.ctx),
                }
            })
            .collect();
        let approved: Vec<&ApprovedTarget> = items
            .iter()
            .filter_map(|i| match &i.verdict {
                Verdict::Approved(t) => Some(t),
                Verdict::Rejected { .. } => None,
            })
            .collect();
        let total: u64 = approved.iter().map(|t| t.size()).sum::<u64>() + docker_total;
        let need_typed = total > TYPED_CONFIRM_THRESHOLD
            || docker_data
            || approved
                .iter()
                .any(|t| matches!(t.handling(), Handling::Trash | Handling::RemoveWorktree));
        let mut warnings = procs::running_app_warnings(approved.iter().filter_map(|t| t.rule_id()));
        let named = docker_approved()
            .filter(|i| matches!(i.object, docker::Object::NamedVolume { .. }))
            .count();
        if named > 0 {
            warnings.push(format!(
                "含 {named} 個具名 volume：可能是資料庫等資料，刪除後無法復原"
            ));
        }
        self.confirm = Some(ConfirmState {
            items,
            docker,
            warnings,
            need_typed,
            input: String::new(),
            scroll: 0,
        });
        self.screen = Screen::Confirm;
    }

    fn on_confirm_key(&mut self, key: KeyEvent) -> Option<Effect> {
        let state = self.confirm.as_mut()?;
        if key.code == KeyCode::Esc {
            self.cancel_confirm();
            return None;
        }
        // 捲動只用方向鍵與 PgUp / PgDn：需要輸入 yes 時 j / k 是輸入的字元
        let last = (state.items.len() + state.docker.len()).saturating_sub(1);
        let scroll = match key.code {
            KeyCode::Down => Some((state.scroll + 1).min(last)),
            KeyCode::Up => Some(state.scroll.saturating_sub(1)),
            KeyCode::PageDown => Some((state.scroll + CONFIRM_PAGE).min(last)),
            KeyCode::PageUp => Some(state.scroll.saturating_sub(CONFIRM_PAGE)),
            _ => None,
        };
        if let Some(scroll) = scroll {
            state.scroll = scroll;
            return None;
        }
        if state.need_typed {
            match key.code {
                KeyCode::Char(c) => state.input.push(c),
                KeyCode::Backspace => {
                    state.input.pop();
                }
                KeyCode::Enter if state.input == "yes" => return self.confirm_execute(),
                KeyCode::Enter => {
                    state.input.clear();
                    self.status = Some("請輸入 yes 以確認".into());
                }
                _ => {}
            }
            return None;
        }
        match key.code {
            KeyCode::Char('y') => self.confirm_execute(),
            KeyCode::Char('n') => {
                self.cancel_confirm();
                None
            }
            _ => None,
        }
    }

    fn cancel_confirm(&mut self) {
        self.confirm = None;
        self.screen = Screen::Main;
    }

    fn confirm_execute(&mut self) -> Option<Effect> {
        let state = self.confirm.take()?;
        let targets: Vec<(NodeId, ApprovedTarget)> = state
            .items
            .into_iter()
            .filter_map(|i| match i.verdict {
                Verdict::Approved(t) => Some((i.node, t)),
                Verdict::Rejected { .. } => None,
            })
            .collect();
        let docker: Vec<ApprovedDocker> = state
            .docker
            .into_iter()
            .filter_map(|v| match v {
                DockerVerdict::Approved(t) => Some(t),
                DockerVerdict::Rejected { .. } => None,
            })
            .collect();
        if targets.is_empty() && docker.is_empty() {
            self.status = Some("沒有可執行的項目".into());
            self.screen = Screen::Main;
            return None;
        }
        self.screen = Screen::Running;
        Some(Effect::Execute(targets, docker))
    }

    /// `docker_done` 的字串是 `docker::Item::key()`
    pub fn on_executed(
        &mut self,
        done: Vec<(NodeId, ActionResult)>,
        docker_done: Vec<(String, ActionResult)>,
        freed: Option<i64>,
    ) {
        // 移除成功的 Docker 項目不再列出；部分失敗的留著，重新掃描後才會更新
        if let Some(docker::Scan::Ready { items, .. }) = &mut self.docker {
            items.retain(|i| {
                !docker_done
                    .iter()
                    .any(|(key, r)| r.outcome == Outcome::Done && *key == i.key())
            });
        }
        self.docker_marks.clear();
        if let Some(tree) = &mut self.tree {
            for (id, r) in &done {
                if r.outcome == Outcome::Done && !matches!(r.handling, Handling::Command(_)) {
                    tree.subtract(*id);
                }
            }
        }
        // 已移除（或被上層目錄一起清掉）的 worktree 不再列出
        if let Some(tree) = &self.tree {
            self.worktrees.retain(|w| tree.is_attached(w.node));
        }
        if let Some(tree) = &self.tree {
            self.explore = vec![(tree.root(), 0)];
        }
        self.marks.clear();
        self.suggest_cursor = 0;
        self.refresh_suggestions();
        self.results = done
            .into_iter()
            .map(|(_, r)| r)
            .chain(docker_done.into_iter().map(|(_, r)| r))
            .collect();
        self.freed = freed;
        self.screen = Screen::Result;
        if !self.dry_run && self.results.iter().any(|r| r.outcome == Outcome::Done) {
            self.cleanup_pending = true;
        }
    }

    /// 重新掃描前清掉上一次的結果；標記指向舊樹的節點，一併清除
    pub fn begin_rescan(&mut self, disk: Option<DiskInfo>, now: i64) {
        self.next_done_kind = Kind::Rescan;
        self.disk = disk;
        self.now = now;
        self.progress = Progress::default();
        self.tree = None;
        self.errors.clear();
        self.needs_fda = false;
        self.suggestions.clear();
        self.worktrees.clear();
        self.worktrees_pending = false;
        self.docker = None;
        self.docker_pending = false;
        self.docker_marks.clear();
        self.sugg_by_node.clear();
        self.explore.clear();
        self.suggest_cursor = 0;
        self.marks.clear();
        self.status = None;
        self.last_progress_change = Instant::now();
    }

    pub fn on_execute_error(&mut self, msg: String) {
        self.status = Some(msg);
        self.screen = Screen::Main;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::Outcome;
    use crate::scan::{ScanOptions, ScanResult};
    use crate::tree::testutil::{find, tree_from};
    use std::ffi::OsString;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    fn code(k: KeyCode) -> KeyEvent {
        KeyEvent::new(k, KeyModifiers::NONE)
    }

    fn typed(app: &mut App, s: &str) {
        for c in s.chars() {
            assert!(app.on_key(key(c)).is_none());
        }
    }

    /// 以 /h 為 home 的假樹（不碰檔案系統）
    fn app_with(files: &[(&str, u64)]) -> App {
        let ctx = Context {
            home: PathBuf::from("/h"),
            home_dev: 0,
            path_var: OsString::new(),
        };
        let mut app = App::new(ctx, false, None, 1_800_000_000);
        let tree = tree_from("/h", files);
        app.on_scan_event(ScanEvent::Done(ScanResult {
            git_dirs: vec![],
            tree,
            errors: vec![],
            elapsed: Duration::ZERO,
        }));
        app.mode = Mode::Explore; // 多數測試從 Explore 開始操作
        app
    }

    /// 真正掃描 temp home（確認流程需要 safety::review 碰檔案系統）
    fn scanned_app(home: &Path) -> App {
        let ctx = Context::new(home, OsString::from("/usr/bin:/bin")).unwrap();
        let (tx, _rx) = mpsc::channel();
        let result = scan::scan(
            &ctx.home,
            &ScanOptions {
                threads: 2,
                min_node_size: 0,
            },
            &tx,
        );
        let mut app = App::new(ctx, false, None, chrono::Local::now().timestamp());
        app.on_scan_event(ScanEvent::Done(result));
        app.mode = Mode::Explore; // 多數測試從 Explore 開始操作
        app
    }

    fn write(p: &Path, len: usize) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, vec![1u8; len]).unwrap();
    }

    #[test]
    fn done_event_builds_tree_and_suggestions() {
        let app = app_with(&[
            ("Projects/web/package.json", 1),
            ("Projects/web/node_modules/a/i.js", 100),
        ]);
        assert!(app.tree.is_some());
        assert_eq!(app.suggestions.len(), 1);
        assert_eq!(app.suggestions[0].rule_id, "node-modules");
    }

    #[test]
    fn scan_done_switches_to_suggest_mode() {
        let ctx = Context {
            home: PathBuf::from("/h"),
            home_dev: 0,
            path_var: OsString::new(),
        };
        let mut app = App::new(ctx, false, None, 0);
        app.suggest_cursor = 3;
        app.on_scan_event(ScanEvent::Done(ScanResult {
            git_dirs: vec![],
            tree: tree_from("/h", &[("a", 1)]),
            errors: vec![],
            elapsed: Duration::ZERO,
        }));
        assert_eq!(app.mode, Mode::Suggest);
        assert_eq!(app.suggest_cursor, 0);
        app.on_key(code(KeyCode::Tab));
        assert_eq!(app.mode, Mode::History);
    }

    #[test]
    fn keys_are_ignored_while_scanning_except_quit_and_tab() {
        let ctx = Context {
            home: PathBuf::from("/h"),
            home_dev: 0,
            path_var: OsString::new(),
        };
        let mut app = App::new(ctx, false, None, 0);
        assert!(app.on_key(key('r')).is_none());
        app.on_key(key('d'));
        assert_eq!(app.screen, Screen::Main);
        app.on_key(code(KeyCode::Tab)); // History 不需要樹，掃描中也可以切換
        assert_eq!(app.mode, Mode::Suggest);
        app.on_key(key('q'));
        assert!(app.quit);
    }

    #[test]
    fn explore_navigation_enters_backs_and_clamps() {
        let mut app = app_with(&[("a/b/x", 100), ("c", 1)]);
        let tree = app.tree.as_ref().unwrap();
        let (a, c) = (find(tree, "a"), find(tree, "c"));
        assert_eq!(app.explore_children(), vec![a, c]);
        app.on_key(key('j'));
        app.on_key(key('j'));
        assert_eq!(app.explore.last().unwrap().1, 1);
        app.on_key(key('k'));
        app.on_key(key('l'));
        assert_eq!(app.explore.last().unwrap().0, a);
        app.on_key(key('h'));
        assert_eq!(app.explore.len(), 1);
        app.on_key(key('h'));
        assert_eq!(app.explore.len(), 1);
    }

    #[test]
    fn marking_parent_and_child_does_not_double_count() {
        // 先標記父層，再標記子項目 → 子項目被拒絕
        let mut app = app_with(&[("a/b/x", 100), ("a/y", 10)]);
        app.on_key(key(' ')); // 標記 a
        app.on_key(key('l')); // 進入 a
        app.on_key(key(' ')); // 嘗試標記 a/b
        assert_eq!(app.marks.len(), 1);
        assert_eq!(app.marked_total(), 110);
        assert!(app.status.is_some());

        // 先標記子項目，再標記父層 → 子項目被取代
        let mut app = app_with(&[("a/b/x", 100), ("a/y", 10)]);
        app.on_key(key('l'));
        app.on_key(key(' ')); // 標記 a/b
        app.on_key(key('h'));
        app.on_key(key(' ')); // 標記 a
        let a = find(app.tree.as_ref().unwrap(), "a");
        assert_eq!(app.marks.keys().copied().collect::<Vec<_>>(), vec![a]);
        assert_eq!(app.marked_total(), 110);
    }

    #[test]
    fn protected_dirs_cannot_be_marked() {
        let mut app = app_with(&[("Library/Caches/x", 1)]);
        app.on_key(key(' '));
        assert!(app.marks.is_empty());
        assert!(app.status.as_deref().unwrap().contains("無法標記"));
    }

    #[test]
    fn suggest_header_toggles_whole_group() {
        let mut app = app_with(&[
            ("Projects/a/package.json", 1),
            ("Projects/a/node_modules/x", 20 << 20),
            ("Projects/b/package.json", 1),
            ("Projects/b/node_modules/x", 20 << 20),
        ]);
        app.on_key(code(KeyCode::Tab));
        assert_eq!(
            app.suggest_rows()[0],
            SuggestRow::Header(Category::DevTools)
        );
        app.on_key(key(' '));
        assert_eq!(app.marks.len(), 2);
        app.on_key(key(' '));
        assert!(app.marks.is_empty());
    }

    #[test]
    fn small_items_are_hidden_until_toggled() {
        let mut app = app_with(&[
            ("Projects/a/package.json", 1),
            ("Projects/a/node_modules/x", 1),
        ]);
        app.on_key(code(KeyCode::Tab));
        assert_eq!(app.visible_items(Category::DevTools).count(), 0);
        app.on_key(key('a'));
        assert_eq!(app.visible_items(Category::DevTools).count(), 1);
    }

    #[test]
    fn d_without_marks_shows_status() {
        let mut app = app_with(&[("a", 1)]);
        app.on_key(key('d'));
        assert_eq!(app.screen, Screen::Main);
        assert!(app.status.is_some());
    }

    #[test]
    fn trash_items_require_typed_yes() {
        let home = tempfile::tempdir().unwrap();
        write(&home.path().join("Projects/notes.txt"), 10);
        let mut app = scanned_app(home.path());
        app.on_key(key('l')); // 進入 Projects
        app.on_key(key(' ')); // 標記 notes.txt（使用者資料 → 垃圾桶）
        app.on_key(key('d'));
        assert_eq!(app.screen, Screen::Confirm);
        assert!(app.confirm.as_ref().unwrap().need_typed);
        assert!(app.on_key(key('y')).is_none()); // 單按 y 不夠
        assert!(app.on_key(code(KeyCode::Enter)).is_none());
        assert_eq!(app.screen, Screen::Confirm);
        typed(&mut app, "yes");
        let Some(Effect::Execute(targets, _)) = app.on_key(code(KeyCode::Enter)) else {
            panic!("no effect")
        };
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].1.handling(), Handling::Trash);
        assert_eq!(app.screen, Screen::Running);
    }

    #[test]
    fn regenerable_only_accepts_y_and_results_update_tree() {
        let home = tempfile::tempdir().unwrap();
        write(&home.path().join("Projects/web/package.json"), 10);
        write(&home.path().join("Projects/web/node_modules/a/i.js"), 5000);
        let mut app = scanned_app(home.path());
        let root_before = app
            .tree
            .as_ref()
            .unwrap()
            .node(app.tree.as_ref().unwrap().root())
            .size;
        app.on_key(code(KeyCode::Tab));
        app.on_key(key('a')); // 顯示小項目
        app.on_key(key('j')); // 移到 node_modules
        app.on_key(key(' '));
        app.on_key(key('d'));
        assert!(!app.confirm.as_ref().unwrap().need_typed);
        assert!(app.on_key(code(KeyCode::Enter)).is_none()); // 只有 y 會執行
        assert_eq!(app.screen, Screen::Confirm);
        let Some(Effect::Execute(targets, _)) = app.on_key(key('y')) else {
            panic!("no effect")
        };
        let (id, target) = &targets[0];
        let removed = app.tree.as_ref().unwrap().node(*id).size;
        let result = ActionResult {
            path: target.path().to_path_buf(),
            size: target.size(),
            handling: target.handling(),
            outcome: Outcome::Done,
            output: None,
        };
        app.on_executed(vec![(*id, result)], vec![], Some(4096));
        let tree = app.tree.as_ref().unwrap();
        assert_eq!(tree.node(tree.root()).size, root_before - removed);
        assert!(app.suggestions.is_empty());
        assert!(app.marks.is_empty());
        assert_eq!(app.screen, Screen::Result);
        app.on_key(key('x')); // 其他鍵不會關掉結果畫面
        assert_eq!(app.screen, Screen::Result);
        app.on_key(code(KeyCode::Enter));
        assert_eq!(app.screen, Screen::Main);
        assert!(app.results.is_empty());
    }

    #[test]
    fn result_screen_closes_only_on_enter_esc_or_q() {
        for (k, closes) in [
            (key('j'), false),
            (key(' '), false),
            (code(KeyCode::Down), false),
            (code(KeyCode::Enter), true),
            (code(KeyCode::Esc), true),
            (key('q'), true),
        ] {
            let mut app = app_with(&[("a", 1)]);
            app.screen = Screen::Result;
            app.on_key(k);
            assert_eq!(app.screen == Screen::Main, closes, "{k:?}");
            assert!(!app.quit, "q on the result screen must not quit");
        }
    }

    #[test]
    fn confirm_list_scrolls_with_arrows_and_typed_j_goes_to_input() {
        let home = tempfile::tempdir().unwrap();
        for i in 0..5 {
            write(&home.path().join(format!("Projects/f{i}.txt")), 10);
        }
        let mut app = scanned_app(home.path());
        app.on_key(key('l')); // 進入 Projects
        for _ in 0..5 {
            app.on_key(key(' '));
            app.on_key(key('j'));
        }
        app.on_key(key('d'));
        let state = app.confirm.as_ref().unwrap();
        assert!(state.need_typed);
        assert_eq!(state.items.len(), 5);
        assert!(state.items.iter().all(|i| i.risk == Risk::UserData));
        assert_eq!(state.scroll, 0);

        app.on_key(code(KeyCode::Down));
        assert_eq!(app.confirm.as_ref().unwrap().scroll, 1);
        app.on_key(code(KeyCode::PageDown));
        assert_eq!(
            app.confirm.as_ref().unwrap().scroll,
            4,
            "clamped to last item"
        );
        app.on_key(code(KeyCode::Up));
        assert_eq!(app.confirm.as_ref().unwrap().scroll, 3);
        app.on_key(code(KeyCode::PageUp));
        assert_eq!(app.confirm.as_ref().unwrap().scroll, 0);

        // 需要輸入 yes 時，j / k 是輸入的字元，不是捲動
        app.on_key(key('j'));
        app.on_key(key('k'));
        let state = app.confirm.as_ref().unwrap();
        assert_eq!(state.input, "jk");
        assert_eq!(state.scroll, 0);
    }

    #[test]
    fn scan_stall_is_detected_when_current_path_stops_changing() {
        let mut app = App::new(
            Context {
                home: PathBuf::from("/h"),
                home_dev: 0,
                path_var: OsString::new(),
            },
            false,
            None,
            0,
        );
        let t0 = Instant::now();
        assert!(!app.scan_stalled(), "a fresh app is not stalled");
        assert!(app.stalled_at(t0 + Duration::from_secs(4)));
        let p = Progress {
            current: "/h/a".into(),
            ..Progress::default()
        };
        app.on_scan_event(ScanEvent::Progress(p.clone()));
        let changed = app.last_progress_change;
        assert!(changed >= t0);
        assert!(!app.stalled_at(changed + Duration::from_secs(2)));
        assert!(app.stalled_at(changed + Duration::from_secs(4)));
        // 同一個路徑重複回報不算變動
        app.on_scan_event(ScanEvent::Progress(Progress { files: 5, ..p }));
        assert_eq!(app.last_progress_change, changed);
        // 掃描完成後不算卡住
        app.on_scan_event(ScanEvent::Done(ScanResult {
            git_dirs: vec![],
            tree: tree_from("/h", &[("a", 1)]),
            errors: vec![],
            elapsed: Duration::ZERO,
        }));
        assert!(!app.stalled_at(changed + Duration::from_secs(60)));
    }

    #[test]
    fn r_rescans_and_clears_previous_results() {
        let mut app = app_with(&[
            ("Projects/web/package.json", 1),
            ("Projects/web/node_modules/a/i.js", 100),
        ]);
        app.on_key(key(' '));
        assert_eq!(app.marks.len(), 1);
        assert!(matches!(app.on_key(key('r')), Some(Effect::Rescan)));
        app.begin_rescan(None, 0);
        assert!(app.tree.is_none());
        assert!(app.marks.is_empty());
        assert!(app.suggestions.is_empty());
        assert!(app.explore.is_empty());
        // 掃描中再按 r 不會重複觸發
        assert!(app.on_key(key('r')).is_none());
        app.on_scan_event(ScanEvent::Done(ScanResult {
            git_dirs: vec![],
            tree: tree_from("/h", &[("a", 1)]),
            errors: vec![],
            elapsed: Duration::ZERO,
        }));
        assert!(app.tree.is_some());
        assert_eq!(app.mode, Mode::Suggest);
    }

    #[test]
    fn worktrees_join_suggestions_and_only_removable_ones_can_be_marked() {
        let mut app = app_with(&[
            ("Projects/wt-a/.git", 1),
            ("Projects/wt-a/package.json", 1),
            ("Projects/wt-a/node_modules/x", 20 << 20),
            ("Projects/wt-b/.git", 1),
            ("Projects/wt-b/package.json", 1),
            ("Projects/wt-b/node_modules/x", 30 << 20),
        ]);
        let tree = app.tree.as_ref().unwrap();
        let (a, b) = (find(tree, "Projects/wt-a"), find(tree, "Projects/wt-b"));
        let nm_b = find(tree, "Projects/wt-b/node_modules");
        app.on_scan_event(ScanEvent::Worktrees(vec![
            Worktree {
                node: a,
                branch: Some("a".into()),
                status: worktree::Status::Removable {
                    kept_in: "main".into(),
                },
            },
            Worktree {
                node: b,
                branch: Some("b".into()),
                status: worktree::Status::Keep("有未 commit 的修改或未追蹤的檔案".into()),
            },
        ]));
        assert!(!app.worktrees_pending);
        let rules: Vec<(NodeId, Risk)> = app.suggestions.iter().map(|s| (s.node, s.risk)).collect();
        // 可移除的 worktree 裡面的 node_modules 不再另外列；保留的 worktree 裡面的照列
        assert_eq!(
            rules,
            vec![
                (b, Risk::Protected),
                (nm_b, Risk::Regenerable),
                (a, Risk::Worktree)
            ]
        );

        app.on_key(code(KeyCode::Tab));
        let header = app
            .suggest_rows()
            .iter()
            .position(|r| *r == SuggestRow::Header(Category::Worktree))
            .unwrap();
        app.suggest_cursor = header;
        app.on_key(key(' ')); // 整組標記只會標到可移除的
        assert_eq!(app.marks.keys().copied().collect::<Vec<_>>(), vec![a]);

        app.on_key(code(KeyCode::Tab)); // History
        app.on_key(code(KeyCode::Tab)); // Explore
        app.on_key(key('l')); // 進入 Projects
        app.on_key(key(' ')); // wt-b 最大、排第一：無法標記
        assert!(!app.marks.contains_key(&b));
        assert!(app.status.as_deref().unwrap().contains("保留"));
    }

    #[test]
    fn removed_worktree_disappears_from_suggestions() {
        let mut app = app_with(&[("Projects/wt/.git", 1), ("Projects/wt/f", 100)]);
        let wt = find(app.tree.as_ref().unwrap(), "Projects/wt");
        app.on_scan_event(ScanEvent::Worktrees(vec![Worktree {
            node: wt,
            branch: None,
            status: worktree::Status::Removable {
                kept_in: "main".into(),
            },
        }]));
        assert_eq!(app.suggestions.len(), 1);
        let result = ActionResult {
            path: PathBuf::from("/h/Projects/wt"),
            size: 100,
            handling: Handling::RemoveWorktree,
            outcome: Outcome::Done,
            output: None,
        };
        app.on_executed(vec![(wt, result)], vec![], None);
        assert!(app.suggestions.is_empty());
        assert!(app.worktrees.is_empty());
    }

    #[test]
    fn esc_cancels_confirm() {
        let home = tempfile::tempdir().unwrap();
        write(&home.path().join("Projects/notes.txt"), 10);
        let mut app = scanned_app(home.path());
        app.on_key(key('l'));
        app.on_key(key(' '));
        app.on_key(key('d'));
        app.on_key(code(KeyCode::Esc));
        assert_eq!(app.screen, Screen::Main);
        assert!(app.confirm.is_none());
        assert_eq!(app.marks.len(), 1);
    }

    // ── Docker ──

    use crate::docker::testutil::sample_json;
    use std::os::unix::fs::PermissionsExt;

    /// 假樹 + 樣本 Docker 項目；PATH 指向含有假 `docker` 執行檔的暫存目錄
    fn docker_app(bin: &Path) -> App {
        let exe = bin.join("docker");
        fs::write(&exe, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        let mut app = app_with(&[("Movies/raw.mov", 2 << 30)]);
        app.ctx.path_var = bin.as_os_str().to_owned();
        app.expect_docker();
        app.on_scan_event(ScanEvent::Docker(docker::Scan::Ready {
            context: "orbstack".into(),
            items: docker::classify(&sample_json()).unwrap(),
        }));
        app.mode = Mode::Suggest;
        app
    }

    fn docker_index(app: &App, key: &str) -> usize {
        app.docker_items()
            .iter()
            .position(|i| i.key() == key)
            .unwrap_or_else(|| panic!("no docker item {key}"))
    }

    fn select_docker(app: &mut App, key: &str) -> usize {
        let i = docker_index(app, key);
        app.suggest_cursor = app
            .suggest_rows()
            .iter()
            .position(|r| *r == SuggestRow::Docker(i))
            .unwrap_or_else(|| panic!("{key} is not visible"));
        i
    }

    fn docker_rows(app: &App) -> usize {
        app.suggest_rows()
            .iter()
            .filter(|r| matches!(r, SuggestRow::Docker(_)))
            .count()
    }

    #[test]
    fn docker_items_are_listed_and_small_ones_hidden_by_full_size() {
        let bin = tempfile::tempdir().unwrap();
        let mut app = docker_app(bin.path());
        assert!(!app.docker_pending);
        // 已停止的 container 只有 197kB，預設隱藏；dangling image 獨占 21kB 但完整 2.89GB，要顯示
        assert_eq!(docker_rows(&app), 5);
        select_docker(
            &mut app,
            "docker:image:sha256:7d0892fcd348a5e05ab9c26fdbc5259af8db38b60018b8dc75b832796aa741cf",
        );
        app.on_key(key('a'));
        assert_eq!(docker_rows(&app), 6);
    }

    #[test]
    fn named_volume_is_marked_row_by_row_and_warned_about() {
        let bin = tempfile::tempdir().unwrap();
        let mut app = docker_app(bin.path());
        select_docker(&mut app, "docker:volume:odoo-demo_odoo19-db");
        app.on_key(key(' '));
        assert_eq!(app.marked_count(), 1);
        app.on_key(key('d'));
        let state = app.confirm.as_ref().unwrap();
        assert!(state.need_typed);
        assert!(matches!(state.docker[..], [DockerVerdict::Approved(_)]));
        assert!(state.warnings.iter().any(|w| w.contains("1 個具名 volume")));
    }

    #[test]
    fn docker_header_marks_only_regenerable_items() {
        let bin = tempfile::tempdir().unwrap();
        let mut app = docker_app(bin.path());
        app.suggest_cursor = app
            .suggest_rows()
            .iter()
            .position(|r| *r == SuggestRow::Header(Category::Docker))
            .unwrap();
        app.on_key(key(' '));
        let marked: Vec<Risk> = app
            .docker_marks
            .iter()
            .map(|&i| app.docker_items()[i].risk)
            .collect();
        // dangling image、build cache、alpine；匿名 volume 與具名 volume 都不會被整組標記
        assert_eq!(marked, [Risk::Regenerable; 3]);
        assert_eq!(app.marked_count(), 3);
        assert_eq!(app.marked_total(), 21_400 + 300_000_000 + 14_560_000);
        app.on_key(key(' '));
        assert!(app.docker_marks.is_empty());
    }

    #[test]
    fn docker_data_requires_typed_yes_and_regenerable_does_not() {
        let bin = tempfile::tempdir().unwrap();
        let mut app = docker_app(bin.path());
        select_docker(&mut app, "docker:image:alpine:latest");
        app.on_key(key(' '));
        app.on_key(key('d'));
        assert_eq!(app.screen, Screen::Confirm);
        let state = app.confirm.as_ref().unwrap();
        assert!(state.items.is_empty());
        assert!(matches!(state.docker[..], [DockerVerdict::Approved(_)]));
        assert!(!state.need_typed);
        app.on_key(code(KeyCode::Esc));

        let vols = select_docker(&mut app, "docker:volumes");
        app.on_key(key(' '));
        assert!(app.docker_marks.contains(&vols));
        app.on_key(key('d'));
        assert!(app.confirm.as_ref().unwrap().need_typed);
        assert!(app.on_key(key('y')).is_none(), "y 不夠，必須輸入 yes");
        app.on_key(code(KeyCode::Backspace));
        typed(&mut app, "yes");
        let Some(Effect::Execute(targets, docker)) = app.on_key(code(KeyCode::Enter)) else {
            panic!("expected execute effect");
        };
        assert!(targets.is_empty());
        let keys: Vec<String> = docker.iter().map(|t| t.item().key()).collect();
        assert_eq!(keys, ["docker:volumes", "docker:image:alpine:latest"]);
        assert_eq!(app.screen, Screen::Running);
    }

    #[test]
    fn docker_items_are_rejected_at_confirm_when_docker_is_missing() {
        let bin = tempfile::tempdir().unwrap();
        let mut app = docker_app(bin.path());
        fs::remove_file(bin.path().join("docker")).unwrap();
        select_docker(&mut app, "docker:image:alpine:latest");
        app.on_key(key(' '));
        app.on_key(key('d'));
        assert!(matches!(
            app.confirm.as_ref().unwrap().docker[..],
            [DockerVerdict::Rejected { .. }]
        ));
        assert!(app.on_key(key('y')).is_none());
        assert_eq!(app.status.as_deref(), Some("沒有可執行的項目"));
    }

    #[test]
    fn removed_docker_items_disappear_and_rescan_clears_docker_state() {
        let bin = tempfile::tempdir().unwrap();
        let mut app = docker_app(bin.path());
        let before = app.docker_items().len();
        let alpine = select_docker(&mut app, "docker:image:alpine:latest");
        app.on_key(key(' '));
        let result = |outcome| ActionResult {
            path: PathBuf::from("x"),
            size: 1,
            handling: Handling::Docker,
            outcome,
            output: None,
        };
        app.on_executed(
            vec![],
            vec![
                ("docker:image:alpine:latest".into(), result(Outcome::Done)),
                ("docker:volumes".into(), result(Outcome::Failed("x".into()))),
                ("docker:build-cache".into(), result(Outcome::DryRun)),
            ],
            None,
        );
        assert!(!app.docker_marks.contains(&alpine));
        assert!(app.docker_marks.is_empty());
        assert_eq!(app.docker_items().len(), before - 1);
        assert!(app
            .docker_items()
            .iter()
            .all(|i| i.key() != "docker:image:alpine:latest"));
        assert_eq!(app.results.len(), 3);
        assert_eq!(app.screen, Screen::Result);

        app.begin_rescan(None, 0);
        assert!(app.docker.is_none() && app.docker_items().is_empty());
    }

    #[test]
    fn unavailable_docker_shows_no_items() {
        let mut app = app_with(&[("Movies/raw.mov", 2 << 30)]);
        app.on_scan_event(ScanEvent::Docker(docker::Scan::Unavailable(
            "Docker 未啟動或無法連線".into(),
        )));
        assert!(app.docker_items().is_empty());
        assert_eq!(app.suggest_rows().len(), Category::ALL.len() + 1);
    }
}

#[cfg(test)]
mod history_tests {
    use super::*;
    use crate::action::Outcome;
    use crate::history::{Kind, Snapshot};
    use crate::scan::ScanResult;
    use crate::tree::testutil::tree_from;
    use chrono::{FixedOffset, NaiveDate, TimeZone};
    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::time::Duration;

    const G: u64 = 1 << 30;

    fn tz() -> FixedOffset {
        FixedOffset::east_opt(8 * 3600).unwrap()
    }

    /// 12 月 `day` 日當地中午
    fn noon(day: u32) -> i64 {
        tz().with_ymd_and_hms(2026, 12, day, 12, 0, 0)
            .unwrap()
            .timestamp()
    }

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    fn code(k: KeyCode) -> KeyEvent {
        KeyEvent::new(k, KeyModifiers::NONE)
    }

    fn done(app: &mut App) {
        app.on_scan_event(ScanEvent::Done(ScanResult {
            git_dirs: vec![],
            tree: tree_from(
                "/h",
                &[("Library/Caches/x", 2 * G), ("Projects/web/a.js", 100)],
            ),
            errors: vec![],
            elapsed: Duration::ZERO,
        }));
    }

    fn new_app(recording: bool) -> App {
        let ctx = Context {
            home: PathBuf::from("/h"),
            home_dev: 0,
            path_var: OsString::new(),
        };
        let mut app = App::new(ctx, false, None, noon(10));
        app.tz = tz();
        app.set_recording(recording);
        app
    }

    /// 已記錄中、啟動掃描已完成、待寫已清空
    fn recording_app() -> App {
        let mut app = new_app(true);
        done(&mut app);
        for s in app.take_pending_writes() {
            app.on_history_written(s);
        }
        app
    }

    fn snap(ts: i64, kind: Kind, dirs: &[(&str, u64)]) -> Snapshot {
        Snapshot {
            ts,
            kind,
            total: 100 * G,
            errors: 0,
            dirs: dirs.iter().map(|(p, s)| (p.to_string(), *s)).collect(),
        }
    }

    fn cleaned(app: &mut App) {
        let r = ActionResult {
            path: PathBuf::from("/h/x"),
            size: 1,
            handling: Handling::Delete,
            outcome: Outcome::Done,
            output: None,
        };
        let t = app.tree.as_ref().unwrap();
        let id = t.child_named(t.root(), "Projects").unwrap();
        app.on_executed(vec![(id, r)], vec![], None);
    }

    #[test]
    fn done_queues_startup_snapshot_when_recording() {
        let mut app = new_app(true);
        done(&mut app);
        let w = app.take_pending_writes();
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].kind, Kind::Startup);
        assert_eq!(w[0].dirs.get("Library"), Some(&(2 * G)));
        assert!(app.take_pending_writes().is_empty());
    }

    #[test]
    fn unwritten_startup_snapshot_counts_as_recent() {
        let mut app = new_app(true);
        app.history.push(snap(noon(1), Kind::Periodic, &[])); // 很久以前
        done(&mut app); // startup 快照排入待寫，還沒寫進檔案
        assert_eq!(app.tick(noon(10) + 60), None);
    }

    #[test]
    fn future_record_triggers_only_one_background_scan() {
        let mut app = recording_app();
        app.history.push(snap(noon(30), Kind::Periodic, &[])); // 時鐘曾被調快留下的紀錄
        let now = noon(11);
        assert_eq!(app.tick(now), Some(Kind::Periodic));
        app.on_snapshot(snap(now, Kind::Periodic, &[]));
        for s in app.take_pending_writes() {
            app.on_history_written(s);
        }
        assert_eq!(app.tick(now + 60), None);
    }

    #[test]
    fn history_view_follows_today_while_left_open() {
        let mut app = history_app(); // 今天 12/10，停在 12/10
        let d = |n| NaiveDate::from_ymd_opt(2026, 12, n);
        app.tick(noon(12));
        assert_eq!((app.hist.cursor, app.hist.last), (d(12), d(12)));
        // 游標移開今天時，只把可見範圍跟上，游標不動
        app.on_key(code(KeyCode::Left));
        app.tick(noon(13));
        assert_eq!((app.hist.cursor, app.hist.last), (d(11), d(13)));
    }

    #[test]
    fn reentering_history_jumps_to_today() {
        let mut app = history_app();
        app.on_key(code(KeyCode::Left));
        app.on_key(code(KeyCode::Tab)); // Explore
        app.tick(noon(15));
        app.on_key(code(KeyCode::Tab)); // Suggest
        app.on_key(code(KeyCode::Tab)); // History
        let d15 = NaiveDate::from_ymd_opt(2026, 12, 15);
        assert_eq!((app.hist.cursor, app.hist.last), (d15, d15));
    }

    #[test]
    fn segment_selection_clamped_after_scrolling() {
        let mut app = history_app();
        app.hist.seg = 4; // 只有 1 個分段（Library）
        app.on_key(code(KeyCode::Left));
        assert_eq!(app.hist.seg, 0);
        app.on_key(code(KeyCode::Enter));
        assert_eq!(app.hist_dir(), "Library");
    }

    #[test]
    fn done_after_rescan_is_rescan_kind() {
        let mut app = recording_app();
        app.begin_rescan(None, noon(11));
        done(&mut app);
        let w = app.take_pending_writes();
        assert_eq!(w[0].kind, Kind::Rescan);
        assert_eq!(w[0].ts, noon(11));
    }

    #[test]
    fn no_snapshot_when_not_recording() {
        let mut app = new_app(false);
        done(&mut app);
        assert!(app.take_pending_writes().is_empty());
        assert_eq!(app.tick(noon(20)), None);
    }

    #[test]
    fn tick_starts_periodic_once_per_day() {
        let mut app = recording_app();
        let now = noon(10) + 86_400;
        assert_eq!(app.tick(now - 60), None);
        assert_eq!(app.tick(now), Some(Kind::Periodic));
        assert!(app.bg_running);
        assert_eq!(app.tick(now), None);
        app.on_snapshot(snap(now, Kind::Periodic, &[]));
        assert!(!app.bg_running);
        for s in app.take_pending_writes() {
            app.on_history_written(s);
        }
        assert_eq!(app.tick(now + 60), None);
    }

    #[test]
    fn tick_waits_for_foreground_scan() {
        let mut app = recording_app();
        app.begin_rescan(None, noon(12));
        assert_eq!(app.tick(noon(12)), None);
    }

    #[test]
    fn cleanup_triggers_background_scan_even_if_recent() {
        let mut app = recording_app();
        cleaned(&mut app);
        assert_eq!(app.tick(noon(10) + 60), Some(Kind::Cleanup));
        app.on_snapshot(snap(noon(10) + 120, Kind::Cleanup, &[]));
        assert_eq!(app.tick(noon(10) + 180), None);
    }

    #[test]
    fn cleanup_during_background_scan_runs_after_it() {
        let mut app = recording_app();
        assert_eq!(app.tick(noon(11)), Some(Kind::Periodic));
        cleaned(&mut app);
        assert_eq!(app.tick(noon(11) + 10), None);
        app.on_snapshot(snap(noon(11) + 20, Kind::Periodic, &[]));
        assert_eq!(app.tick(noon(11) + 30), Some(Kind::Cleanup));
    }

    #[test]
    fn dry_run_cleanup_not_recorded() {
        let mut app = recording_app();
        app.dry_run = true;
        cleaned(&mut app);
        assert_eq!(app.tick(noon(10) + 60), None);
    }

    #[test]
    fn write_failure_backs_off_one_hour() {
        let mut app = recording_app();
        let now = noon(11);
        assert_eq!(app.tick(now), Some(Kind::Periodic));
        app.on_snapshot(snap(now, Kind::Periodic, &[]));
        for _ in app.take_pending_writes() {
            app.on_history_write_failed("磁碟已滿".into(), now);
        }
        assert!(app
            .history_error
            .as_deref()
            .is_some_and(|e| e.contains("無法寫入空間歷史") && e.contains("磁碟已滿")));
        assert_eq!(app.tick(now + 60), None);
        assert_eq!(app.tick(now + 3_600), Some(Kind::Periodic));
    }

    #[test]
    fn background_snapshot_keeps_user_state() {
        let mut app = recording_app();
        app.mode = Mode::Explore;
        app.on_key(key('j')); // Projects（Library 本身受保護）
        app.on_key(key(' '));
        app.on_key(code(KeyCode::Enter));
        let (marks, explore) = (app.marks.len(), app.explore.clone());
        let nodes = app.tree.as_ref().unwrap().len();
        assert_eq!(app.tick(noon(11)), Some(Kind::Periodic));
        app.on_snapshot(snap(noon(11), Kind::Periodic, &[]));
        assert_eq!(app.marks.len(), marks);
        assert_eq!(marks, 1);
        assert_eq!(app.explore, explore);
        assert_eq!(app.mode, Mode::Explore);
        assert_eq!(app.tree.as_ref().unwrap().len(), nodes);
    }

    #[test]
    fn tab_cycles_three_modes_and_works_while_scanning() {
        let mut app = new_app(true);
        assert!(app.tree.is_none());
        assert_eq!(app.mode, Mode::Explore);
        app.on_key(code(KeyCode::Tab));
        assert_eq!(app.mode, Mode::Suggest);
        app.on_key(code(KeyCode::Tab));
        assert_eq!(app.mode, Mode::History);
        app.on_key(code(KeyCode::Tab));
        assert_eq!(app.mode, Mode::Explore);
    }

    fn history_app() -> App {
        let mut app = recording_app();
        app.history.push(snap(
            noon(8),
            Kind::Periodic,
            &[("Library", 10 * G), ("Library/Developer", 5 * G)],
        ));
        app.history.push(snap(
            noon(9),
            Kind::Periodic,
            &[("Library", 20 * G), ("Library/Developer", 15 * G)],
        ));
        // 12/10 最後一筆（取代 recording_app 的 startup 那筆）
        app.history.push(snap(
            noon(10) + 30,
            Kind::Periodic,
            &[("Library", 30 * G), ("Library/Developer", 25 * G)],
        ));
        // 設定 wall_now；最後一筆是 recording_app 的 startup（12/10 中午），不到一天不會觸發掃描
        assert_eq!(app.tick(noon(10) + 60), None);
        app.mode = Mode::Suggest;
        app.on_key(code(KeyCode::Tab));
        assert_eq!(app.mode, Mode::History);
        app
    }

    #[test]
    fn history_keys_move_cursor_and_drill() {
        let mut app = history_app();
        let d10 = NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();
        assert_eq!(app.hist.cursor, Some(d10));
        assert_eq!(app.hist.last, Some(d10));
        app.on_key(code(KeyCode::Right)); // 不超過今天
        assert_eq!(app.hist.cursor, Some(d10));
        app.on_key(code(KeyCode::Left));
        assert_eq!(app.hist.cursor, d10.pred_opt());
        app.on_key(code(KeyCode::Enter));
        assert_eq!(app.hist_dir(), "Library");
        app.on_key(code(KeyCode::Enter));
        assert_eq!(app.hist_dir(), "Library/Developer");
        app.on_key(code(KeyCode::Backspace));
        app.on_key(code(KeyCode::Esc));
        assert_eq!(app.hist_dir(), "");
    }

    #[test]
    fn history_cursor_scrolls_visible_range() {
        let mut app = history_app();
        app.hist.cols.set(7);
        for _ in 0..7 {
            app.on_key(key('h'));
        }
        let d3 = NaiveDate::from_ymd_opt(2026, 12, 3).unwrap();
        assert_eq!(app.hist.cursor, Some(d3));
        assert_eq!(app.hist.last, NaiveDate::from_ymd_opt(2026, 12, 9));
        assert_eq!(app.hist_columns().len(), 7);
        assert_eq!(app.hist_columns()[0].date, d3);
    }

    #[test]
    fn cannot_drill_at_depth_three() {
        let mut app = history_app();
        app.hist.stack = vec![
            "Library".into(),
            "Library/Developer".into(),
            "Library/Developer/Xcode".into(),
        ];
        app.on_key(code(KeyCode::Enter));
        assert_eq!(app.hist.stack.len(), 3);
    }

    #[test]
    fn history_ignores_mark_and_cleanup_keys() {
        let mut app = history_app();
        app.on_key(key(' '));
        assert!(app.on_key(key('d')).is_none());
        assert!(app.marks.is_empty());
        assert_eq!(app.screen, Screen::Main);
        assert_eq!(app.mode, Mode::History);
    }
}
