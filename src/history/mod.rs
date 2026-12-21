//! 空間歷史：定期把 ≥ 1 GiB、深度 ≤ 3 的目錄大小記到 history.jsonl。

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub mod view;

use crate::context::Context;
use crate::tree::{NodeKind, Tree};

/// 收錄門檻：小於此大小的目錄不記錄
pub const MIN_DIR_SIZE: u64 = 1 << 30;
/// 收錄深度：`$HOME` 之下第 1–3 層
pub const MAX_DEPTH: usize = 3;
/// 開著時自動記錄的間隔
pub const PERIOD_SECS: i64 = 86_400;
const VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Startup,
    Rescan,
    Periodic,
    Cleanup,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub ts: i64,
    pub kind: Kind,
    /// `$HOME` 根節點大小
    pub total: u64,
    /// 該次掃描無法讀取的路徑數
    pub errors: u64,
    /// 相對於 `$HOME`、以 "/" 分隔的路徑 → 大小
    pub dirs: BTreeMap<String, u64>,
}

/// 檔案中一行的格式
#[derive(Serialize, Deserialize)]
struct Line {
    v: u32,
    ts: i64,
    kind: Kind,
    total: u64,
    errors: u64,
    dirs: Vec<(String, u64)>,
}

impl Snapshot {
    pub fn from_tree(tree: &Tree, ts: i64, kind: Kind, errors: u64) -> Snapshot {
        let mut dirs = BTreeMap::new();
        let mut stack: Vec<_> = tree
            .node(tree.root())
            .children
            .iter()
            .map(|&c| (c, 1usize, String::new()))
            .collect();
        while let Some((id, depth, prefix)) = stack.pop() {
            let n = tree.node(id);
            if n.kind != NodeKind::Dir || n.size < MIN_DIR_SIZE {
                continue;
            }
            let path = if prefix.is_empty() {
                n.name.to_string()
            } else {
                format!("{prefix}/{}", n.name)
            };
            if depth < MAX_DEPTH {
                stack.extend(n.children.iter().map(|&c| (c, depth + 1, path.clone())));
            }
            dirs.insert(path, n.size);
        }
        Snapshot {
            ts,
            kind,
            total: tree.node(tree.root()).size,
            errors,
            dirs,
        }
    }

    /// `""` 代表 `$HOME` 本身；沒有收錄的路徑為 None
    pub fn size_of(&self, dir: &str) -> Option<u64> {
        if dir.is_empty() {
            Some(self.total)
        } else {
            self.dirs.get(dir).copied()
        }
    }

    fn to_line(&self) -> Line {
        Line {
            v: VERSION,
            ts: self.ts,
            kind: self.kind,
            total: self.total,
            errors: self.errors,
            dirs: self.dirs.iter().map(|(p, s)| (p.clone(), *s)).collect(),
        }
    }

    fn from_line(l: Line) -> Option<Snapshot> {
        (l.v == VERSION).then(|| Snapshot {
            ts: l.ts,
            kind: l.kind,
            total: l.total,
            errors: l.errors,
            dirs: l.dirs.into_iter().collect(),
        })
    }
}

/// 依 `ts` 排序的所有快照
#[derive(Default, Debug)]
pub struct History {
    pub snaps: Vec<Snapshot>,
    /// 最近一次記錄的時間（檔案中的最後一行，或之後 push 的那筆）。
    /// 不用 snaps 的最大值：時鐘曾被調快留下的未來紀錄，會讓「該不該記錄」一直成立。
    last_recorded: Option<i64>,
}

impl History {
    /// 讀整個檔案；檔案不存在或讀不到時為空。格式錯誤、版本不認得的行略過。
    pub fn load(path: &Path) -> History {
        let text = fs::read_to_string(path).unwrap_or_default();
        let mut snaps: Vec<Snapshot> = text
            .lines()
            .filter_map(|l| serde_json::from_str::<Line>(l).ok())
            .filter_map(Snapshot::from_line)
            .collect();
        let last_recorded = snaps.last().map(|s| s.ts);
        snaps.sort_by_key(|s| s.ts);
        History {
            snaps,
            last_recorded,
        }
    }

    /// 附加一行。上一行若寫到一半（沒有換行），先補換行，避免接在殘行後面一起壞掉。
    pub fn append(path: &Path, s: &Snapshot) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut f = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(path)?;
        let mut line = String::new();
        if f.metadata()?.len() > 0 {
            f.seek(SeekFrom::End(-1))?;
            let mut last = [0u8; 1];
            f.read_exact(&mut last)?;
            if last[0] != b'\n' {
                line.push('\n');
            }
        }
        line.push_str(&serde_json::to_string(&s.to_line()).map_err(io::Error::other)?);
        line.push('\n');
        f.write_all(line.as_bytes())
    }

    pub fn push(&mut self, s: Snapshot) {
        let i = self.snaps.partition_point(|x| x.ts <= s.ts);
        self.last_recorded = Some(s.ts);
        self.snaps.insert(i, s);
    }

    /// 最近一次記錄的時間（依記錄順序，不是最大的 ts）
    pub fn last_ts(&self) -> Option<i64> {
        self.last_recorded
    }
}

