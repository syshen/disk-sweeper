//! History 圖表要畫什麼：依日排列的欄位、依增加量挑選的分段、每欄各段的大小。

use std::cmp::Reverse;
use std::collections::BTreeSet;

use chrono::{DateTime, FixedOffset, NaiveDate};

use super::{History, Kind, MAX_DEPTH};

/// 圖上最多幾個分段（不含「其他」）
pub const MAX_SEGMENTS: usize = 5;

/// 圖上的一天
#[derive(Clone, Debug, PartialEq)]
pub struct DayCol {
    pub date: NaiveDate,
    /// `History.snaps` 的索引：該日最後一筆
    pub snap: Option<usize>,
    /// 該日有 `Kind::Cleanup` 紀錄
    pub cleanup: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    /// 相對於 home 的完整路徑
    pub dir: String,
    /// 可見範圍內最後一筆 − 第一筆
    pub growth: i64,
}

pub fn date_of(ts: i64, tz: &FixedOffset) -> NaiveDate {
    DateTime::from_timestamp(ts, 0)
        .unwrap_or_default()
        .with_timezone(tz)
        .date_naive()
}

/// `first..=last` 每一天一欄
pub fn columns(h: &History, tz: &FixedOffset, first: NaiveDate, last: NaiveDate) -> Vec<DayCol> {
    let mut cols: Vec<DayCol> = first
        .iter_days()
        .take_while(|d| *d <= last)
        .map(|date| DayCol {
            date,
            snap: None,
            cleanup: false,
        })
        .collect();
    for (i, s) in h.snaps.iter().enumerate() {
        let date = date_of(s.ts, tz);
        if date < first || date > last {
            continue;
        }
        let col = &mut cols[(date - first).num_days() as usize];
        col.snap = Some(i); // snaps 依 ts 排序，最後寫入的就是當天最後一筆
        col.cleanup |= s.kind == Kind::Cleanup;
    }
    cols
}

fn is_child(path: &str, dir: &str) -> bool {
    let rest = if dir.is_empty() {
        path
    } else {
        match path.strip_prefix(dir).and_then(|r| r.strip_prefix('/')) {
            Some(r) => r,
            None => return false,
        }
    };
    !rest.is_empty() && !rest.contains('/')
}

/// 可見欄位的快照中，`dir` 的直接子目錄
pub fn children_of<'a>(h: &'a History, cols: &[DayCol], dir: &str) -> BTreeSet<&'a str> {
    cols.iter()
        .filter_map(|c| c.snap)
        .flat_map(|i| h.snaps[i].dirs.keys())
        .map(String::as_str)
        .filter(|p| is_child(p, dir))
        .collect()
}

/// 依增加量挑選分段；沒有任何目錄增加時，改依最後一天的大小挑
pub fn segments(h: &History, cols: &[DayCol], dir: &str) -> Vec<Segment> {
    let mut recorded = cols.iter().filter_map(|c| c.snap);
    let Some(first) = recorded.next() else {
        return Vec::new();
    };
    let last = recorded.next_back().unwrap_or(first);
    let (first, last) = (&h.snaps[first], &h.snaps[last]);
    let size = |s: &super::Snapshot, c: &str| s.size_of(c).unwrap_or(0);
    let mut all: Vec<Segment> = children_of(h, cols, dir)
        .into_iter()
        .map(|c| Segment {
            dir: c.to_string(),
            growth: size(last, c) as i64 - size(first, c) as i64,
        })
        .collect();
    if all.iter().any(|s| s.growth > 0) {
        all.retain(|s| s.growth > 0);
        all.sort_by_key(|s| Reverse(s.growth)); // 穩定排序：同值依名稱
    } else {
        all.sort_by_key(|s| Reverse(size(last, &s.dir)));
    }
    all.truncate(MAX_SEGMENTS);
    all
}

/// 各段大小，最後一個是「其他」；該日沒紀錄或沒有 `dir` 時為 None
pub fn stack(h: &History, col: &DayCol, dir: &str, segs: &[Segment]) -> Option<Vec<u64>> {
    let s = &h.snaps[col.snap?];
    let total = s.size_of(dir)?;
    let mut out: Vec<u64> = segs
        .iter()
        .map(|g| s.size_of(&g.dir).unwrap_or(0))
        .collect();
    let used: u64 = out.iter().sum();
    out.push(total.saturating_sub(used));
    Some(out)
}

