# 空間歷史圖表 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 開著 disk-sweeper 時自動記錄各大目錄的大小，並新增 History 分頁，以垂直 stacked bar chart 依日期顯示、可往下鑽，找出悄悄長大的目錄。

**Architecture:** 新增純邏輯模組 `history`（快照的格式、讀寫、依日分桶、分段挑選）。`App` 擁有記憶體中的 `History` 和 History 分頁的狀態，並決定何時該寫入、何時該啟動背景掃描；實際的檔案寫入和背景掃描執行緒由 `main.rs` 負責。背景掃描重用 `scan::scan`，掃完只留下快照。圖表是 `ui/history.rs` 的自訂繪製。

**Tech Stack:** Rust 2021、ratatui 0.29、chrono、serde_json、insta。不新增相依套件。

**Spec:** `docs/superpowers/specs/2026-12-21-usage-history-design.md`（實作前先讀完）

## Global Constraints

- 歷史檔：`~/Library/Application Support/disk-sweeper/history.jsonl`，JSONL，只附加，`"v":1`
- 收錄：`kind == Dir`、深度 1–3、`size ≥ 1 GiB`（`1 << 30`）；路徑相對於 `$HOME`，以 `/` 分隔
- `kind` 字串：`startup` | `rescan` | `periodic` | `cleanup`
- 週期：距最後一筆 ≥ 24 小時（`86_400` 秒）才做 periodic
- 背景掃描 `ScanOptions.threads = 2`，`min_node_size` 與前景相同；同時最多一個
- 只在掃描根目錄 == `ctx.home` 時寫入；dry-run 不寫 `cleanup`
- 分段最多 5 個 + 「其他」；長條寬 2 欄、間隔 1 欄；高度 < 8 或放不下 7 根時顯示「視窗太小」
- History 按鍵：←→/h l 移動日期，↑↓/k j 選分段，⏎ 往下鑽，Esc/Backspace 返回；`d`、`space` 無作用
- 所有使用者可見文字為台灣正體中文（文案照 spec 原文）
- 背景掃描絕不修改 `App.tree`、`marks`、`explore`、`suggestions`、`mode`

## Review Focus

1. **最後一行寫到一半**（程式被砍時）：載入時略過；下一次 append 必須另起新行，不能接在殘行後面一起壞掉 → Task 1 `append_after_truncated_line_starts_new_line`
2. **時鐘倒退／最後一筆在未來**（手動改時間）：不能因此永遠不再記錄；`last_ts > now` 視為該記錄 → Task 1 `periodic_when_last_is_in_future`
3. **歷史檔寫不進去**（權限、磁碟滿）：顯示狀態訊息，且不能每一圈主迴圈都重新觸發背景掃描；失敗後 1 小時才重試 → Task 3 `write_failure_backs_off_one_hour`
4. **新機器或乾淨的 home，沒有任何 ≥ 1 GiB 目錄**：`dirs` 為空，`$HOME` 圖只有「其他」一段，不能 panic 或空白 → Task 2 `segments_empty_when_no_children`、Task 4 `history_only_other_snapshot`
5. **CJK 或很長的目錄名稱**出現在圖例：用 `pad()` 依顯示寬度截斷，不能把圖例或明細擠歪 → Task 4 快照 `history_screen` 的資料裡含 `Library/Application Support/中文 App`

---

## File Structure

- Create `src/history/mod.rs`：`Kind`、`Snapshot`、`History`（載入／附加／last_ts）、`should_record_periodic`
- Create `src/history/view.rs`：依日排列的欄位、分段挑選、每欄各段的大小（純函式，給 App 按鍵和 UI 共用）
- Create `src/ui/history.rs`：History 分頁的繪製、堆疊列數計算
- Modify `src/lib.rs`：`pub mod history;`
- Modify `src/context.rs`：`data_dir()`
- Modify `src/safety/forbidden.rs`：`PROTECTED_TREE` 加 `Library/Application Support/disk-sweeper`
- Modify `src/app.rs`：`Mode::History`、History 狀態與按鍵、寫入／背景掃描的決策
- Modify `src/ui/mod.rs`：分頁標籤、footer 按鍵、History 在 tree 為 None 時也能畫
- Modify `src/main.rs`：載入歷史、`spawn_snapshot`、主迴圈的 tick／寫檔
- Modify `README.md`：說明 History 分頁