/// 距最後一筆 ≥ 24 小時（或最後一筆在未來，例如時鐘被調回）就該記錄
pub fn should_record_periodic(last_ts: Option<i64>, now: i64) -> bool {
    match last_ts {
        None => true,
        Some(l) => l > now || now - l >= PERIOD_SECS,
    }
}

pub fn history_path(ctx: &Context) -> PathBuf {
    ctx.data_dir().join("history.jsonl")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::testutil::tree_from;
    use std::fs;

    const G: u64 = 1 << 30;

    fn snap(ts: i64, dirs: &[(&str, u64)]) -> Snapshot {
        Snapshot {
            ts,
            kind: Kind::Periodic,
            total: 100 * G,
            errors: 0,
            dirs: dirs.iter().map(|(p, s)| (p.to_string(), *s)).collect(),
        }
    }

    #[test]
    fn from_tree_keeps_dirs_at_least_1gib_up_to_depth_3() {
        let t = tree_from(
            "/h",
            &[
                ("Library/Developer/Xcode/DerivedData/x", 5 * G),
                ("Library/Caches/a", 512 << 20),
                ("Projects/big.iso", 2 * G),
            ],
        );
        let s = Snapshot::from_tree(&t, 42, Kind::Startup, 3);
        let keys: Vec<&str> = s.dirs.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "Library",
                "Library/Developer",
                "Library/Developer/Xcode",
                "Projects"
            ]
        );
        assert_eq!(s.dirs["Library/Developer"], 5 * G);
        assert_eq!(s.dirs["Projects"], 2 * G);
        assert_eq!(s.total, t.node(t.root()).size);
        assert_eq!((s.ts, s.kind, s.errors), (42, Kind::Startup, 3));
    }

    #[test]
    fn jsonl_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("history.jsonl");
        let a = snap(1, &[("Library", 123)]);
        let b = snap(2, &[]);
        History::append(&p, &a).unwrap();
        History::append(&p, &b).unwrap();
        assert_eq!(History::load(&p).snaps, vec![a, b]);
        let text = fs::read_to_string(&p).unwrap();
        for line in text.lines() {
            assert!(line.starts_with(r#"{"v":1,"#), "{line}");
        }
        assert!(text.contains(r#""kind":"periodic""#));
        assert!(text.contains(r#""dirs":[["Library",123]]"#));
    }

    #[test]
    fn load_skips_bad_lines_and_unknown_versions() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("h.jsonl");
        let good = r#"{"v":1,"ts":5,"kind":"cleanup","total":9,"errors":0,"dirs":[]}"#;
        let v2 = r#"{"v":2,"ts":6,"kind":"cleanup","total":9,"errors":0,"dirs":[]}"#;
        fs::write(&p, format!("garbage\n{v2}\n{good}\n")).unwrap();
        let h = History::load(&p);
        assert_eq!(h.snaps.len(), 1);
        assert_eq!(h.snaps[0].kind, Kind::Cleanup);
    }

    #[test]
    fn load_missing_file_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        assert!(History::load(&dir.path().join("nope")).snaps.is_empty());
    }

    #[test]
    fn append_creates_parent_dir() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a/b/history.jsonl");
        History::append(&p, &snap(1, &[])).unwrap();
        assert_eq!(History::load(&p).snaps.len(), 1);
    }

    #[test]
    fn append_after_truncated_line_starts_new_line() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("h.jsonl");
        History::append(&p, &snap(1, &[])).unwrap();
        let mut text = fs::read_to_string(&p).unwrap();
        text.push_str(r#"{"v":1,"ts":"#);
        fs::write(&p, text).unwrap();
        History::append(&p, &snap(2, &[])).unwrap();
        let ts: Vec<i64> = History::load(&p).snaps.iter().map(|s| s.ts).collect();
        assert_eq!(ts, [1, 2]);
    }

    #[test]
    fn load_sorts_and_push_keeps_order() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("h.jsonl");
        History::append(&p, &snap(9, &[])).unwrap();
        History::append(&p, &snap(3, &[])).unwrap();
        let mut h = History::load(&p);
        assert_eq!(h.last_ts(), Some(3)); // 檔案的最後一行
        h.push(snap(5, &[]));
        let ts: Vec<i64> = h.snaps.iter().map(|s| s.ts).collect();
        assert_eq!(ts, [3, 5, 9]);
        assert_eq!(h.last_ts(), Some(5)); // 依記錄順序，不是最大值
        assert_eq!(History::default().last_ts(), None);
    }

    #[test]
    fn should_record_periodic_cases() {
        let t = 1_800_000_000;
        assert!(should_record_periodic(None, t));
        assert!(!should_record_periodic(Some(t), t + 86_399));
        assert!(should_record_periodic(Some(t), t + 86_400));
    }

    #[test]
    fn periodic_when_last_is_in_future() {
        let t = 1_800_000_000;
        assert!(should_record_periodic(Some(t + 3_600), t));
    }

    #[test]
    fn size_of_root_and_missing() {
        let s = snap(1, &[("Library", 7)]);
        assert_eq!(s.size_of(""), Some(100 * G));
        assert_eq!(s.size_of("Library"), Some(7));
        assert_eq!(s.size_of("Projects"), None);
    }
}
