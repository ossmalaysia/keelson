//! Merge contract text without rewriting its layout.
use serde_yaml::{Mapping, Value};
use std::{fmt, ops::Range};

#[derive(Debug)]
pub struct Conflict(String);

impl fmt::Display for Conflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Conflict {}

struct Hunk<'a> {
    base: Range<usize>,
    lines: &'a [&'a str],
    side: Range<usize>,
}

// Myers' two searches meet halfway along a shortest edit path.
fn middle(a: &[&str], b: &[&str]) -> Option<(usize, usize)> {
    let (n, m) = (a.len() as isize, b.len() as isize);
    let max = (n + m + 1) / 2;
    let offset = max + 1;
    let mut waves = [
        vec![-1; (2 * offset + 1) as usize],
        vec![-1; (2 * offset + 1) as usize],
    ];
    let delta = n - m;
    let odd = delta % 2 != 0;
    let mut bounds = [(0, 0); 2];
    for d in 0..=max {
        for direction in 0..2 {
            let (skip_low, skip_high) = bounds[direction];
            for k in (-d + skip_low..=d - skip_high).step_by(2) {
                let i = (offset + k) as usize;
                let mut x = if d == 0 {
                    0
                } else if k == -d || (k != d && waves[direction][i - 1] < waves[direction][i + 1]) {
                    waves[direction][i + 1]
                } else {
                    waves[direction][i - 1] + 1
                };
                let mut y = x - k;
                while x >= 0 && y >= 0 && x < n && y < m {
                    let (ai, bi) = if direction == 0 {
                        (x, y)
                    } else {
                        (n - x - 1, m - y - 1)
                    };
                    if a[ai as usize] != b[bi as usize] {
                        break;
                    }
                    x += 1;
                    y += 1;
                }
                waves[direction][i] = x;
                if x > n {
                    bounds[direction].1 += 2;
                } else if y > m {
                    bounds[direction].0 += 2;
                } else if odd == (direction == 0) {
                    let other = delta - k;
                    let reach = if direction == 0 { d - 1 } else { d };
                    if (-reach..=reach).contains(&other) {
                        let opposite = waves[1 - direction][(offset + other) as usize];
                        if opposite >= 0 && x + opposite >= n {
                            return Some(if direction == 0 {
                                (x as usize, y as usize)
                            } else {
                                (opposite as usize, (opposite - other) as usize)
                            });
                        }
                    }
                }
            }
        }
    }
    None
}

fn matches(a: &[&str], b: &[&str], ai: usize, bi: usize, out: &mut Vec<(usize, usize)>) {
    let prefix = a.iter().zip(b).take_while(|(a, b)| a == b).count();
    out.extend((0..prefix).map(|i| (ai + i, bi + i)));
    let (a, b) = (&a[prefix..], &b[prefix..]);
    let (ai, bi) = (ai + prefix, bi + prefix);
    let suffix = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let (n, m) = (a.len() - suffix, b.len() - suffix);
    if n > 0 && m > 0 {
        if let Some((x, y)) = middle(&a[..n], &b[..m])
            .filter(|&(x, y)| x <= n && y <= m && (x, y) != (0, 0) && (x, y) != (n, m))
        {
            matches(&a[..x], &b[..y], ai, bi, out);
            matches(&a[x..n], &b[y..m], ai + x, bi + y, out);
        }
    }
    out.extend((0..suffix).map(|i| (ai + n + i, bi + m + i)));
}

