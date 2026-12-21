//! Unified hunks for both patch application and file activity cards.
use std::fmt::Write;
use std::ops::Range;

type Edit = (Range<usize>, Range<usize>);

// Myers' shortest edit path. Row d stores the furthest x reached with
// i insertions and d-i deletions. Bound trace memory for large rewrites.
fn shortest(a: &[&str], b: &[&str]) -> Option<Vec<Edit>> {
    let mut trace: Vec<Vec<usize>> = Vec::new();
    for d in 0..=512.min(a.len() + b.len()) {
        let mut row = Vec::with_capacity(d + 1);
        for i in 0..=d {
            let mut x = if d == 0 {
                0
            } else {
                let prev = &trace[d - 1];
                if i == d || (i > 0 && prev[i - 1] > prev[i]) {
                    prev[i - 1]
                } else {
                    prev[i] + 1
                }
            };
            let mut y = x + i - (d - i);
            while x < a.len() && y < b.len() && a[x] == b[y] {
                x += 1;
                y += 1;
            }
            row.push(x);
            if x == a.len() && y == b.len() {
                let mut edits = Vec::new();
                let mut j = i;
                for (k, prev) in trace.iter().enumerate().rev() {
                    let insert = j > k || (j > 0 && prev[j - 1] > prev[j]);
                    j -= usize::from(insert);
                    let x = prev[j];
                    let y = x + j - (k - j);
                    edits.push((x..x + usize::from(!insert), y..y + usize::from(insert)));
                }
                edits.reverse();
                return Some(edits);
            }
        }
        trace.push(row);
    }
    None
}

fn edits(a: &[&str], b: &[&str], old: usize, new: usize, depth: usize, out: &mut Vec<Edit>) {
    let head = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let tail = a[head..]
        .iter()
        .rev()
        .zip(b[head..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (a, b) = (&a[head..a.len() - tail], &b[head..b.len() - tail]);
    let (old, new) = (old + head, new + head);
    if a.is_empty() && b.is_empty() {
        return;
    }
    if !a.is_empty() && !b.is_empty() {
        if a.len().abs_diff(b.len()) <= 512
            && let Some(path) = shortest(a, b)
        {
            for (x, y) in path {
                if let Some((last, next)) = out.last_mut()
                    && last.end == old + x.start
                    && next.end == new + y.start
                {
                    last.end = old + x.end;
                    next.end = new + y.end;
                } else {
                    out.push((old + x.start..old + x.end, new + y.start..new + y.end));
                }
            }
            return;
        }
        // Split expensive comparisons at a rare common line near the middle.
        if depth < 16 {
            let mut positions = std::collections::HashMap::new();
            for (i, &line) in a.iter().enumerate() {
                let entry = positions.entry(line).or_insert((0usize, i));
                entry.0 += 1;
                if i.abs_diff(a.len() / 2) < entry.1.abs_diff(a.len() / 2) {
                    entry.1 = i;
                }
            }
            if let Some((_, i, j)) = b
                .iter()
                .enumerate()
                .filter_map(|(j, line)| positions.get(line).map(|&(count, i)| (count, i, j)))
                .min_by_key(|&(count, i, j)| {
                    (count, i.abs_diff(a.len() / 2) + j.abs_diff(b.len() / 2))
                })
            {
                edits(&a[..i], &b[..j], old, new, depth + 1, out);
                edits(
                    &a[i + 1..],
                    &b[j + 1..],
                    old + i + 1,
                    new + j + 1,
                    depth + 1,
                    out,
                );
                return;
            }
        }
    }
    out.push((old..old + a.len(), new..new + b.len()));
}

pub(crate) fn hunk(diff: &mut String, before: &str, after: &str) {
    let a: Vec<_> = before.split_inclusive('\n').collect();
    let b: Vec<_> = after.split_inclusive('\n').collect();
    let mut changes = Vec::new();
    edits(&a, &b, 0, 0, 0, &mut changes);
    for group in changes.chunk_by(|(_, x), (_, y)| y.start - x.end <= 6) {
        let (first, second) = &group[0];
        let (last, end) = group.last().unwrap();
        let old = first.start.saturating_sub(3);
        let new = second.start.saturating_sub(3);
        let old_count = (last.end + 3).min(a.len()) - old;
        let new_count = (end.end + 3).min(b.len()) - new;
        writeln!(
            diff,
            "@@ -{},{old_count} +{},{new_count} @@",
            old + usize::from(old_count > 0),
            new + usize::from(new_count > 0)
        )
        .unwrap();
        let mut push = |marker: char, lines: &[&str]| {
            for line in lines {
                diff.push(marker);
                diff.push_str(line);
                if !line.ends_with('\n') {
                    diff.push_str("\n\\ No newline at end of file\n");
                }
            }
        };
        let mut cursor = old;
        for (x, y) in group {
            push(' ', &a[cursor..x.start]);
            push('-', &a[x.clone()]);
            push('+', &b[y.clone()]);
            cursor = x.end;
        }
        push(' ', &a[cursor..old + old_count]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_rewrites_keep_shared_lines() {
        let a = "old\n".repeat(300) + &"shared\n".repeat(1000) + &"old\n".repeat(300);
        let b = a.replace("old", "new");
        let mut diff = String::new();
        hunk(&mut diff, &a, &b);
        assert_eq!(diff.matches("@@ -").count(), 2);
        assert_eq!(diff.matches(" shared\n").count(), 6);
        assert_eq!(diff.matches("-old\n").count(), 600);
        assert_eq!(diff.matches("+new\n").count(), 600);
    }

    #[test]
    fn separated_insertions_and_deletions_shift_hunk_coordinates() {
        let middle = "context\n".repeat(100);
        let mut diff = String::new();
        hunk(
            &mut diff,
            &format!("{middle}end\n"),
            &format!("first\nsecond\n{middle}"),
        );
        assert!(diff.starts_with("@@ -1,3 +1,5 @@\n+first\n+second\n"));
        assert!(diff.contains("@@ -98,4 +100,3 @@"));
        assert!(diff.ends_with("-end\n"));
    }
}