---

### Task 1: 歷史資料格式與讀寫

**Files:**
- Create: `src/history/mod.rs`
- Modify: `src/lib.rs`、`src/context.rs`、`src/safety/forbidden.rs`

**Interfaces:**
- Produces:
  - `#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)] #[serde(rename_all = "lowercase")] pub enum Kind { Startup, Rescan, Periodic, Cleanup }`
  - `#[derive(Clone, Debug, PartialEq)] pub struct Snapshot { pub ts: i64, pub kind: Kind, pub total: u64, pub errors: u64, pub dirs: BTreeMap<String, u64> }`
  - `pub const MIN_DIR_SIZE: u64 = 1 << 30; pub const MAX_DEPTH: usize = 3; pub const PERIOD_SECS: i64 = 86_400;`
  - `impl Snapshot { pub fn from_tree(tree: &Tree, ts: i64, kind: Kind, errors: u64) -> Snapshot; pub fn size_of(&self, dir: &str) -> Option<u64> }`：`size_of("")` 回傳 `Some(total)`
  - `#[derive(Default, Debug)] pub struct History { pub snaps: Vec<Snapshot> }`
  - `impl History { pub fn load(path: &Path) -> History; pub fn append(path: &Path, s: &Snapshot) -> io::Result<()>; pub fn push(&mut self, s: Snapshot); pub fn last_ts(&self) -> Option<i64> }`：`push` 依 `ts` 維持排序；`load` 結果依 `ts` 排序
  - `pub fn should_record_periodic(last_ts: Option<i64>, now: i64) -> bool`
  - `Context::data_dir(&self) -> PathBuf`；`pub fn history_path(ctx: &Context) -> PathBuf`（`data_dir().join("history.jsonl")`）

- [ ] **Step 1: 寫失敗的測試**（`src/history/mod.rs` 的 `#[cfg(test)]`，用 `tree::testutil::tree_from`、`tempfile`）
  - `from_tree_keeps_dirs_at_least_1gib_up_to_depth_3`：樹含 `Library/Developer/Xcode/DerivedData/x`=5 GiB、`Library/Caches/a`=512 MiB、`Projects/big.iso`=2 GiB（檔案）。斷言 `dirs` 正好是 `{"Library":…, "Library/Developer":5G, "Library/Developer/Xcode":5G}`；不含 `Library/Developer/Xcode/DerivedData`（深度 4）、`Library/Caches`（< 1 GiB）、`Projects/big.iso`（檔案）；`Projects`（2 GiB 目錄）有收錄；`total` == 根節點大小
  - `jsonl_roundtrip`：`append` 兩筆後 `load`，結果相等；檔案每行開頭是 `{"v":1,`，`kind` 序列化為 `"periodic"`，`dirs` 為 `[["Library",123]]` 形式
  - `load_skips_bad_lines_and_unknown_versions`：檔案內含 `garbage`、`{"v":2,...}`、一行正常資料 → 只載入 1 筆
  - `load_missing_file_is_empty`
  - `append_creates_parent_dir`
  - `append_after_truncated_line_starts_new_line`：檔案內容是一筆正常資料加上沒有換行的 `{"v":1,"ts":` → `append` 後 `load` 取得 2 筆
  - `should_record_periodic_cases`：`(None, t)` → true；`(Some(t), t + 86_399)` → false；`(Some(t), t + 86_400)` → true
  - `periodic_when_last_is_in_future`：`(Some(t + 3_600), t)` → true
  - `size_of_root_and_missing`：`size_of("")` == `Some(total)`；未收錄的路徑 → `None`
  - `context.rs`：既有的 `new_canonicalizes_home` 加斷言 `ctx.data_dir().ends_with("Library/Application Support/disk-sweeper")`
  - `forbidden.rs`：`assert!(is_protected_tree_rel("Library/Application Support/disk-sweeper/history.jsonl"))`

- [ ] **Step 2: 執行測試，確認失敗**

  Run: `cargo test history:: context:: forbidden::`
  Expected: 編譯失敗（`history` 模組不存在）