/// 深度 3 的目錄沒有記錄子目錄，不能再往下
pub fn can_drill(dir: &str) -> bool {
    let depth = if dir.is_empty() {
        0
    } else {
        dir.split('/').count()
    };
    depth < MAX_DEPTH
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::{Kind, Snapshot};
    use chrono::TimeZone;

    const G: u64 = 1 << 30;

    fn tz() -> FixedOffset {
        FixedOffset::east_opt(8 * 3600).unwrap()
    }

    fn d(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, day).unwrap()
    }

    /// 12 月 `day` 日當地 `hour` 點
    fn at(day: u32, hour: u32) -> i64 {
        tz().with_ymd_and_hms(2026, 12, day, hour, 0, 0)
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

    fn hist(snaps: Vec<Snapshot>) -> History {
        let mut h = History::default();
        for s in snaps {
            h.push(s);
        }
        h
    }

    /// 每天一筆 Periodic，從 12/01 起
    fn daily(days: &[(u64, &[(&str, u64)])]) -> (History, Vec<DayCol>) {
        let h = hist(
            days.iter()
                .enumerate()
                .map(|(i, (total, dirs))| snap(at(i as u32 + 1, 12), Kind::Periodic, *total, dirs))
                .collect(),
        );
        let cols = columns(&h, &tz(), d(1), d(days.len() as u32));
        (h, cols)
    }

    fn names(segs: &[Segment]) -> Vec<&str> {
        segs.iter().map(|s| s.dir.as_str()).collect()
    }

    #[test]
    fn columns_take_last_snapshot_of_each_day_and_leave_gaps() {
        let h = hist(vec![
            snap(at(1, 9), Kind::Startup, 1, &[]),
            snap(at(1, 21), Kind::Periodic, 2, &[]),
            snap(at(3, 12), Kind::Periodic, 3, &[]),
        ]);
        let cols = columns(&h, &tz(), d(1), d(4));
        let dates: Vec<NaiveDate> = cols.iter().map(|c| c.date).collect();
        assert_eq!(dates, [d(1), d(2), d(3), d(4)]);
        assert_eq!(cols[0].snap.map(|i| h.snaps[i].total), Some(2));
        assert_eq!(cols[1].snap, None);
        assert_eq!(cols[2].snap.map(|i| h.snaps[i].total), Some(3));
        assert_eq!(cols[3].snap, None);
        assert!(cols.iter().all(|c| !c.cleanup));
    }

    #[test]
    fn columns_mark_cleanup_days() {
        let h = hist(vec![
            snap(at(1, 9), Kind::Cleanup, 1, &[]),
            snap(at(1, 21), Kind::Periodic, 2, &[]),
        ]);
        let cols = columns(&h, &tz(), d(1), d(1));
        assert!(cols[0].cleanup);
        assert_eq!(h.snaps[cols[0].snap.unwrap()].kind, Kind::Periodic);
    }

    #[test]
    fn date_of_uses_timezone() {
        // UTC 12/01 20:00 = +8 的 12/02 04:00
        let ts = chrono::Utc
            .with_ymd_and_hms(2026, 12, 1, 20, 0, 0)
            .unwrap()
            .timestamp();
        assert_eq!(date_of(ts, &tz()), d(2));
    }

    #[test]
    fn segments_rank_by_growth_not_size() {
        let (h, cols) = daily(&[
            (
                300 * G,
                &[
                    ("Library", 200 * G),
                    ("Projects", 10 * G),
                    (".docker", 5 * G),
                ],
            ),
            (
                350 * G,
                &[
                    ("Library", 202 * G),
                    ("Projects", 40 * G),
                    (".docker", 15 * G),
                ],
            ),
        ]);
        let segs = segments(&h, &cols, "");
        assert_eq!(names(&segs), ["Projects", ".docker", "Library"]);
        assert_eq!(segs[0].growth, 30 * G as i64);
    }

    #[test]
    fn segments_cap_at_five() {
        let first: Vec<(String, u64)> = (0..7).map(|i| (format!("d{i}"), G)).collect();
        let last: Vec<(String, u64)> = (0..7).map(|i| (format!("d{i}"), (2 + i) * G)).collect();
        let f: Vec<(&str, u64)> = first.iter().map(|(p, s)| (p.as_str(), *s)).collect();
        let l: Vec<(&str, u64)> = last.iter().map(|(p, s)| (p.as_str(), *s)).collect();
        let (h, cols) = daily(&[(100 * G, &f), (100 * G, &l)]);
        let segs = segments(&h, &cols, "");
        assert_eq!(segs.len(), MAX_SEGMENTS);
        assert_eq!(names(&segs), ["d6", "d5", "d4", "d3", "d2"]);
    }

    #[test]
    fn segments_missing_end_counts_as_zero() {
        let (h, cols) = daily(&[(100 * G, &[("Old", 3 * G)]), (100 * G, &[("New", 2 * G)])]);
        let segs = segments(&h, &cols, "");
        assert_eq!(names(&segs), ["New"]);
        assert_eq!(segs[0].growth, 2 * G as i64);
    }

    #[test]
    fn segments_fall_back_to_largest_when_nothing_grew() {
        let (h, cols) = daily(&[
            (100 * G, &[("A", 10 * G), ("B", 30 * G)]),
            (90 * G, &[("A", 8 * G), ("B", 20 * G)]),
        ]);
        let segs = segments(&h, &cols, "");
        assert_eq!(names(&segs), ["B", "A"]);
        assert_eq!(segs[0].growth, -10 * G as i64);
    }

    #[test]
    fn segments_empty_when_no_children() {
        let (h, cols) = daily(&[(5 * G, &[])]);
        let segs = segments(&h, &cols, "");
        assert!(segs.is_empty());
        assert_eq!(stack(&h, &cols[0], "", &segs), Some(vec![5 * G]));
    }

    #[test]
    fn stack_other_is_dir_minus_segments() {
        let (h, cols) = daily(&[
            (100 * G, &[("Library", 60 * G)]),
            (100 * G, &[("Library", 60 * G), ("Projects", 10 * G)]),
        ]);
        let segs = vec![
            Segment {
                dir: "Library".into(),
                growth: 0,
            },
            Segment {
                dir: "Projects".into(),
                growth: 0,
            },
        ];
        assert_eq!(
            stack(&h, &cols[1], "", &segs),
            Some(vec![60 * G, 10 * G, 30 * G])
        );
        assert_eq!(
            stack(&h, &cols[0], "", &segs),
            Some(vec![60 * G, 0, 40 * G])
        );
    }

    #[test]
    fn stack_none_when_dir_missing_that_day() {
        let (h, cols) = daily(&[(100 * G, &[("Library", 60 * G)])]);
        assert_eq!(stack(&h, &cols[0], "Library/Developer", &[]), None);
        let gap = DayCol {
            date: d(9),
            snap: None,
            cleanup: false,
        };
        assert_eq!(stack(&h, &gap, "", &[]), None);
    }

    #[test]
    fn children_of_only_direct_children() {
        let (h, cols) = daily(&[(
            100 * G,
            &[
                ("Library", 60 * G),
                ("Library/Developer", 30 * G),
                ("Library/Developer/Xcode", 20 * G),
                ("LibraryX", 2 * G),
                ("LibraryX/Sub", 2 * G),
            ],
        )]);
        let lib: Vec<&str> = children_of(&h, &cols, "Library").into_iter().collect();
        assert_eq!(lib, ["Library/Developer"]);
        let home: Vec<&str> = children_of(&h, &cols, "").into_iter().collect();
        assert_eq!(home, ["Library", "LibraryX"]);
    }

    #[test]
    fn can_drill_depths() {
        assert!(can_drill(""));
        assert!(can_drill("Library"));
        assert!(can_drill("Library/Developer"));
        assert!(!can_drill("Library/Developer/Xcode"));
    }

    #[test]
    fn one_recorded_day_has_zero_growth_and_falls_back() {
        let (h, cols) = daily(&[(100 * G, &[("A", 2 * G), ("B", 5 * G)])]);
        let segs = segments(&h, &cols, "");
        assert_eq!(names(&segs), ["B", "A"]);
        assert!(segs.iter().all(|s| s.growth == 0));
    }
}