fn diff<'a>(base: &[&str], side: &'a [&'a str]) -> Vec<Hunk<'a>> {
    let mut kept = vec![];
    matches(base, side, 0, 0, &mut kept);
    kept.push((base.len(), side.len()));
    let mut hunks = vec![];
    let (mut a, mut b) = (0, 0);
    for (ai, bi) in kept {
        if (a, b) != (ai, bi) {
            hunks.push(Hunk {
                base: a..ai,
                lines: &side[b..bi],
                side: b..bi,
            });
        }
        (a, b) = (ai + 1, bi + 1);
    }
    hunks
}

fn structural(
    base: Option<&Value>,
    live: Option<&Value>,
    proposed: Option<&Value>,
) -> Result<Option<Value>, ()> {
    if proposed == base || proposed == live {
        return Ok(live.cloned());
    }
    if live == base {
        return Ok(proposed.cloned());
    }
    let (Some(Value::Mapping(live)), Some(Value::Mapping(proposed))) = (live, proposed) else {
        return Err(());
    };
    let empty = Mapping::new();
    let base = match base {
        None => &empty,
        Some(Value::Mapping(m)) => m,
        _ => return Err(()),
    };
    let mut merged = Mapping::new();
    for key in base.keys().chain(live.keys()).chain(proposed.keys()) {
        if !merged.contains_key(key) {
            if let Some(v) = structural(base.get(key), live.get(key), proposed.get(key))? {
                merged.insert(key.clone(), v);
            }
        }
    }
    Ok(Some(Value::Mapping(merged)))
}

fn parts(outline: &[serde_json::Value], lines: Range<usize>) -> Vec<String> {
    let mut names = vec![];
    for line in lines {
        let part = outline.iter().rev().find(|p| {
            let first = p["lines"][0].as_u64().unwrap_or(0) as usize;
            let last = p["lines"][1].as_u64().unwrap_or(0) as usize;
            (first..=last).contains(&(line + 1))
        });
        if let Some(name) = part.and_then(|p| p["part"].as_str()) {
            if !names.iter().any(|n| n == name) {
                names.push(name.to_string());
            }
        }
    }
    names
}

fn at_parts(base: &str, live: &str, sites: &[(&Hunk<'_>, &Hunk<'_>)]) -> Conflict {
    let (base, live) = (crate::changes::outline(base), crate::changes::outline(live));
    let mut names = vec![];
    for (a, b) in sites {
        let mut site = parts(
            &base,
            a.base.start.min(b.base.start)..a.base.end.max(b.base.end),
        );
        site.extend(parts(&live, a.side.clone()));
        if site.is_empty() {
            site = parts(&base, a.base.start.saturating_sub(1)..a.base.start);
        }
        for name in site {
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    let where_ = if names.is_empty() {
        "the same part of the contract".to_string()
    } else {
        names.join(" and ")
    };
    Conflict(format!("both change {where_}"))
}

fn read(text: &str) -> Result<Value, serde_yaml::Error> {
    serde_yaml::from_str(text)
}

fn check_text(
    text: String,
    strict_live: bool,
    expected: Option<&Value>,
) -> Result<String, Conflict> {
    if strict_live {
        let actual = read(&text).map_err(|e| {
            let where_ = e.location().and_then(|loc| {
                let line = loc.line().saturating_sub(1);
                parts(&crate::changes::outline(&text), line..line + 1)
                    .into_iter()
                    .next()
            });
            let where_ = where_.map(|p| format!(" in {p}")).unwrap_or_default();
            Conflict(format!("both add incompatible YAML{where_}: {e}"))
        })?;
        if expected.is_some_and(|expected| actual != *expected) {
            return Err(Conflict(
                "combined edits would change the meaning of the YAML".into(),
            ));
        }
    }
    Ok(text)
}

enum Piece<'a> {
    Lines(&'a [&'a str]),
    Either(&'a [&'a str], &'a [&'a str]),
}

const MAX_EXHAUSTIVE_INSERTIONS: usize = 5;