- [ ] **Step 3: 實作**
  - 檔案中每一行的格式（`{"v":1,"ts":…,"kind":…,"total":…,"errors":…,"dirs":[[path,size],…]}`）用一個私有的 serde struct 表示，`dirs` 為 `Vec<(String, u64)>`；與 `Snapshot` 互轉
  - `from_tree`：從根節點做 DFS，深度 1–3 且 `kind == Dir`、`size ≥ MIN_DIR_SIZE` 的節點才收錄；子樹只在節點本身 ≥ 1 GiB 時才往下走（小目錄的子目錄不可能 ≥ 1 GiB）
  - `append`：`create_dir_all(parent)`；以 append 開啟；若檔案非空且最後一個 byte 不是 `\n`，先寫一個 `\n`；再寫入一行加 `\n`
  - `should_record_periodic`：`match last { None => true, Some(l) => l > now || now - l >= PERIOD_SECS }`

- [ ] **Step 4: 執行測試，確認通過**

  Run: `cargo test history:: context:: forbidden::`
  Expected: PASS

- [ ] **Step 5: Commit**

  ```bash
  git add src/history src/lib.rs src/context.rs src/safety/forbidden.rs
  git commit -m "feat: record directory size snapshots to history.jsonl"
  ```

---

### Task 2: 依日排列與分段挑選

**Files:**
- Create: `src/history/view.rs`（在 `history/mod.rs` 加 `pub mod view;`）

**Interfaces:**
- Consumes: Task 1 的 `History`、`Snapshot::size_of`、`Kind`
- Produces:
  - `#[derive(Clone, Debug, PartialEq)] pub struct DayCol { pub date: NaiveDate, pub snap: Option<usize>, pub cleanup: bool }`：`snap` 是 `History.snaps` 的索引，為該日最後一筆；`cleanup` = 該日有任何 `Kind::Cleanup`
  - `pub fn columns(h: &History, tz: &FixedOffset, first: NaiveDate, last: NaiveDate) -> Vec<DayCol>`：`first..=last` 每一天一欄，沒紀錄的 `snap: None`
  - `pub fn date_of(ts: i64, tz: &FixedOffset) -> NaiveDate`
  - `#[derive(Clone, Debug, PartialEq)] pub struct Segment { pub dir: String, pub growth: i64 }`：`dir` 是相對於 home 的完整路徑
  - `pub const MAX_SEGMENTS: usize = 5;`
  - `pub fn children_of<'a>(h: &'a History, cols: &[DayCol], dir: &str) -> BTreeSet<&'a str>`：可見欄位的快照中，路徑是 `dir` 的直接子目錄者（`dir == ""` 時為不含 `/` 的路徑）
  - `pub fn segments(h: &History, cols: &[DayCol], dir: &str) -> Vec<Segment>`
  - `pub fn stack(h: &History, col: &DayCol, dir: &str, segs: &[Segment]) -> Option<Vec<u64>>`：回傳 `segs.len() + 1` 個值（各段，最後一個是「其他」）；該日沒紀錄或沒有 `dir` 時為 `None`
  - `pub fn can_drill(dir: &str) -> bool`：`dir` 的深度 < 3（`""` 深度 0，`"Library"` 為 1）

- [ ] **Step 1: 寫失敗的測試**（時區用 `FixedOffset::east_opt(8 * 3600)`，時間戳取當地中午）
  - `columns_take_last_snapshot_of_each_day_and_leave_gaps`：12/01 有兩筆（早、晚）、12/03 一筆，查 12/01–12/04 → 4 欄；12/01 的 `snap` 指向較晚那筆；12/02、12/04 為 `None`
  - `columns_mark_cleanup_days`：12/01 一筆 `Cleanup` 之後還有一筆 `Periodic` → `cleanup == true`，`snap` 指向 Periodic 那筆
  - `segments_rank_by_growth_not_size`：`$HOME` 下 `Library` 200G→202G、`Projects` 10G→40G、`.docker` 5G→15G → 順序為 `Projects`(+30G)、`.docker`(+10G)、`Library`(+2G)
  - `segments_cap_at_five`：7 個子目錄都有增加 → 5 段
  - `segments_missing_end_counts_as_zero`：`Old` 只在第一天有 3G → growth = −3G；`New` 只在最後一天有 2G → growth = +2G
  - `segments_fall_back_to_largest_when_nothing_grew`：全部減少 → 依最後一天大小取前 5，`growth` 仍為實際（負）值
  - `segments_empty_when_no_children`：快照的 `dirs` 為空 → `segments` 為空，`stack` 回傳 `Some(vec![total])`
  - `stack_other_is_dir_minus_segments`：`$HOME` total 100G，段 `Library`=60G、`Projects`=10G → `[60G, 10G, 30G]`；某段那天沒紀錄 → 該段為 0，其大小算在「其他」
  - `stack_none_when_dir_missing_that_day`：`dir = "Library/Developer"`，那天沒有此路徑 → `None`
  - `children_of_only_direct_children`：`dir = "Library"` 時，不含 `Library/Developer/Xcode`，也不含 `LibraryX`
  - `can_drill_depths`：`""`、`"Library"`、`"Library/Developer"` → true；`"Library/Developer/Xcode"` → false

- [ ] **Step 2: 執行測試，確認失敗**

  Run: `cargo test history::view`
  Expected: 編譯失敗

- [ ] **Step 3: 實作** `view.rs` 的上述函式。`segments`：在有 `snap` 的欄位中取第一個與最後一個；每個子目錄的 `growth = last.size_of(c).unwrap_or(0) as i64 - first.size_of(c).unwrap_or(0) as i64`；若有任何 `growth > 0`，就取 `growth > 0` 的依 growth 遞減（同值依名稱）排序，取前 5；否則依最後一天大小遞減取前 5。只有一個有紀錄的欄位時，growth 全為 0，走退回規則。

- [ ] **Step 4: 執行測試，確認通過**

  Run: `cargo test history::view`
  Expected: PASS

- [ ] **Step 5: Commit**

  ```bash
  git add src/history
  git commit -m "feat: daily columns and growth-ranked segments for history chart"
  ```

---

### Task 3: App 的記錄決策與 History 分頁狀態

**Files:**
- Modify: `src/app.rs`

**Interfaces:**
- Consumes: Task 1 `History`、`Snapshot`、`Kind`、`should_record_periodic`；Task 2 `view::*`
- Produces（`App` 新增的公開欄位／方法）：
  - `Mode::History`
  - `pub history: History`、`pub recording: bool`（根目錄 == home 才為 true；`App::new` 預設 false，由 main 設定）、`pub tz: FixedOffset`（`App::new` 取 `Local::now().offset().fix()`）、`pub bg_running: bool`
  - `pub hist: HistoryView`，`#[derive(Default)] pub struct HistoryView { pub stack: Vec<String>, pub cursor: Option<NaiveDate>, pub last: Option<NaiveDate>, pub seg: usize, pub cols: Cell<usize> }`：`stack` 為空代表 `$HOME`；`last` 是可見範圍的最後一天；`cols` 由 UI 在繪製時寫入可見欄數（預設 0 時按鍵以 30 計）
  - `pub fn hist_dir(&self) -> &str`（`stack.last()` 或 `""`）
  - `pub fn hist_columns(&self) -> Vec<DayCol>`（依 `last` 與 `cols` 算出可見範圍）
  - `pub fn set_recording(&mut self, on: bool)`
  - `pub fn tick(&mut self, now: i64) -> Option<Kind>`：回傳要啟動的背景掃描種類，並將 `bg_running` 設為 true
  - `pub fn on_snapshot(&mut self, s: Snapshot)`：背景掃描完成；`bg_running = false`，排入待寫
  - `pub fn take_pending_writes(&mut self) -> Vec<Snapshot>`
  - `pub fn on_history_written(&mut self, s: Snapshot)`／`pub fn on_history_write_failed(&mut self, err: String, now: i64)`
  - `pub history_error: Option<String>`：寫入成功時清掉
  - 私有：`next_done_kind: Kind`（初始 `Startup`；`begin_rescan` 設為 `Rescan`）、`cleanup_pending: bool`、`retry_after: i64`、`pending_writes: Vec<Snapshot>`、`wall_now: i64`