fn join(pieces: &[Piece<'_>], reversed: &[bool]) -> String {
    let mut text = String::new();
    let mut choices = reversed.iter();
    for piece in pieces {
        let (first, second) = match piece {
            Piece::Lines(lines) => (*lines, &[][..]),
            Piece::Either(a, b) if choices.next() == Some(&true) => (*b, *a),
            Piece::Either(a, b) => (*a, *b),
        };
        for line in first.iter().chain(second) {
            text.push_str(line);
        }
    }
    text
}

/// Three-way merge of lines, keeping their original line endings.
pub fn merge(base: &str, live: &str, proposed: &str) -> Result<String, Conflict> {
    if proposed == base || proposed == live {
        return Ok(live.to_string());
    }
    if live == base {
        return check_text(proposed.to_string(), read(live).is_ok(), None);
    }
    let lines: Vec<_> = base.split_inclusive('\n').collect();
    let live_lines: Vec<_> = live.split_inclusive('\n').collect();
    let proposed_lines: Vec<_> = proposed.split_inclusive('\n').collect();
    let (left, right) = (diff(&lines, &live_lines), diff(&lines, &proposed_lines));
    let (mut a, mut b, mut end) = (0, 0, 0);
    let mut pieces = vec![];
    let mut same_place = vec![];
    while a < left.len() || b < right.len() {
        let h = match (left.get(a), right.get(b)) {
            (Some(l), Some(r)) if l.base.end >= r.base.start && r.base.end >= l.base.start => {
                a += 1;
                b += 1;
                if l.base == r.base && l.lines == r.lines {
                    l
                } else if l.base.is_empty() && l.base == r.base {
                    pieces.push(Piece::Lines(&lines[end..l.base.start]));
                    pieces.push(Piece::Either(l.lines, r.lines));
                    same_place.push((l, r));
                    end = l.base.end;
                    continue;
                } else {
                    return Err(at_parts(base, live, &[(l, r)]));
                }
            }
            (Some(l), Some(r)) if l.base.start < r.base.start => {
                a += 1;
                l
            }
            (_, Some(r)) => {
                b += 1;
                r
            }
            (Some(l), None) => {
                a += 1;
                l
            }
            (None, None) => break,
        };
        pieces.push(Piece::Lines(&lines[end..h.base.start]));
        pieces.push(Piece::Lines(h.lines));
        end = h.base.end;
    }
    pieces.push(Piece::Lines(&lines[end..]));
    let live_value = read(live);
    let expected = match (read(base), &live_value, read(proposed)) {
        (Ok(base_value), Ok(live), Ok(proposed)) => structural(
            (!base.trim().is_empty()).then_some(&base_value),
            Some(live),
            Some(&proposed),
        )
        .ok()
        .flatten(),
        _ => None,
    };
    if same_place.is_empty() {
        return check_text(join(&pieces, &[]), live_value.is_ok(), expected.as_ref());
    }

    let conflict = || at_parts(base, live, &same_place);
    let expected = expected.ok_or_else(conflict)?;

    let prove = |choices: &[bool]| {
        let candidate = join(&pieces, choices);
        read(&candidate)
            .is_ok_and(|actual| actual == expected)
            .then_some(candidate)
    };
    if let Some(candidate) = prove(&[]) {
        return Ok(candidate);
    }
    // Inner keys usually need to come first. The parse still has to prove it.
    let indentation = |h: &Hunk<'_>| {
        h.lines.iter().find_map(|line| {
            let content = line.trim_start();
            (!content.is_empty() && !content.starts_with('#')).then_some(line.len() - content.len())
        })
    };
    let inner_first: Vec<_> = same_place
        .iter()
        .map(|(l, r)| matches!((indentation(l), indentation(r)), (Some(a), Some(b)) if a < b))
        .collect();
    if inner_first.contains(&true) {
        if let Some(candidate) = prove(&inner_first) {
            return Ok(candidate);
        }
    }
    let proposed_first = vec![true; same_place.len()];
    if proposed_first != inner_first {
        if let Some(candidate) = prove(&proposed_first) {
            return Ok(candidate);
        }
    }
    if same_place.len() <= MAX_EXHAUSTIVE_INSERTIONS {
        // The two uniform orders were already checked.
        for mask in 1..((1 << same_place.len()) - 1) {
            let reversed: Vec<_> = (0..same_place.len())
                .map(|i| mask & (1 << i) != 0)
                .collect();
            if reversed != inner_first {
                if let Some(candidate) = prove(&reversed) {
                    return Ok(candidate);
                }
            }
        }
    }
    Err(conflict())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_side_and_empty() {
        assert_eq!(merge("x: 1\n", "x: 1\n", "x: 2").unwrap(), "x: 2");
        assert_eq!(merge("x: 1\n", "x: 2", "x: 1\n").unwrap(), "x: 2");
        assert_eq!(merge("", "", "").unwrap(), "");
        assert_eq!(merge("", "", "x: 2").unwrap(), "x: 2");
        assert_eq!(merge("x: 2", "", "x: 2").unwrap(), "");
        assert_eq!(merge("", "x: 2\n", "y: 3\n").unwrap(), "x: 2\ny: 3\n");
    }

    #[test]
    fn separate_and_identical_changes() {
        let base = "a: 0\r\nb: 0\r\nc: 0";
        let live = "a: 1\r\nb: 0\r\nc: 0";
        let proposed = "a: 0\r\nb: 0\r\nc: 1";
        let expected = "a: 1\r\nb: 0\r\nc: 1";
        assert_eq!(merge(base, live, proposed).unwrap(), expected);
        assert_eq!(merge(base, proposed, live).unwrap(), expected);
        assert_eq!(merge(base, live, live).unwrap(), live);
        let proposed = "a: 1\r\nb: 0\r\nc: 1";
        assert_eq!(merge(base, live, proposed).unwrap(), expected);
    }

    #[test]
    fn overlap_deletion_and_touching() {
        let base = "entities:\n  Quotation:\n    a: 1\n    b: 1\n";
        let live = base.replace("a: 1", "a: 2");
        for proposed in [
            base.replace("a: 1", "a: 3"),
            base.replace("    a: 1\n", ""),
            base.replace("b: 1", "b: 2"),
        ] {
            assert_eq!(
                merge(base, &live, &proposed).unwrap_err().to_string(),
                "both change Quotation"
            );
        }
    }

    #[test]
    fn two_fields_at_the_same_place() {
        let base = "fields:\n  a: 1\n";
        let live = "fields:\n  a: 1\n  b: 2\n";
        let proposed = "fields:\n  a: 1\n  c: 3\n";
        assert_eq!(
            merge(base, live, proposed).unwrap(),
            "fields:\n  a: 1\n  b: 2\n  c: 3\n"
        );
    }

    #[test]
    fn an_order_that_nests_a_field_wrongly_is_never_accepted() {
        let base = "fields:\n  a:\n    type: text\n";
        let live = "fields:\n  a:\n    type: text\n  b:\n    type: number\n";
        let proposed = "fields:\n  a:\n    type: text\n    required: true\n";
        assert_eq!(
            merge(base, live, proposed).unwrap(),
            "fields:\n  a:\n    type: text\n    required: true\n  b:\n    type: number\n"
        );
        let wrong = "fields:\n  a:\n    type: text\n    required: false\n";
        assert!(merge(base, proposed, wrong).is_err());
    }

    #[test]
    fn different_insertions_can_need_opposite_orders() {
        let base = "first:\n  a:\n    type: text\nsecond:\n  a:\n    type: text\n";
        let live = "first:\n  a:\n    type: text\n  b: yes\nsecond:\n  a:\n    type: text\n    keep: yes\n";
        let proposed = "first:\n  a:\n    type: text\n    keep: yes\nsecond:\n  a:\n    type: text\n  b: yes\n";
        let expected = "first:\n  a:\n    type: text\n    keep: yes\n  b: yes\nsecond:\n  a:\n    type: text\n    keep: yes\n  b: yes\n";
        assert_eq!(merge(base, live, proposed).unwrap(), expected);
    }

    #[test]
    fn many_unprovable_insertions_conflict_quickly() {
        let (mut base, mut live, mut proposed) = (String::new(), String::new(), String::new());
        for i in 0..40 {
            let section = format!("section{i}:\n  kept{i}: 0\n");
            base.push_str(&section);
            live.push_str(&section);
            proposed.push_str(&section);
            // Both sides parse, but either text ordering duplicates the shared key.
            live.push_str("  shared: true\n  live: 1\n");
            proposed.push_str("  shared: true\n  proposed: 2\n");
        }
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(merge(&base, &live, &proposed)).unwrap());
        let result = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("same-place insertion search did not finish");
        assert!(result.is_err());
    }

    #[test]
    fn separate_insertions_cannot_move_a_key_to_a_different_parent() {
        let base = "fields:\n  a:\n    type: text\n\n";
        let live = "fields:\n  a:\n    type: text\n  b:\n    type: number\n\n";
        let proposed = format!("{base}    required: true\n");
        let text_merge = read(&format!("{live}    required: true\n")).unwrap();
        assert_eq!(text_merge["fields"]["b"]["required"], Value::Bool(true));
        assert_eq!(
            merge(base, live, &proposed).unwrap_err().to_string(),
            "combined edits would change the meaning of the YAML"
        );
    }

    #[test]
    fn separate_edits_to_the_same_list_need_unambiguous_text() {
        let base = "items:\n  - a\n  - b\n  - c\n";
        let live = base.replace("- a", "- live");
        let proposed = base.replace("- c", "- proposed");
        assert_eq!(
            merge(base, &live, &proposed).unwrap(),
            "items:\n  - live\n  - b\n  - proposed\n"
        );

        let base = format!("{base}fields:\n  a: 1\n");
        let live = format!("{live}fields:\n  a: 1\n  b: 2\n");
        let proposed = format!("{proposed}fields:\n  a: 1\n  c: 3\n");
        assert!(merge(&base, &live, &proposed).is_err());
    }

    #[test]
    fn edits_to_different_lists_can_share_an_insertion_place_elsewhere() {
        let base = "left:\n  - a\nright:\n  - b\nfields:\n  a: 1\n";
        let live = format!("{}  b: 2\n", base.replace("- a", "- live"));
        let proposed = format!("{}  c: 3\n", base.replace("- b", "- proposed"));
        assert_eq!(
            merge(base, &live, &proposed).unwrap(),
            "left:\n  - live\nright:\n  - proposed\nfields:\n  a: 1\n  b: 2\n  c: 3\n"
        );
    }

    #[test]
    fn same_key_in_different_places_is_refused() {
        let base = "fields:\n  a: 1\n  b: 2\n  c: 3\n";
        let live = base.replace("  a: 1", "  d: 4\n  a: 1");
        let proposed = format!("{base}  d: 4\n");
        let reason = merge(base, &live, &proposed).unwrap_err().to_string();
        assert!(
            reason.contains("both add") && reason.contains("fields") && reason.contains("d"),
            "{reason}"
        );
    }

    fn next(seed: &mut u32) -> u32 {
        *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        *seed >> 16
    }

    #[test]
    fn separate_edits_in_many_places() {
        let mut seed = 7;
        let base: Vec<_> = (0..50).map(|i| format!("k{i}: 0\n")).collect();
        for _ in 0..150 {
            let (mut live, mut proposed, mut expected) = (vec![], vec![], vec![]);
            for (i, line) in base.iter().enumerate() {
                let edit = match next(&mut seed) % 4 {
                    0 => vec![],
                    1 => vec![format!("k{i}: 1\n")],
                    2 => vec![format!("extra{i}: 1\n"), line.clone()],
                    _ => vec![line.clone()],
                };
                match i % 4 {
                    0 => {
                        live.extend(edit.clone());
                        proposed.push(line.clone());
                        expected.extend(edit);
                    }
                    2 => {
                        proposed.extend(edit.clone());
                        live.push(line.clone());
                        expected.extend(edit);
                    }
                    _ => {
                        live.push(line.clone());
                        proposed.push(line.clone());
                        expected.push(line.clone());
                    }
                }
            }
            assert_eq!(
                merge(&base.concat(), &live.concat(), &proposed.concat()).unwrap(),
                expected.concat()
            );
        }
    }

    #[test]
    fn diff_keeps_a_longest_common_subsequence() {
        let mut seed = 5;
        for _ in 0..1000 {
            let mut sample = || {
                let n = next(&mut seed) as usize % 15;
                (0..n)
                    .map(|_| ["a", "b", "c", "d"][next(&mut seed) as usize % 4])
                    .collect::<Vec<_>>()
            };
            let (a, b) = (sample(), sample());
            let mut kept = vec![];
            matches(&a, &b, 0, 0, &mut kept);
            assert!(kept.iter().all(|&(i, j)| a[i] == b[j]));
            assert!(kept.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 < w[1].1));
            let mut lengths = vec![vec![0; b.len() + 1]; a.len() + 1];
            for (i, l) in a.iter().enumerate() {
                for (j, r) in b.iter().enumerate() {
                    lengths[i + 1][j + 1] = if l == r {
                        lengths[i][j] + 1
                    } else {
                        lengths[i + 1][j].max(lengths[i][j + 1])
                    };
                }
            }
            assert_eq!(
                kept.len(),
                lengths[a.len()][b.len()],
                "{a:?} {b:?} {kept:?}"
            );
        }
    }
}