**行為：**
- `ScanEvent::Done(r)`：若 `recording`，以 `Snapshot::from_tree(&r.tree, self.now, self.next_done_kind, r.errors.len() as u64)` 排入 `pending_writes`（要在 `r.tree` 移進 `self.tree` 之前建）
- `on_history_written`：`history.push(s)`。失敗：設定一個獨立的 `history_error: Option<String>`，顯示「無法寫入空間歷史：{err}」，並設定 `retry_after = now + 3600`
- `tick(now)`：主迴圈每一圈都以牆上時鐘呼叫（只是整數比較），因此睡眠醒來後立即生效，不需要另外的每小時計時器。`wall_now = now`。`!recording || bg_running || tree.is_none() || now < retry_after` → None。`cleanup_pending` → 清掉它，回傳 `Cleanup`。`should_record_periodic(history.last_ts(), now)` → `Periodic`。否則 None
- `on_executed`：`!dry_run` 且任何結果 `outcome == Done` → `cleanup_pending = true`（背景掃描進行中也照設，`tick` 會在它跑完後再觸發，即 spec 5.1 的排隊行為）
- 按鍵：`Tab` 依 Explore → Suggest → History 循環，tree 為 None 時也可以（拿掉 `_ if self.tree.is_none()` 對 Tab 的攔截，但 `d`／`r`／Explore／Suggest 按鍵仍照舊攔截）。第一次進入 History 時，`cursor = last = date_of(wall_now)`（`wall_now` 為 0 時用 `self.now`）
- History 按鍵：←/h、→/l 移動 `cursor` 一天，不超過今天；超出 `[last - cols + 1, last]` 時移動 `last`。↑/k、↓/j 在 `segments(...)` 的段數範圍內（不含「其他」）移動 `seg`。⏎：`can_drill(hist_dir())` 且有選中的段 → push 該段的 `dir`，`seg = 0`。Esc／Backspace：pop。`d`、`space` 在 History 無作用；`r` 照常
- 進度提示：`pub fn bg_hint(&self) -> bool { self.bg_running }`

- [ ] **Step 1: 寫失敗的測試**（`app.rs` tests，沿用 `app_with`，`tz = FixedOffset::east_opt(8*3600)`）
  - `done_queues_startup_snapshot_when_recording`：`set_recording(true)` 後送 `Done` → `take_pending_writes()` 一筆，`kind == Startup`
  - `done_after_rescan_is_rescan_kind`
  - `no_snapshot_when_not_recording`：預設 false → 無待寫；`tick` 永遠回傳 None
  - `tick_starts_periodic_once_per_day`：history 最後一筆在 `now - 86_400` → `tick(now) == Some(Periodic)`；再 `tick(now)` → None（`bg_running`）；`on_snapshot` 後 `on_history_written`，`tick(now + 60)` → None
  - `tick_waits_for_foreground_scan`：`begin_rescan` 後（tree 為 None）→ None
  - `cleanup_triggers_background_scan_even_if_recent`：最後一筆是 1 分鐘前，`on_executed` 一項 Done → `tick` 回傳 `Cleanup`
  - `cleanup_during_background_scan_runs_after_it`：`bg_running` 時 `on_executed` → `tick` 為 None；`on_snapshot` 後 → `Cleanup`
  - `dry_run_cleanup_not_recorded`：`dry_run = true`，`on_executed` → `tick` 不回傳 `Cleanup`
  - `write_failure_backs_off_one_hour`：periodic 觸發 → `on_snapshot` → `on_history_write_failed("x", now)` → `tick(now + 60)` 為 None、`tick(now + 3_600)` 為 `Some(Periodic)`；`app.history_error` 含「無法寫入空間歷史」
  - `background_snapshot_keeps_user_state`：標記一項、Explore 進到子目錄 → `on_snapshot` 後 `marks`、`explore`、`mode` 不變，且 `tree` 的節點數不變
  - `tab_cycles_three_modes_and_works_while_scanning`：tree 為 None 時 Tab 可切到 History
  - `history_keys_move_cursor_and_drill`：兩天的資料，←讓 cursor 前移一天、→不超過今天；⏎ 鑽進第一段，`hist_dir()` 等於該段；Backspace 返回 `""`
  - `cannot_drill_at_depth_three`：stack 為 `["Library","Library/Developer","Library/Developer/Xcode"]` 時 ⏎ 無作用
  - `history_ignores_mark_and_cleanup_keys`：History 中按 `space`、`d` → `marks` 為空、`screen == Main`

- [ ] **Step 2: 執行測試，確認失敗**

  Run: `cargo test app::`
  Expected: 編譯失敗

- [ ] **Step 3: 依上方「行為」實作**

- [ ] **Step 4: 執行測試，確認通過**

  Run: `cargo test`
  Expected: 全部 PASS（既有的 app 測試不受影響）

- [ ] **Step 5: Commit**

  ```bash
  git add src/app.rs
  git commit -m "feat: decide when to record history and add History mode state"
  ```

---

### Task 4: History 分頁繪製

**Files:**
- Create: `src/ui/history.rs`
- Modify: `src/ui/mod.rs`、受影響的既有快照（標題列多一個分頁）

**Interfaces:**
- Consumes: Task 3 的 `App.history`、`hist`、`hist_dir()`、`hist_columns()`、`bg_hint()`；Task 2 的 `segments`、`stack`、`DayCol`
- Produces:
  - `pub fn draw(f: &mut Frame, area: Rect, app: &App)`（`ui/history.rs`）
  - `pub(crate) fn stack_rows(values: &[u64], max: u64, height: u16) -> Vec<u16>`：每段的列數。以累積邊界四捨五入計算：`row_k = round(cum_k / max * height)`，每段 = `row_k - row_{k-1}`，總和 == `round(sum / max * height)`

**畫面要點**（對照 spec 6.2）：
- 區塊標題：` 空間歷史 · {display_path} · 近 {n} 天 `
- 左側 Y 軸寬 6 欄，3–4 個刻度用 `format_size`；X 軸每隔約 10 欄標一個 `M/D`，選取的那天一定標，`cleanup` 的日子下方標 `▼`
- 右側寬 28 欄：上半部圖例（色塊、`pad(name, 14)`，增加量 `+38.2G`／`-1.0G`／只有一筆時 `—`）；選中的那段反白。下半部是選取那天的明細：`M/D`、有 cleanup 時加「（▼ 清理後）」，接著每段的大小與相對前一個有紀錄日子的差
- 段名顯示路徑的最後一個元件；「其他」用 `Color::DarkGray`；5 段的顏色依序是 `Blue, Green, Yellow, Magenta, Cyan`（實作者可調整，需深淺色背景皆可讀）
- 長條：每天 2 欄、間隔 1 欄，從右往左擺，最右邊是 `hist.last`；選取的那天兩欄加底線或反白
- 寫入 `app.hist.cols.set(可見欄數)`
- 高度 < 8 或可見欄數 < 7 → 只顯示「視窗太小」
- 0 筆紀錄 → 「還沒有紀錄。開著 disk-sweeper 時，每天會自動記錄一次。」
- `ui::draw`：`Mode::History` 時，即使 `app.tree.is_none()` 也呼叫 `history::draw`
- 標題列多一個 `History` 分頁；footer 在 History 時顯示 ` ←→/hl 日期  ↑↓/jk 選取  ⏎ 進入  esc 返回  tab 切換  r 重新掃描  ? 說明  q 離開`；`bg_hint()` 時資訊列加「背景記錄空間中…」；`history_error` 有值時以黃色顯示
- 說明畫面（`overlay::draw_help`）加一行：` History：每天自動記錄 ≥ 1 GB 的目錄，看哪個目錄在長大；⏎ 往下一層`

- [ ] **Step 1: 寫失敗的測試**（`ui/mod.rs` tests；`TestBackend::new(110, 24)`；`tz` 固定 +8；`wall_now` 固定）
  - `stack_rows_sum_matches_total`：`stack_rows(&[60, 10, 30], 100, 20) == vec![12, 2, 6]`；`stack_rows(&[1, 1, 1], 3, 2)` 總和為 2
  - `stack_rows_zero_max_is_all_zero`
  - `history_screen`（快照）：5 天的資料，`Library`、`Projects`、`Library/Application Support/中文 App` 各有成長，其中一天有 cleanup
  - `history_drilled_into_library`（快照）
  - `history_empty`（快照）：顯示「還沒有紀錄…」
  - `history_only_other_snapshot`（快照）：一筆 `dirs` 為空的資料
  - `history_too_small`：`TestBackend::new(30, 10)`，畫面含「視窗太小」
  - `history_visible_while_scanning`：tree 為 None、`mode = History` → 畫面含「空間歷史」，不含「掃描中」

- [ ] **Step 2: 執行測試，確認失敗**

  Run: `cargo test ui::`
  Expected: 編譯失敗

- [ ] **Step 3: 實作 `ui/history.rs` 並修改 `ui/mod.rs`**

- [ ] **Step 4: 產生並檢查快照**

  Run: `INSTA_UPDATE=always cargo test ui::`（若有 `cargo insta` 則用 `cargo insta review`）
  逐一打開新的與變動的 `src/ui/snapshots/*.snap` 檢查：既有快照只應有標題列多了 ` History ` 的差異；新快照的長條高度、圖例、日期標籤和 `▼` 都要符合上面的畫面要點

- [ ] **Step 5: 執行全部測試**

  Run: `cargo test && cargo clippy --all-targets -- -D warnings`
  Expected: PASS，沒有 warning

- [ ] **Step 6: Commit**

  ```bash
  git add src/ui
  git commit -m "feat: draw History tab as vertical stacked bars"
  ```

---

### Task 5: 接上主迴圈與背景掃描

**Files:**
- Modify: `src/main.rs`、`README.md`

**Interfaces:**
- Consumes: Task 1 `History::load`、`History::append`、`history_path`、`Snapshot::from_tree`；Task 3 `set_recording`、`tick`、`on_snapshot`、`take_pending_writes`、`on_history_written`、`on_history_write_failed`
- Produces: `fn spawn_snapshot(root: &Path, opts: &ScanOptions, kind: Kind) -> mpsc::Receiver<Snapshot>`（`main.rs`）

- [ ] **Step 1: 實作**
  - 啟動：`app.history = History::load(&history_path(&ctx))`；`app.set_recording(root == ctx.home)`
  - `spawn_snapshot`：clone `opts`，設 `threads = 2`；開執行緒，用一個丟棄用的 channel 呼叫 `scan::scan`；`Snapshot::from_tree(&r.tree, Local::now().timestamp(), kind, r.errors.len() as u64)`，送出後結束（樹在執行緒結束時釋放）
  - `run` 的每一圈（重畫之後、收事件之前）：
    1. `if let Some(kind) = app.tick(Local::now().timestamp())` → `bg = Some(spawn_snapshot(root, opts, kind))`
    2. `bg` 有結果 → `app.on_snapshot(s)`，`bg = None`；執行緒已結束但沒送出（`Disconnected`）→ 同樣清掉 `bg`，並以 `on_history_write_failed("背景掃描失敗", now)` 回報
    3. `for s in app.take_pending_writes()` → `History::append(&path, &s)` → 成功 `on_history_written(s)`，失敗 `on_history_write_failed(e.to_string(), now)`
  - `README.md`：在功能與按鍵說明加入 History 分頁（自動記錄的時機、檔案位置、按鍵）

- [ ] **Step 2: 編譯與測試**

  Run: `cargo build && cargo test && cargo clippy --all-targets -- -D warnings`
  Expected: 全部通過

- [ ] **Step 3: 實機驗證**（用暫存的 home，不碰真正的歷史檔）

  ```bash
  HOME=$(mktemp -d) && mkdir -p "$HOME/Library/Big" && dd if=/dev/zero of="$HOME/Library/Big/f" bs=1m count=1100 && cargo run --release
  ```
  確認：掃描完成後 `$HOME/Library/Application Support/disk-sweeper/history.jsonl` 有一行 `"kind":"startup"`，內含 `["Library",…]`、`["Library/Big",…]`；Tab 切到 History 可以看到一根長條；按 `r` 再多一行 `rescan`；Explore 中 `Library/Application Support/disk-sweeper` 顯示「受保護」。用 `cargo run -- "$HOME/Library"` 執行時，檔案行數不變

- [ ] **Step 4: Commit**

  ```bash
  git add src/main.rs README.md
  git commit -m "feat: record usage history in the background while running"
  ```
